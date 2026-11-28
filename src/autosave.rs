//! Auto-save: tira um snapshot assim que um agente de IA abre no projeto.
//!
//! Um [`Scanner`] varre a lista de processos do sistema de tempos em tempos e
//! reconhece agentes pelo nome do executável (`claude`, `codex`, `aider`...),
//! desde que o diretório de trabalho do processo esteja dentro do projeto.
//! Cada agente novo gera uma sessão e um snapshot do tipo `auto`, que vira o
//! alvo padrão do `restore`: dá para voltar ao estado de antes da IA mexer,
//! mesmo quando ela foi aberta direto, sem `ianinja-agenttrace run`.
//!
//! Processos iniciados pelo próprio `run` (que já tira o seu snapshot) são
//! ignorados, assim como processos filhos de um agente já reconhecido.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;
use serde_json::json;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::now_ms;
use crate::runner::SESSION_ENV;
use crate::session::{self, NewEvent, SessionStatus, kind};
use crate::snapshot::{self, SnapshotKind, SnapshotSummary};
use crate::workspace::Workspace;

/// Interpretadores que costumam rodar agentes escritos em JS/Python: nesses
/// casos o nome do agente está no script (`node .../bin/gemini`).
const INTERPRETERS: &[&str] = &["node", "nodejs", "bun", "deno", "python", "python3", "py"];

/// Extensões removidas antes de comparar nomes.
const EXTENSIONS: &[&str] = &[".exe", ".cmd", ".bat", ".ps1", ".js", ".mjs", ".cjs", ".py"];

/// Um agente de IA que acabou de abrir no projeto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub pid: u32,
    /// Nome do agente, como aparece na lista de agentes.
    pub agent: String,
    /// Linha de comando do processo.
    pub command: String,
}

fn normalize(name: &OsStr) -> String {
    let base = Path::new(name)
        .file_name()
        .unwrap_or(name)
        .to_string_lossy()
        .to_lowercase();
    EXTENSIONS
        .iter()
        .find_map(|ext| base.strip_suffix(ext))
        .map(str::to_string)
        .unwrap_or(base)
}

/// Diz qual agente da lista um processo é, olhando o nome do processo, o
/// executável (`cmd[0]`) e, para interpretadores, o script (`cmd[1]`).
pub fn match_agent(name: &OsStr, cmd: &[OsString], agents: &[String]) -> Option<String> {
    let mut candidates = vec![normalize(name)];
    if let Some(first) = cmd.first() {
        let exe = normalize(first);
        if INTERPRETERS.contains(&exe.as_str())
            && let Some(script) = cmd
                .iter()
                .skip(1)
                .find(|a| !a.to_string_lossy().starts_with('-'))
        {
            candidates.push(normalize(script));
        }
        candidates.push(exe);
    }
    candidates
        .into_iter()
        .find_map(|c| agents.iter().find(|a| a.eq_ignore_ascii_case(&c)).cloned())
}

fn command_line(cmd: &[OsString], name: &OsStr) -> String {
    if cmd.is_empty() {
        return name.to_string_lossy().into_owned();
    }
    cmd.iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Varre os processos do sistema atrás de agentes que abriram no projeto.
pub struct Scanner {
    sys: System,
    root: PathBuf,
    agents: Vec<String>,
    /// Processos de agente vistos na última varredura.
    seen: HashSet<Pid>,
    own_pid: Option<Pid>,
}

impl Scanner {
    pub fn new(project_root: &Path, agents: &[String]) -> Self {
        let root = project_root
            .canonicalize()
            .unwrap_or_else(|_| project_root.to_path_buf());
        Self {
            sys: System::new(),
            root,
            agents: agents.to_vec(),
            seen: HashSet::new(),
            own_pid: sysinfo::get_current_pid().ok(),
        }
    }

    fn inside(&self, cwd: &Path) -> bool {
        if cwd.starts_with(&self.root) {
            return true;
        }
        cwd.canonicalize()
            .map(|c| c.starts_with(&self.root))
            .unwrap_or(false)
    }

    /// Faz uma varredura e devolve os agentes que apareceram desde a anterior.
    /// Na primeira chamada, os que já estavam abertos também contam.
    pub fn scan(&mut self) -> Vec<Detected> {
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cmd(UpdateKind::OnlyIfNotSet)
                .with_cwd(UpdateKind::Always),
        );

        // Agentes com o diretório de trabalho dentro do projeto.
        let mut matched: HashMap<Pid, (String, String, Option<Pid>)> = HashMap::new();
        for (pid, p) in self.sys.processes() {
            // No Linux as threads aparecem como processos: só o principal conta.
            if Some(*pid) == self.own_pid || p.thread_kind().is_some() {
                continue;
            }
            let Some(agent) = match_agent(p.name(), p.cmd(), &self.agents) else {
                continue;
            };
            if !p.cwd().is_some_and(|cwd| self.inside(cwd)) {
                continue;
            }
            matched.insert(*pid, (agent, command_line(p.cmd(), p.name()), p.parent()));
        }

        let mut fresh: Vec<Pid> = matched
            .iter()
            .filter(|(pid, (_, _, parent))| {
                !self.seen.contains(pid) && !parent.is_some_and(|pp| matched.contains_key(&pp))
            })
            .map(|(pid, _)| *pid)
            .collect();
        fresh.sort();

        // O ambiente só é lido para os candidatos: quem foi aberto por um
        // `run` já tem o snapshot da própria sessão.
        if !fresh.is_empty() {
            self.sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&fresh),
                false,
                ProcessRefreshKind::nothing().with_environ(UpdateKind::OnlyIfNotSet),
            );
        }
        let marker = format!("{SESSION_ENV}=");
        let detected = fresh
            .into_iter()
            .filter(|pid| {
                !self.sys.process(*pid).is_some_and(|p| {
                    p.environ()
                        .iter()
                        .any(|e| e.to_string_lossy().starts_with(&marker))
                })
            })
            .map(|pid| {
                let (agent, command, _) = matched[&pid].clone();
                Detected {
                    pid: pid.as_u32(),
                    agent,
                    command,
                }
            })
            .collect();

        self.seen = matched.into_keys().collect();
        detected
    }
}

/// Registra o auto-save de um agente: sessão, snapshot `auto` e evento.
pub fn save(
    conn: &Connection,
    ws: &Workspace,
    ignore: &[String],
    agent: &Detected,
) -> Result<SnapshotSummary> {
    let started = now_ms();
    let session_id = session::create(conn, &agent.agent, &agent.command, started)?;
    let label = format!("auto-save: {} abriu", agent.agent);
    let result = snapshot::create(
        conn,
        ws,
        &session_id,
        ignore,
        SnapshotKind::Auto,
        Some(&label),
        now_ms(),
    );
    let status = match &result {
        Ok(snap) => {
            session::add_event(
                conn,
                &NewEvent {
                    session_id: &session_id,
                    kind: kind::SNAPSHOT_CREATED,
                    payload: Some(
                        &json!({
                            "snapshot_id": snap.id,
                            "hash": snap.hash,
                            "files": snap.files,
                            "bytes": snap.bytes,
                            "autosave": true,
                            "pid": agent.pid,
                        })
                        .to_string(),
                    ),
                    timestamp: now_ms(),
                    ..Default::default()
                },
            )?;
            SessionStatus::Completed
        }
        Err(_) => SessionStatus::Failed,
    };
    let ended = now_ms();
    session::finish(conn, &session_id, ended, status, None, ended - started)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agents() -> Vec<String> {
        crate::config::DEFAULT_AGENTS
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn matches_native_binaries() {
        let a = agents();
        assert_eq!(
            match_agent(OsStr::new("claude"), &os(&["claude", "-p", "oi"]), &a).as_deref(),
            Some("claude")
        );
        assert_eq!(
            match_agent(OsStr::new("codex"), &os(&["/usr/local/bin/codex"]), &a).as_deref(),
            Some("codex")
        );
        assert_eq!(
            match_agent(OsStr::new("Claude.exe"), &os(&[r"C:\bin\Claude.exe"]), &a).as_deref(),
            Some("claude")
        );
    }

    #[test]
    fn matches_scripts_run_by_interpreters() {
        let a = agents();
        assert_eq!(
            match_agent(
                OsStr::new("node"),
                &os(&["node", "--no-warnings", "/usr/lib/node_modules/.bin/gemini"]),
                &a
            )
            .as_deref(),
            Some("gemini")
        );
        assert_eq!(
            match_agent(
                OsStr::new("python3"),
                &os(&["python3", "/home/u/.local/bin/aider"]),
                &a
            )
            .as_deref(),
            Some("aider")
        );
    }

    #[test]
    fn ignores_other_processes() {
        let a = agents();
        assert_eq!(match_agent(OsStr::new("bash"), &os(&["bash"]), &a), None);
        assert_eq!(
            match_agent(OsStr::new("node"), &os(&["node", "server.js"]), &a),
            None
        );
        // Só o executável conta, não os argumentos.
        assert_eq!(
            match_agent(OsStr::new("vim"), &os(&["vim", "claude"]), &a),
            None
        );
        assert_eq!(
            match_agent(OsStr::new("claudette"), &os(&["claudette"]), &a),
            None
        );
    }

    #[test]
    fn custom_agent_list() {
        let a = vec!["meu-agente".to_string()];
        assert_eq!(
            match_agent(OsStr::new("meu-agente"), &[], &a).as_deref(),
            Some("meu-agente")
        );
        assert_eq!(match_agent(OsStr::new("claude"), &[], &a), None);
    }

    #[test]
    fn save_creates_auto_snapshot_and_finished_session() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::for_project(dir.path());
        std::fs::create_dir_all(&ws.root).unwrap();
        std::fs::write(dir.path().join("a.txt"), "oi").unwrap();
        let mut conn = crate::db::open(&ws.database()).unwrap();
        crate::db::migrate(&mut conn).unwrap();

        let agent = Detected {
            pid: 42,
            agent: "claude".into(),
            command: "claude -p oi".into(),
        };
        let ignore = vec![".agenttrace".to_string()];
        let snap = save(&conn, &ws, &ignore, &agent).unwrap();
        assert_eq!(snap.files, 1);

        let rec = snapshot::resolve(&conn, None).unwrap();
        assert_eq!(rec.id, snap.id);
        assert_eq!(rec.kind, SnapshotKind::Auto);
        assert_eq!(rec.describe(), "auto-save: claude abriu");
        let s = session::get(&conn, &rec.session_id).unwrap().unwrap();
        assert_eq!(s.agent_name, "claude");
        assert_eq!(s.status, SessionStatus::Completed);
    }

    #[test]
    fn scanner_sees_a_process_running_in_the_project() {
        // O próprio processo de teste roda com o cwd no repositório: com o
        // nome dele na lista, a primeira varredura o encontraria, mas o
        // processo atual é sempre ignorado.
        let exe = std::env::current_exe().unwrap();
        let name = normalize(exe.file_name().unwrap());
        let cwd = std::env::current_dir().unwrap();
        let mut scanner = Scanner::new(&cwd, &[name]);
        assert!(scanner.scan().is_empty());
    }
}
