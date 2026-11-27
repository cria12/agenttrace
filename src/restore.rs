//! Memória temporal: devolve o projeto ao estado de um snapshot.
//!
//! O restore é feito em duas fases:
//!
//! 1. [`plan`] compara a árvore atual com o manifesto do snapshot e confere
//!    todos os objetos necessários **sem tocar em nada**. É o que a CLI mostra
//!    antes de pedir confirmação (e o que `--dry-run` imprime).
//! 2. [`apply`] tira um snapshot `pre_restore` do estado atual (para que o
//!    próprio restore possa ser desfeito), apaga o que o snapshot não tinha e
//!    regrava o que mudou, registrando tudo como uma sessão no banco.
//!
//! Garantias:
//! - `.agenttrace/` (banco, snapshots, config) nunca é lida como parte do
//!   projeto nem escrita pelo restore;
//! - caminhos do manifesto são validados: nada absoluto, nada de `..`, nada
//!   dentro de `.agenttrace`;
//! - pastas ignoradas (`node_modules`, `target`...) ficam intactas;
//! - objetos corrompidos ou ausentes abortam o restore antes de qualquer escrita;
//! - symlinks não são seguidos: um symlink no caminho aborta, um symlink no
//!   destino é substituído pelo arquivo, nunca escrito através dele;
//! - arquivos que o AgentTrace não consegue guardar (grandes demais ou
//!   ilegíveis) não são apagados nem sobrescritos.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde_json::json;

use crate::now_ms;
use crate::session::{self, NewEvent, SessionStatus, kind};
use crate::snapshot::{
    self, MAX_FILE_BYTES, ManifestEntry, SnapshotKind, SnapshotRecord, SnapshotSummary,
};
use crate::workspace::{DIR_NAME, Workspace};

/// Nome do "agente" das sessões criadas pelo próprio AgentTrace.
pub const AGENT_NAME: &str = "agenttrace";

/// O que um restore faria.
#[derive(Debug, Clone)]
pub struct RestorePlan {
    pub snapshot: SnapshotRecord,
    /// Arquivos que existiam no snapshot e sumiram.
    pub create: Vec<ManifestEntry>,
    /// Arquivos cujo conteúdo mudou desde o snapshot.
    pub modify: Vec<ManifestEntry>,
    /// Arquivos que surgiram depois do snapshot (caminhos relativos).
    pub delete: Vec<String>,
    pub unchanged: usize,
    /// Entradas do snapshot que hoje caem em pastas ignoradas e não são tocadas.
    pub skipped_ignored: usize,
    /// Arquivos atuais que não serão apagados nem sobrescritos (grandes demais
    /// para o snapshot de segurança, ou ilegíveis).
    pub protected: Vec<String>,
}

impl RestorePlan {
    pub fn is_empty(&self) -> bool {
        self.create.is_empty() && self.modify.is_empty() && self.delete.is_empty()
    }
    pub fn changes(&self) -> usize {
        self.create.len() + self.modify.len() + self.delete.len()
    }
}

/// O que um restore fez.
#[derive(Debug, Clone)]
pub struct RestoreReport {
    pub session_id: String,
    /// Snapshot do estado anterior ao restore: restaurá-lo desfaz a operação.
    pub backup: SnapshotSummary,
    pub created: usize,
    pub modified: usize,
    pub deleted: usize,
}

/// Valida um caminho vindo de um manifesto e o transforma em relativo seguro.
pub fn safe_relative(path: &str) -> Result<PathBuf> {
    let invalid = || anyhow::anyhow!("caminho inválido no manifesto: {path:?}");
    if path.is_empty() || path.contains('\0') || path.contains('\\') {
        return Err(invalid());
    }
    let mut out = PathBuf::new();
    for seg in path.split('/') {
        let mut comps = Path::new(seg).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(c)), None) if c == seg => out.push(c),
            _ => return Err(invalid()),
        }
        if seg == DIR_NAME {
            bail!("o manifesto tenta escrever em {DIR_NAME}/: {path:?}");
        }
    }
    Ok(out)
}

/// Compara o projeto atual com o snapshot `target`, sem alterar nada.
pub fn plan(ws: &Workspace, ignore: &[String], target: SnapshotRecord) -> Result<RestorePlan> {
    let manifest = snapshot::load_manifest(ws, &target.hash)?;
    let ignored = snapshot::ignore_set(ignore);

    // Estado atual: caminho relativo -> hash (ou None se não pudermos ler).
    let (paths, _) = snapshot::scan(ws, ignore);
    let mut current: BTreeMap<String, Option<String>> = BTreeMap::new();
    for abs in paths {
        let rel = snapshot::relative(&ws.project_root, &abs);
        let hash = match fs::metadata(&abs) {
            Ok(m) if m.len() <= MAX_FILE_BYTES => {
                fs::read(&abs).ok().map(|b| snapshot::hash_bytes(&b))
            }
            _ => None,
        };
        current.insert(rel, hash);
    }

    let mut plan = RestorePlan {
        snapshot: target,
        create: Vec::new(),
        modify: Vec::new(),
        delete: Vec::new(),
        unchanged: 0,
        skipped_ignored: 0,
        protected: Vec::new(),
    };
    let mut wanted = HashSet::new();
    for entry in manifest.files {
        let rel = safe_relative(&entry.path)?;
        if rel
            .components()
            .any(|c| ignored.contains(c.as_os_str().to_string_lossy().as_ref()))
        {
            plan.skipped_ignored += 1;
            continue;
        }
        wanted.insert(entry.path.clone());
        match current.get(&entry.path) {
            Some(Some(hash)) if *hash == entry.hash => plan.unchanged += 1,
            Some(Some(_)) => plan.modify.push(entry),
            Some(None) => plan.protected.push(entry.path),
            None => plan.create.push(entry),
        }
    }
    for (rel, hash) in &current {
        if wanted.contains(rel) {
            continue;
        }
        match hash {
            Some(_) => plan.delete.push(rel.clone()),
            None => plan.protected.push(rel.clone()),
        }
    }
    plan.protected.sort();

    // Nenhuma escrita começa se faltar ou estiver corrompido algum objeto.
    for entry in plan.create.iter().chain(&plan.modify) {
        snapshot::read_object(ws, &entry.hash).with_context(|| {
            format!("snapshot incompleto: não dá para restaurar {}", entry.path)
        })?;
    }
    Ok(plan)
}

/// Sessões ainda em andamento (um agente rodando agora).
pub fn active_sessions(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM sessions WHERE status = 'active'",
        [],
        |r| r.get(0),
    )?)
}

/// Executa o plano. `force` ignora a existência de sessões ativas.
pub fn apply(
    conn: &Connection,
    ws: &Workspace,
    ignore: &[String],
    plan: &RestorePlan,
    force: bool,
) -> Result<RestoreReport> {
    if !force {
        let active = active_sessions(conn)?;
        if active > 0 {
            bail!(
                "há {active} sessão(ões) ativa(s): um agente pode estar mexendo no projeto agora. \
                 Espere terminar ou use --force (se a sessão ficou órfã após uma queda)"
            );
        }
    }

    let clock = Instant::now();
    let target = &plan.snapshot;
    let command = format!("restore {}", target.id);
    let session_id = session::create(conn, AGENT_NAME, &command, now_ms())?;
    let event = |kind: &'static str, file: Option<&str>, payload: serde_json::Value| {
        session::add_event(
            conn,
            &NewEvent {
                session_id: &session_id,
                kind,
                file_path: file,
                command: None,
                payload: Some(&payload.to_string()),
                timestamp: now_ms(),
            },
        )
    };
    event(
        kind::SESSION_STARTED,
        None,
        json!({ "restore_to": target.id, "hash": target.hash, "changes": plan.changes() }),
    )?;

    // Rede de segurança: o estado atual vira um snapshot antes de qualquer escrita.
    let short = &target.id[..8.min(target.id.len())];
    let label = format!("antes de restaurar {short}");
    let backup = match snapshot::create(
        conn,
        ws,
        &session_id,
        ignore,
        SnapshotKind::PreRestore,
        Some(&label),
        now_ms(),
    ) {
        Ok(b) => b,
        Err(err) => {
            let _ = event(kind::ERROR, None, json!({ "message": format!("{err:#}") }));
            let elapsed = clock.elapsed().as_millis() as i64;
            let _ = session::finish(
                conn,
                &session_id,
                now_ms(),
                SessionStatus::Failed,
                None,
                elapsed,
            );
            return Err(
                err.context("não foi possível tirar o snapshot de segurança; nada foi alterado")
            );
        }
    };
    event(
        kind::SNAPSHOT_CREATED,
        None,
        json!({ "snapshot_id": backup.id, "hash": backup.hash, "files": backup.files }),
    )?;

    let result = write_plan(ws, plan, |kind, path| {
        event(kind, Some(path), json!({ "restored_from": target.id })).map(|_| ())
    });
    let elapsed = clock.elapsed().as_millis() as i64;
    match result {
        Ok(()) => {
            event(
                kind::RESTORE_COMPLETED,
                None,
                json!({
                    "snapshot_id": target.id,
                    "backup_id": backup.id,
                    "created": plan.create.len(),
                    "modified": plan.modify.len(),
                    "deleted": plan.delete.len(),
                }),
            )?;
            session::finish(
                conn,
                &session_id,
                now_ms(),
                SessionStatus::Completed,
                None,
                elapsed,
            )?;
            Ok(RestoreReport {
                session_id,
                created: plan.create.len(),
                modified: plan.modify.len(),
                deleted: plan.delete.len(),
                backup,
            })
        }
        Err(err) => {
            let _ = event(kind::ERROR, None, json!({ "message": format!("{err:#}") }));
            let _ = session::finish(
                conn,
                &session_id,
                now_ms(),
                SessionStatus::Failed,
                None,
                elapsed,
            );
            Err(err.context(format!(
                "restore interrompido no meio; o estado anterior está no snapshot {} \
                 (`ianinja-agenttrace restore {}`)",
                backup.id, backup.id
            )))
        }
    }
}

fn write_plan(
    ws: &Workspace,
    plan: &RestorePlan,
    mut record: impl FnMut(&'static str, &str) -> Result<()>,
) -> Result<()> {
    let root = &ws.project_root;
    for rel in &plan.delete {
        let abs = root.join(safe_relative(rel)?);
        ensure_no_symlink_parents(root, &abs)?;
        fs::remove_file(&abs).with_context(|| format!("não foi possível apagar {rel}"))?;
        remove_empty_parents(root, &abs);
        record(kind::FILE_DELETED, rel)?;
    }
    for (entries, event_kind) in [
        (&plan.create, kind::FILE_CREATED),
        (&plan.modify, kind::FILE_MODIFIED),
    ] {
        for entry in entries {
            let bytes = snapshot::read_object(ws, &entry.hash)?;
            let abs = root.join(safe_relative(&entry.path)?);
            write_file(root, &abs, &bytes)
                .with_context(|| format!("não foi possível restaurar {}", entry.path))?;
            record(event_kind, &entry.path)?;
        }
    }
    Ok(())
}

/// Recusa caminhos que atravessam um symlink (poderiam levar para fora do projeto).
fn ensure_no_symlink_parents(root: &Path, abs: &Path) -> Result<()> {
    let rel = abs
        .strip_prefix(root)
        .expect("caminho sempre dentro do projeto");
    let mut cur = root.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for c in &comps[..comps.len().saturating_sub(1)] {
        cur.push(c);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                bail!(
                    "{} é um symlink; restore recusado por segurança",
                    cur.display()
                )
            }
            _ => {}
        }
    }
    Ok(())
}

fn create_parents(root: &Path, abs: &Path) -> Result<()> {
    ensure_no_symlink_parents(root, abs)?;
    let rel = abs
        .strip_prefix(root)
        .expect("caminho sempre dentro do projeto");
    let mut cur = root.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for c in &comps[..comps.len().saturating_sub(1)] {
        cur.push(c);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => bail!("{} existe e não é uma pasta", cur.display()),
            Err(e) if e.kind() == ErrorKind::NotFound => fs::create_dir(&cur)?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Grava via temporário + rename, preservando as permissões do arquivo atual.
fn write_file(root: &Path, abs: &Path, bytes: &[u8]) -> Result<()> {
    create_parents(root, abs)?;
    let existing = fs::symlink_metadata(abs).ok();
    if existing.as_ref().is_some_and(|m| m.is_dir()) {
        bail!("{} é uma pasta", abs.display());
    }
    let parent = abs.parent().expect("arquivo sempre tem pai");
    let tmp = parent.join(format!(
        ".{}.agenttrace-restore-{}",
        abs.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    fs::write(&tmp, bytes)?;
    if let Some(m) = existing.filter(|m| m.is_file()) {
        let _ = fs::set_permissions(&tmp, m.permissions());
    }
    if let Err(e) = fs::rename(&tmp, abs) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Remove pastas que ficaram vazias após apagar `abs`, sem subir além da raiz.
fn remove_empty_parents(root: &Path, abs: &Path) {
    let mut dir = abs.parent();
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) || fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

/// `ianinja-agenttrace snapshot`: snapshot manual registrado como sessão própria.
pub fn manual_snapshot(
    conn: &Connection,
    ws: &Workspace,
    ignore: &[String],
    label: Option<&str>,
) -> Result<SnapshotSummary> {
    let started = now_ms();
    let session_id = session::create(conn, AGENT_NAME, "snapshot", started)?;
    let result = snapshot::create(
        conn,
        ws,
        &session_id,
        ignore,
        SnapshotKind::Manual,
        label,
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
                        &json!({ "snapshot_id": snap.id, "hash": snap.hash, "files": snap.files, "bytes": snap.bytes })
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
    use crate::config::Config;
    use crate::db;
    use crate::workspace;

    struct Project {
        _dir: tempfile::TempDir,
        ws: Workspace,
        conn: Connection,
        ignore: Vec<String>,
    }

    impl Project {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (ws, _) = workspace::init(dir.path()).unwrap();
            let mut conn = db::open(&ws.database()).unwrap();
            db::migrate(&mut conn).unwrap();
            let ignore = Config::load(&ws.config()).unwrap().ignore;
            Self {
                _dir: dir,
                ws,
                conn,
                ignore,
            }
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.ws.project_root.join(rel)
        }
        fn write(&self, rel: &str, content: &str) {
            let p = self.path(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }
        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.path(rel)).unwrap()
        }
        /// Simula o início de um `run`: snapshot do tipo `run`.
        fn run_snapshot(&self) -> SnapshotRecord {
            let sid = session::create(&self.conn, "agente", "agente --edita", now_ms()).unwrap();
            let snap = snapshot::create(
                &self.conn,
                &self.ws,
                &sid,
                &self.ignore,
                SnapshotKind::Run,
                None,
                now_ms(),
            )
            .unwrap();
            session::finish(
                &self.conn,
                &sid,
                now_ms(),
                SessionStatus::Completed,
                Some(0),
                1,
            )
            .unwrap();
            snapshot::resolve(&self.conn, Some(&snap.id)).unwrap()
        }
        fn plan(&self, target: &SnapshotRecord) -> RestorePlan {
            plan(&self.ws, &self.ignore, target.clone()).unwrap()
        }
        fn restore(&self, target: &SnapshotRecord) -> RestoreReport {
            let p = self.plan(target);
            apply(&self.conn, &self.ws, &self.ignore, &p, false).unwrap()
        }
    }

    #[test]
    fn create_modify_restore_validate() {
        let p = Project::new();
        // Criar arquivo.
        p.write("src/main.rs", "fn main() {}\n");
        p.write("README.md", "original\n");
        let before = p.run_snapshot();

        // O "agente" modifica, apaga e cria.
        p.write("src/main.rs", "fn main() { panic!() }\n");
        fs::remove_file(p.path("README.md")).unwrap();
        p.write("lixo/novo.txt", "gerado pelo agente");

        let plan = p.plan(&before);
        assert_eq!(
            plan.modify.iter().map(|e| &e.path).collect::<Vec<_>>(),
            ["src/main.rs"]
        );
        assert_eq!(
            plan.create.iter().map(|e| &e.path).collect::<Vec<_>>(),
            ["README.md"]
        );
        assert_eq!(plan.delete, ["lixo/novo.txt"]);

        // Restaurar.
        let report = p.restore(&before);
        assert_eq!((report.created, report.modified, report.deleted), (1, 1, 1));

        // Validar.
        assert_eq!(p.read("src/main.rs"), "fn main() {}\n");
        assert_eq!(p.read("README.md"), "original\n");
        assert!(!p.path("lixo").exists(), "pasta que ficou vazia é removida");
        assert!(p.plan(&before).is_empty(), "projeto idêntico ao snapshot");

        // Sessão do restore registrada com eventos.
        let row = session::get(&p.conn, &report.session_id).unwrap().unwrap();
        assert_eq!(row.agent_name, AGENT_NAME);
        assert_eq!(row.status, SessionStatus::Completed);
        let kinds: Vec<_> = session::events(&p.conn, &report.session_id)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert!(kinds.contains(&kind::RESTORE_COMPLETED.to_string()));
        assert!(kinds.contains(&kind::FILE_DELETED.to_string()));
    }

    #[test]
    fn preserves_agenttrace_database_and_history() {
        let p = Project::new();
        p.write("a.txt", "1");
        let before = p.run_snapshot();
        p.write("a.txt", "2");

        let db_sessions_before = p
            .conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0))
            .unwrap();
        let config_before = fs::read(p.ws.config()).unwrap();
        p.restore(&before);

        // Banco intacto (mais a sessão do restore), config intocado, objetos ainda lá.
        let db_sessions_after = p
            .conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0))
            .unwrap();
        assert_eq!(db_sessions_after, db_sessions_before + 1);
        assert_eq!(fs::read(p.ws.config()).unwrap(), config_before);
        assert!(snapshot::manifest_path(&p.ws, &before.hash).is_file());
        assert!(p.ws.database().is_file());
    }

    #[test]
    fn pre_restore_backup_allows_undo() {
        let p = Project::new();
        p.write("a.txt", "antes");
        let before = p.run_snapshot();
        p.write("a.txt", "trabalho do agente que eu quero de volta");

        let report = p.restore(&before);
        assert_eq!(p.read("a.txt"), "antes");

        let backup = snapshot::resolve(&p.conn, Some(&report.backup.id)).unwrap();
        assert_eq!(backup.kind, SnapshotKind::PreRestore);
        p.restore(&backup);
        assert_eq!(p.read("a.txt"), "trabalho do agente que eu quero de volta");
    }

    #[test]
    fn ignored_dirs_are_left_alone() {
        let p = Project::new();
        p.write("a.txt", "1");
        let before = p.run_snapshot();
        p.write("node_modules/pkg/index.js", "dep");
        p.write("target/debug/bin", "build");

        let plan = p.plan(&before);
        assert!(plan.is_empty(), "{plan:?}");
        p.restore(&before);
        assert_eq!(p.read("node_modules/pkg/index.js"), "dep");
        assert_eq!(p.read("target/debug/bin"), "build");
    }

    #[test]
    fn refuses_while_agent_is_running_unless_forced() {
        let p = Project::new();
        p.write("a.txt", "1");
        let before = p.run_snapshot();
        p.write("a.txt", "2");
        session::create(&p.conn, "agente", "rodando", now_ms()).unwrap();

        let plan = p.plan(&before);
        let err = apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap_err();
        assert!(err.to_string().contains("ativa"));
        assert_eq!(p.read("a.txt"), "2", "nada foi alterado");

        apply(&p.conn, &p.ws, &p.ignore, &plan, true).unwrap();
        assert_eq!(p.read("a.txt"), "1");
    }

    #[test]
    fn corrupted_object_aborts_before_any_write() {
        let p = Project::new();
        p.write("a.txt", "1");
        p.write("b.txt", "2");
        let before = p.run_snapshot();
        p.write("a.txt", "x");
        p.write("b.txt", "y");
        p.write("novo.txt", "z");

        let hash = snapshot::hash_bytes(b"2");
        fs::write(snapshot::object_path(&p.ws, &hash), "adulterado").unwrap();
        assert!(plan(&p.ws, &p.ignore, before).is_err());
        assert_eq!(p.read("a.txt"), "x");
        assert!(p.path("novo.txt").exists());
    }

    #[test]
    fn rejects_malicious_manifest_paths() {
        for bad in [
            "../fora.txt",
            "/etc/passwd",
            "a/../../b",
            "./a",
            "a//b",
            "",
            ".agenttrace/database.sqlite",
            "x/.agenttrace/y",
            "a\\..\\b",
        ] {
            assert!(safe_relative(bad).is_err(), "{bad:?} deveria ser recusado");
        }
        assert_eq!(
            safe_relative("src/a.rs").unwrap(),
            PathBuf::from("src/a.rs")
        );
        assert_eq!(safe_relative(".env").unwrap(), PathBuf::from(".env"));
    }

    #[test]
    fn plan_is_read_only() {
        let p = Project::new();
        p.write("a.txt", "1");
        let before = p.run_snapshot();
        p.write("a.txt", "2");
        p.write("b.txt", "3");
        let plan = p.plan(&before);
        assert_eq!(plan.changes(), 2);
        assert_eq!(p.read("a.txt"), "2");
        assert_eq!(p.read("b.txt"), "3");
        assert_eq!(
            snapshot::list(&p.conn).unwrap().len(),
            1,
            "dry-run não cria snapshot"
        );
    }

    #[cfg(unix)]
    #[test]
    fn keeps_permissions_and_replaces_symlink_without_following() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let p = Project::new();
        p.write("run.sh", "#!/bin/sh\necho ok\n");
        fs::set_permissions(p.path("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        p.write("conf.txt", "original");
        let before = p.run_snapshot();

        p.write("run.sh", "#!/bin/sh\nrm -rf /\n");
        // O agente troca conf.txt por um symlink para fora do projeto.
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), "fora").unwrap();
        fs::remove_file(p.path("conf.txt")).unwrap();
        symlink(outside.path(), p.path("conf.txt")).unwrap();

        p.restore(&before);
        assert_eq!(p.read("run.sh"), "#!/bin/sh\necho ok\n");
        let mode = fs::metadata(p.path("run.sh")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert!(
            !fs::symlink_metadata(p.path("conf.txt"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(p.read("conf.txt"), "original");
        assert_eq!(
            fs::read_to_string(outside.path()).unwrap(),
            "fora",
            "alvo do symlink intacto"
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_write_through_symlinked_directory() {
        use std::os::unix::fs::symlink;
        let p = Project::new();
        p.write("dir/a.txt", "1");
        let before = p.run_snapshot();
        let outside = tempfile::tempdir().unwrap();
        fs::remove_dir_all(p.path("dir")).unwrap();
        symlink(outside.path(), p.path("dir")).unwrap();

        let plan = p.plan(&before);
        let err = apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap_err();
        assert!(format!("{err:#}").contains("symlink"), "{err:#}");
        assert!(!outside.path().join("a.txt").exists());
    }

    #[test]
    fn manual_snapshot_records_its_own_session() {
        let p = Project::new();
        p.write("a.txt", "1");
        let snap =
            manual_snapshot(&p.conn, &p.ws, &p.ignore, Some("antes da refatoração")).unwrap();
        let rec = snapshot::resolve(&p.conn, Some(&snap.id)).unwrap();
        assert_eq!(rec.kind, SnapshotKind::Manual);
        assert_eq!(rec.describe(), "antes da refatoração");
        let row = session::get(&p.conn, &rec.session_id).unwrap().unwrap();
        assert_eq!(row.status, SessionStatus::Completed);
        assert_eq!(active_sessions(&p.conn).unwrap(), 0);
    }
}
