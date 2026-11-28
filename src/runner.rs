//! Executor: `ianinja-agenttrace run "<comando>"`.
//!
//! Fluxo:
//! 1. cria a sessão (`active`);
//! 2. tira o snapshot inicial do projeto;
//! 3. executa o comando com `tokio::process::Command` na raiz do projeto;
//! 4. observa o projeto (`notify`) e grava cada arquivo criado, modificado
//!    ou removido, com tamanho e hash;
//! 5. grava PID, cada linha de stdout/stderr e a duração;
//! 6. fecha a sessão com status e exit code.
//!
//! Tudo vai para o SQLite. Se algo falhar depois da sessão criada, ela é
//! fechada como `failed` com um evento `error`, nunca fica `active` órfã.

use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::session::{self, NewEvent, SessionStatus, kind};
use crate::snapshot::{self, SnapshotKind, SnapshotSummary};
use crate::watcher::{FileChange, Watcher};
use crate::workspace::Workspace;
use crate::{db, now_ms};

/// Variável de ambiente com o id da sessão, visível para o agente.
pub const SESSION_ENV: &str = "AGENTTRACE_SESSION_ID";

/// Quanto esperar pelo resto da saída depois que o processo termina. Netos
/// que herdaram os pipes podem mantê-los abertos indefinidamente.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const CHANNEL_CAPACITY: usize = 1024;
/// Depois que o processo sai, quanto esperar para o kernel entregar as últimas
/// notificações de arquivo antes de desligar o observador.
const FS_SETTLE: Duration = Duration::from_millis(150);

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub command: String,
    /// Nome do agente; por padrão, o nome do executável do comando.
    pub agent_name: Option<String>,
    /// Repassa stdout/stderr do agente para o terminal enquanto grava.
    pub echo: bool,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub session_id: String,
    pub agent_name: String,
    pub snapshot: SnapshotSummary,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    /// Sinal que matou o processo (Unix).
    pub signal: Option<i32>,
    pub status: SessionStatus,
    pub duration_ms: i64,
    pub interrupted: bool,
    pub stdout_lines: usize,
    pub stderr_lines: usize,
    /// Eventos `file_created`/`file_modified`/`file_deleted` gravados.
    pub file_changes: usize,
}

impl RunOutcome {
    /// Código de saída que a CLI deve devolver, no padrão dos shells.
    pub fn cli_exit_code(&self) -> u8 {
        match (self.exit_code, self.signal) {
            (Some(code), _) => u8::try_from(code).unwrap_or(1),
            (None, Some(sig)) => u8::try_from(128 + sig).unwrap_or(1),
            (None, None) => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

struct Line {
    stream: Stream,
    bytes: Vec<u8>,
    ts: i64,
}

/// Nome do agente a partir do comando: `"claude -p oi"` → `claude`,
/// `"FOO=1 /usr/bin/codex"` → `codex`.
pub fn default_agent_name(command: &str) -> String {
    command
        .split_whitespace()
        .find(|tok| !tok.contains('='))
        .and_then(|tok| Path::new(tok.trim_matches('"')).file_name())
        .map(|n| strip_windows_ext(&n.to_string_lossy()).to_owned())
        .unwrap_or_else(|| "agent".into())
}

/// `claude.exe` e `codex.cmd` viram `claude` e `codex`, como no Linux.
fn strip_windows_ext(name: &str) -> &str {
    for ext in [".exe", ".cmd", ".bat"] {
        if name.len() > ext.len() && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext) {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

fn shell_command(command: &str) -> Command {
    // No Windows o comando vai cru para o `cmd.exe`: com `/S`, o cmd tira só as
    // aspas de fora e interpreta o resto como foi digitado. Passar por `arg`
    // escaparia as aspas internas no padrão do MSVCRT, que o cmd não entende.
    #[cfg(windows)]
    {
        let mut c = Command::new("cmd");
        c.args(["/D", "/S", "/C"]).raw_arg(format!("\"{command}\""));
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    }
}

#[cfg(unix)]
fn exit_signal(status: &ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
fn exit_signal(_: &ExitStatus) -> Option<i32> {
    None
}

fn event(
    conn: &Connection,
    session_id: &str,
    kind: &str,
    command: Option<&str>,
    payload: Option<&str>,
) -> Result<()> {
    session::add_event(
        conn,
        &NewEvent {
            session_id,
            kind,
            command,
            payload,
            timestamp: now_ms(),
            ..Default::default()
        },
    )?;
    Ok(())
}

/// Lê linhas de um pipe, ecoa (se pedido) e envia para o gravador.
fn spawn_pump<R>(reader: R, stream: Stream, echo: bool, tx: mpsc::Sender<Line>) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        loop {
            let mut buf = Vec::new();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if echo {
                // Falha ao ecoar (terminal fechado) não deve parar a gravação.
                let _ = match stream {
                    Stream::Stdout => {
                        let mut out = tokio::io::stdout();
                        out.write_all(&buf).await.and(out.flush().await)
                    }
                    Stream::Stderr => {
                        let mut err = tokio::io::stderr();
                        err.write_all(&buf).await.and(err.flush().await)
                    }
                };
            }
            if tx
                .send(Line {
                    stream,
                    bytes: buf,
                    ts: now_ms(),
                })
                .await
                .is_err()
            {
                break;
            }
        }
    })
}

fn record_line(
    conn: &Connection,
    session_id: &str,
    line: &Line,
    counts: &mut [usize; 2],
) -> Result<()> {
    let (kind, idx) = match line.stream {
        Stream::Stdout => (kind::STDOUT, 0),
        Stream::Stderr => (kind::STDERR, 1),
    };
    let text = String::from_utf8_lossy(&line.bytes);
    session::add_event(
        conn,
        &NewEvent {
            session_id,
            kind,
            payload: Some(&text),
            timestamp: line.ts,
            ..Default::default()
        },
    )?;
    counts[idx] += 1;
    Ok(())
}

fn record_change(conn: &Connection, session_id: &str, change: &FileChange) -> Result<()> {
    let payload = change.payload().to_string();
    session::add_event(
        conn,
        &NewEvent {
            session_id,
            kind: change.kind.event_kind(),
            file_path: Some(&change.path),
            payload: Some(&payload),
            timestamp: change.timestamp,
            ..Default::default()
        },
    )?;
    Ok(())
}

/// Executa `opts.command` como uma sessão rastreada do projeto `ws`.
pub async fn run(ws: &Workspace, opts: RunOptions) -> Result<RunOutcome> {
    let command = opts.command.trim();
    if command.is_empty() {
        bail!("comando vazio; uso: ianinja-agenttrace run \"<comando>\"");
    }
    let agent_name = opts
        .agent_name
        .clone()
        .unwrap_or_else(|| default_agent_name(command));
    let config = Config::load(&ws.config())?;
    let mut conn = db::open(&ws.database())?;
    db::migrate(&mut conn)?; // atualiza bancos criados por versões anteriores

    let clock = Instant::now();
    let session_id = session::create(&conn, &agent_name, command, now_ms())?;

    let result = execute(
        &conn,
        ws,
        &config,
        &session_id,
        &agent_name,
        command,
        opts.echo,
        clock,
    )
    .await;
    if let Err(err) = &result {
        // Melhor esforço: o erro original é o que importa para o usuário.
        let msg = format!("{err:#}");
        let _ = event(&conn, &session_id, kind::ERROR, None, Some(&msg));
        let elapsed = clock.elapsed().as_millis() as i64;
        let _ = session::finish(
            &conn,
            &session_id,
            now_ms(),
            SessionStatus::Failed,
            None,
            elapsed,
        );
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn execute(
    conn: &Connection,
    ws: &Workspace,
    config: &Config,
    session_id: &str,
    agent_name: &str,
    command: &str,
    echo: bool,
    clock: Instant,
) -> Result<RunOutcome> {
    event(conn, session_id, kind::SESSION_STARTED, Some(command), None)?;

    // 2. Snapshot inicial.
    let snapshot = snapshot::create(
        conn,
        ws,
        session_id,
        &config.ignore,
        SnapshotKind::Run,
        None,
        now_ms(),
    )
    .context("falha ao criar o snapshot inicial")?;
    let payload = json!({
        "snapshot_id": snapshot.id,
        "hash": snapshot.hash,
        "files": snapshot.files,
        "bytes": snapshot.bytes,
        "skipped": snapshot.skipped,
    });
    event(
        conn,
        session_id,
        kind::SNAPSHOT_CREATED,
        None,
        Some(&payload.to_string()),
    )?;

    // 3. Observador de arquivos, partindo do estado do snapshot: o que o
    //    agente alterar é comparado com o hash que o arquivo tinha antes.
    let manifest = snapshot::load_manifest(ws, &snapshot.hash)?;
    let (watcher, mut file_rx) = Watcher::start(&ws.project_root, &config.ignore, Some(&manifest))
        .context("não foi possível iniciar o observador de arquivos")?;
    let mut file_changes = 0usize;

    // Execução.
    let mut child = shell_command(command)
        .current_dir(&ws.project_root)
        .env(SESSION_ENV, session_id)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("não foi possível executar `{command}`"))?;

    // 4a. PID.
    let pid = child.id();
    if let Some(pid) = pid {
        session::set_pid(conn, session_id, pid)?;
    }
    let payload = json!({ "pid": pid }).to_string();
    event(
        conn,
        session_id,
        kind::PROCESS_SPAWNED,
        Some(command),
        Some(&payload),
    )?;

    // 4b. stdout/stderr, linha a linha.
    let (tx, mut rx) = mpsc::channel(CHANNEL_CAPACITY);
    let stdout = child.stdout.take().expect("stdout é piped");
    let stderr = child.stderr.take().expect("stderr é piped");
    let pumps = [
        spawn_pump(stdout, Stream::Stdout, echo, tx.clone()),
        spawn_pump(stderr, Stream::Stderr, echo, tx),
    ];

    let mut counts = [0usize; 2];
    let mut interrupted = false;
    let mut watch_ctrl_c = true;
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    // SIGTERM/SIGHUP (kill, fechar o terminal, systemd): repassa ao agente e
    // espera ele sair, para a sessão terminar como abortada e não ficar órfã.
    let mut term = TermSignals::new();

    let status = loop {
        tokio::select! {
            Some(line) = rx.recv() => record_line(conn, session_id, &line, &mut counts)?,
            Some(change) = file_rx.recv() => {
                record_change(conn, session_id, &change)?;
                file_changes += 1;
            }
            status = child.wait() => break status.context("falha ao aguardar o processo")?,
            res = &mut ctrl_c, if watch_ctrl_c => {
                // O agente recebe o mesmo SIGINT (mesmo grupo de processos) e
                // decide como sair; nós só registramos e continuamos esperando.
                watch_ctrl_c = false;
                if res.is_ok() {
                    interrupted = true;
                    event(conn, session_id, kind::INTERRUPTED, None, None)?;
                }
            }
            name = term.recv() => {
                if let Some(pid) = pid {
                    term.forward(pid, name);
                }
                if !interrupted {
                    interrupted = true;
                    let payload = json!({ "signal": name }).to_string();
                    event(conn, session_id, kind::INTERRUPTED, None, Some(&payload))?;
                }
            }
        }
    };
    // 4c. Duração: do início da sessão até o processo sair.
    let duration_ms = clock.elapsed().as_millis() as i64;

    let drain = async {
        while let Some(line) = rx.recv().await {
            record_line(conn, session_id, &line, &mut counts)?;
        }
        anyhow::Ok(())
    };
    let truncated = match tokio::time::timeout(DRAIN_TIMEOUT, drain).await {
        Ok(res) => {
            res?;
            false
        }
        Err(_) => {
            for pump in &pumps {
                pump.abort();
            }
            while let Ok(line) = rx.try_recv() {
                record_line(conn, session_id, &line, &mut counts)?;
            }
            true
        }
    };

    // 4d. Últimas mudanças de arquivo: espera o kernel assentar, desliga o
    //     observador (fecha o canal) e grava o que restou.
    tokio::time::sleep(FS_SETTLE).await;
    tokio::task::spawn_blocking(move || watcher.stop())
        .await
        .context("falha ao parar o observador de arquivos")?;
    while let Some(change) = file_rx.recv().await {
        record_change(conn, session_id, &change)?;
        file_changes += 1;
    }

    // 5. Finaliza.
    let exit_code = status.code();
    let signal = exit_signal(&status);
    let final_status = match (exit_code, signal) {
        (Some(0), _) => SessionStatus::Completed,
        (_, Some(_)) => SessionStatus::Aborted,
        (Some(_), None) if interrupted => SessionStatus::Aborted,
        _ => SessionStatus::Failed,
    };
    let payload = json!({
        "exit_code": exit_code,
        "signal": signal,
        "duration_ms": duration_ms,
        "interrupted": interrupted,
        "output_truncated": truncated,
        "stdout_lines": counts[0],
        "stderr_lines": counts[1],
        "file_changes": file_changes,
    });
    event(
        conn,
        session_id,
        kind::PROCESS_EXITED,
        None,
        Some(&payload.to_string()),
    )?;
    session::finish(
        conn,
        session_id,
        now_ms(),
        final_status,
        exit_code,
        duration_ms,
    )?;

    Ok(RunOutcome {
        session_id: session_id.to_owned(),
        agent_name: agent_name.to_owned(),
        snapshot,
        pid,
        exit_code,
        signal,
        status: final_status,
        duration_ms,
        interrupted,
        stdout_lines: counts[0],
        stderr_lines: counts[1],
        file_changes,
    })
}

/// Sinais de término além do Ctrl+C. No Unix, SIGTERM e SIGHUP; no Windows o
/// Ctrl+C já cobre o caso comum e `recv` nunca retorna.
pub struct TermSignals {
    #[cfg(unix)]
    term: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    hup: Option<tokio::signal::unix::Signal>,
}

impl Default for TermSignals {
    fn default() -> Self {
        Self::new()
    }
}

impl TermSignals {
    pub fn new() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Self {
                term: signal(SignalKind::terminate()).ok(),
                hup: signal(SignalKind::hangup()).ok(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    /// Espera o próximo sinal e devolve o nome dele.
    pub async fn recv(&mut self) -> &'static str {
        #[cfg(unix)]
        {
            async fn next(s: &mut Option<tokio::signal::unix::Signal>) {
                match s {
                    Some(s) => {
                        if s.recv().await.is_none() {
                            std::future::pending::<()>().await;
                        }
                    }
                    None => std::future::pending::<()>().await,
                }
            }
            tokio::select! {
                _ = next(&mut self.term) => "SIGTERM",
                _ = next(&mut self.hup) => "SIGHUP",
            }
        }
        #[cfg(not(unix))]
        {
            std::future::pending().await
        }
    }

    /// Repassa o sinal ao processo do agente (o shell que o executa).
    #[cfg_attr(not(unix), allow(unused_variables))]
    fn forward(&self, pid: u32, name: &str) {
        #[cfg(unix)]
        {
            let sig = if name == "SIGHUP" {
                libc::SIGHUP
            } else {
                libc::SIGTERM
            };
            // SAFETY: kill(2) não toca memória; um pid inválido só devolve erro.
            unsafe {
                libc::kill(pid as libc::pid_t, sig);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_name_from_command() {
        assert_eq!(default_agent_name("claude"), "claude");
        assert_eq!(default_agent_name("  claude -p 'oi'"), "claude");
        assert_eq!(default_agent_name("/usr/local/bin/codex --x"), "codex");
        assert_eq!(default_agent_name("claude.EXE -p oi"), "claude");
        assert_eq!(default_agent_name("\"codex.cmd\" exec"), "codex");
        assert_eq!(default_agent_name("FOO=1 BAR=2 aider ."), "aider");
        assert_eq!(default_agent_name("A=1"), "agent");
    }

    #[test]
    fn cli_exit_code_mapping() {
        let base = RunOutcome {
            session_id: String::new(),
            agent_name: String::new(),
            snapshot: SnapshotSummary {
                id: String::new(),
                hash: String::new(),
                files: 0,
                bytes: 0,
                skipped: 0,
            },
            pid: None,
            exit_code: Some(3),
            signal: None,
            status: SessionStatus::Failed,
            duration_ms: 0,
            interrupted: false,
            stdout_lines: 0,
            stderr_lines: 0,
            file_changes: 0,
        };
        assert_eq!(base.cli_exit_code(), 3);
        assert_eq!(
            RunOutcome {
                exit_code: None,
                signal: Some(9),
                ..base.clone()
            }
            .cli_exit_code(),
            137
        );
        assert_eq!(
            RunOutcome {
                exit_code: None,
                signal: None,
                ..base.clone()
            }
            .cli_exit_code(),
            1
        );
        assert_eq!(
            RunOutcome {
                exit_code: Some(-5),
                ..base
            }
            .cli_exit_code(),
            1
        );
    }

    #[cfg(unix)]
    mod unix {
        use super::super::*;
        use crate::workspace;
        use std::fs;

        fn project() -> (tempfile::TempDir, Workspace) {
            let dir = tempfile::tempdir().unwrap();
            let (ws, _) = workspace::init(dir.path()).unwrap();
            (dir, ws)
        }

        fn opts(command: &str) -> RunOptions {
            RunOptions {
                command: command.into(),
                agent_name: None,
                echo: false,
            }
        }

        fn conn(ws: &Workspace) -> Connection {
            db::open(&ws.database()).unwrap()
        }

        fn payloads(ws: &Workspace, id: &str, kind: &str) -> Vec<String> {
            session::events(&conn(ws), id)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == kind)
                .map(|e| e.payload.unwrap_or_default())
                .collect()
        }

        #[tokio::test]
        async fn records_full_lifecycle() {
            let (_d, ws) = project();
            let out = run(&ws, opts("echo hello; echo oops >&2; exit 3"))
                .await
                .unwrap();

            assert_eq!(out.status, SessionStatus::Failed);
            assert_eq!(out.exit_code, Some(3));
            assert_eq!(out.cli_exit_code(), 3);
            assert_eq!(out.agent_name, "echo");
            assert_eq!((out.stdout_lines, out.stderr_lines), (1, 1));
            assert!(out.pid.is_some());

            let row = session::get(&conn(&ws), &out.session_id).unwrap().unwrap();
            assert_eq!(row.status, SessionStatus::Failed);
            assert_eq!(row.exit_code, Some(3));
            assert_eq!(row.pid, out.pid.map(i64::from));
            assert_eq!(row.duration_ms, Some(out.duration_ms));
            assert!(row.ended_at.unwrap() >= row.started_at);
            assert_eq!(
                row.command.as_deref(),
                Some("echo hello; echo oops >&2; exit 3")
            );

            assert_eq!(payloads(&ws, &out.session_id, kind::STDOUT), ["hello\n"]);
            assert_eq!(payloads(&ws, &out.session_id, kind::STDERR), ["oops\n"]);

            let kinds: Vec<_> = session::events(&conn(&ws), &out.session_id)
                .unwrap()
                .into_iter()
                .map(|e| e.kind)
                .filter(|k| k != kind::STDOUT && k != kind::STDERR && !k.starts_with("file_"))
                .collect();
            assert_eq!(
                kinds,
                [
                    kind::SESSION_STARTED,
                    kind::SNAPSHOT_CREATED,
                    kind::PROCESS_SPAWNED,
                    kind::PROCESS_EXITED
                ]
            );

            let exited: serde_json::Value =
                serde_json::from_str(&payloads(&ws, &out.session_id, kind::PROCESS_EXITED)[0])
                    .unwrap();
            assert_eq!(exited["exit_code"], 3);
            assert_eq!(exited["interrupted"], false);
        }

        #[tokio::test]
        async fn success_and_partial_last_line() {
            let (_d, ws) = project();
            let out = run(&ws, opts("printf 'a\\nb\\nc'")).await.unwrap();
            assert_eq!(out.status, SessionStatus::Completed);
            assert_eq!(out.exit_code, Some(0));
            assert_eq!(
                payloads(&ws, &out.session_id, kind::STDOUT),
                ["a\n", "b\n", "c"]
            );
        }

        #[tokio::test]
        async fn runs_in_project_root_with_session_env() {
            let (_d, ws) = project();
            let out = run(&ws, opts("pwd; echo \"$AGENTTRACE_SESSION_ID\""))
                .await
                .unwrap();
            let lines = payloads(&ws, &out.session_id, kind::STDOUT);
            assert_eq!(lines[0].trim_end(), ws.project_root.to_string_lossy());
            assert_eq!(lines[1].trim_end(), out.session_id);
        }

        #[tokio::test]
        async fn killed_by_signal_is_aborted() {
            let (_d, ws) = project();
            let out = run(&ws, opts("kill -9 $$")).await.unwrap();
            assert_eq!(out.status, SessionStatus::Aborted);
            assert_eq!(out.signal, Some(9));
            assert_eq!(out.exit_code, None);
            assert_eq!(out.cli_exit_code(), 137);
        }

        #[tokio::test]
        async fn snapshot_is_taken_before_the_agent_runs() {
            let (_d, ws) = project();
            fs::write(ws.project_root.join("before.txt"), "x").unwrap();
            let out = run(&ws, opts("echo novo > after.txt")).await.unwrap();

            assert!(ws.project_root.join("after.txt").exists());
            let manifest = snapshot::load_manifest(&ws, &out.snapshot.hash).unwrap();
            let paths: Vec<_> = manifest.files.iter().map(|f| f.path.as_str()).collect();
            assert_eq!(paths, ["before.txt"]);

            let stored: i64 = conn(&ws)
                .query_row(
                    "SELECT COUNT(*) FROM snapshots WHERE session_id = ?1 AND hash = ?2",
                    [&out.session_id, &out.snapshot.hash],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(stored, 1);
        }

        #[tokio::test]
        async fn custom_agent_name() {
            let (_d, ws) = project();
            let out = run(
                &ws,
                RunOptions {
                    command: "true".into(),
                    agent_name: Some("claude_code".into()),
                    echo: false,
                },
            )
            .await
            .unwrap();
            let row = session::get(&conn(&ws), &out.session_id).unwrap().unwrap();
            assert_eq!(row.agent_name, "claude_code");
        }

        #[tokio::test]
        async fn many_lines_are_all_recorded() {
            let (_d, ws) = project();
            let out = run(
                &ws,
                opts("i=0; while [ $i -lt 3000 ]; do echo $i; i=$((i+1)); done"),
            )
            .await
            .unwrap();
            assert_eq!(out.stdout_lines, 3000);
            let lines = payloads(&ws, &out.session_id, kind::STDOUT);
            assert_eq!(lines.first().unwrap(), "0\n");
            assert_eq!(lines.last().unwrap(), "2999\n");
        }

        #[tokio::test]
        async fn empty_command_is_rejected_without_session() {
            let (_d, ws) = project();
            assert!(run(&ws, opts("   ")).await.is_err());
            let n: i64 = conn(&ws)
                .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0);
        }

        fn file_events(ws: &Workspace, id: &str) -> Vec<(String, String, serde_json::Value)> {
            session::events(&conn(ws), id)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind.starts_with("file_"))
                .map(|e| {
                    (
                        e.kind,
                        e.file_path.unwrap_or_default(),
                        serde_json::from_str(&e.payload.unwrap_or_default()).unwrap(),
                    )
                })
                .collect()
        }

        #[tokio::test]
        async fn records_file_changes_made_by_the_agent() {
            let (_d, ws) = project();
            fs::write(ws.project_root.join("velho.txt"), "antes").unwrap();
            fs::write(ws.project_root.join("apagar.txt"), "tchau").unwrap();
            let out = run(
                &ws,
                opts(
                    "echo x > novo.txt; sleep 0.3; \
                     echo depois > velho.txt; sleep 0.3; \
                     rm apagar.txt; \
                     mkdir -p node_modules/pkg target .git; \
                     echo z > node_modules/pkg/a.js; echo t > target/b; echo g > .git/HEAD",
                ),
            )
            .await
            .unwrap();

            let evs = file_events(&ws, &out.session_id);
            assert_eq!(out.file_changes, evs.len());
            let find = |k: &str, p: &str| {
                evs.iter()
                    .find(|(kk, pp, _)| kk == k && pp == p)
                    .unwrap_or_else(|| panic!("sem {k} para {p}: {evs:?}"))
                    .2
                    .clone()
            };

            let created = find(kind::FILE_CREATED, "novo.txt");
            assert_eq!(created["size"], 2);
            assert_eq!(created["hash"], blake3::hash(b"x\n").to_hex().to_string());

            let modified = find(kind::FILE_MODIFIED, "velho.txt");
            assert_eq!(modified["size"], 7);
            assert_eq!(
                modified["previous_hash"],
                blake3::hash(b"antes").to_hex().to_string()
            );
            assert_eq!(
                modified["hash"],
                blake3::hash(b"depois\n").to_hex().to_string()
            );

            let deleted = find(kind::FILE_DELETED, "apagar.txt");
            assert_eq!(
                deleted["previous_hash"],
                blake3::hash(b"tchau").to_hex().to_string()
            );

            assert!(
                evs.iter().all(|(_, p, _)| !p.starts_with("node_modules")
                    && !p.starts_with("target")
                    && !p.starts_with(".git")),
                "{evs:?}"
            );

            // Eventos de arquivo vêm antes do process_exited, e o resumo conta.
            let all = session::events(&conn(&ws), &out.session_id).unwrap();
            let exited_pos = all
                .iter()
                .position(|e| e.kind == kind::PROCESS_EXITED)
                .unwrap();
            assert!(
                all[..exited_pos]
                    .iter()
                    .filter(|e| e.kind.starts_with("file_"))
                    .count()
                    == evs.len()
            );
            let exited: serde_json::Value =
                serde_json::from_str(all[exited_pos].payload.as_deref().unwrap()).unwrap();
            assert_eq!(exited["file_changes"], evs.len());
        }

        #[tokio::test]
        async fn config_ignore_is_respected_by_watcher() {
            let (_d, ws) = project();
            let mut cfg = Config::load(&ws.config()).unwrap();
            cfg.ignore.push("gerado".into());
            cfg.save(&ws.config()).unwrap();

            let out = run(
                &ws,
                opts("mkdir gerado; echo a > gerado/x.js; echo b > ok.txt"),
            )
            .await
            .unwrap();
            let paths: Vec<_> = file_events(&ws, &out.session_id)
                .into_iter()
                .map(|(_, p, _)| p)
                .collect();
            assert_eq!(paths, ["ok.txt"]);
        }

        #[tokio::test]
        async fn no_changes_means_no_file_events() {
            let (_d, ws) = project();
            fs::write(ws.project_root.join("a.txt"), "x").unwrap();
            let out = run(&ws, opts("cat a.txt")).await.unwrap();
            assert_eq!(out.file_changes, 0);
            assert!(file_events(&ws, &out.session_id).is_empty());
        }

        #[tokio::test]
        async fn failure_after_session_marks_it_failed() {
            let (_d, ws) = project();
            // Diretório de snapshots ilegível → falha no passo 2.
            let objects = ws.snapshots().join("objects");
            fs::write(&objects, "não é diretório").unwrap();
            fs::write(ws.project_root.join("f.txt"), "x").unwrap();

            assert!(run(&ws, opts("true")).await.is_err());
            let c = conn(&ws);
            let (id, status): (String, String) = c
                .query_row("SELECT id, status FROM sessions", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(status, "failed");
            assert_eq!(payloads(&ws, &id, kind::ERROR).len(), 1);
        }
    }

    #[cfg(windows)]
    mod windows {
        use super::super::*;
        use crate::workspace;
        use std::fs;

        fn project() -> (tempfile::TempDir, Workspace) {
            let dir = tempfile::tempdir().unwrap();
            let (ws, _) = workspace::init(dir.path()).unwrap();
            (dir, ws)
        }

        fn opts(command: &str) -> RunOptions {
            RunOptions {
                command: command.into(),
                agent_name: None,
                echo: false,
            }
        }

        fn payloads(ws: &Workspace, id: &str, kind: &str) -> Vec<String> {
            session::events(&db::open(&ws.database()).unwrap(), id)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == kind)
                .map(|e| e.payload.unwrap_or_default().trim_end().to_string())
                .collect()
        }

        #[tokio::test]
        async fn runs_through_cmd_and_keeps_exit_code() {
            let (_d, ws) = project();
            let out = run(&ws, opts("(echo hello)& (echo oops)1>&2& exit /b 3"))
                .await
                .unwrap();
            assert_eq!(out.status, SessionStatus::Failed);
            assert_eq!(out.exit_code, Some(3));
            assert_eq!(out.signal, None);
            assert_eq!(payloads(&ws, &out.session_id, kind::STDOUT), ["hello"]);
            assert_eq!(payloads(&ws, &out.session_id, kind::STDERR), ["oops"]);
        }

        #[tokio::test]
        async fn passes_inner_quotes_untouched() {
            let (_d, ws) = project();
            let out = run(&ws, opts(r#"echo "a  b" & echo %AGENTTRACE_SESSION_ID%"#))
                .await
                .unwrap();
            assert_eq!(out.status, SessionStatus::Completed);
            let lines = payloads(&ws, &out.session_id, kind::STDOUT);
            assert_eq!(lines[0], r#""a  b""#);
            assert_eq!(lines[1], out.session_id);
        }

        #[tokio::test]
        async fn records_files_written_by_the_agent() {
            let (_d, ws) = project();
            let out = run(&ws, opts("(echo novo)> after.txt")).await.unwrap();
            assert_eq!(out.status, SessionStatus::Completed);
            let text = fs::read_to_string(ws.project_root.join("after.txt")).unwrap();
            assert_eq!(text.trim_end(), "novo");
        }
    }
}
