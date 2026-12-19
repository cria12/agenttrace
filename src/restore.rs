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
    self, MAX_FILE_BYTES, ManifestEntry, PathEntry, RelPath, SnapshotKind, SnapshotRecord,
    SnapshotSummary, SymlinkEntry,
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
    /// Arquivos que surgiram depois do snapshot.
    pub delete: Vec<RelPath>,
    /// Symlinks a recriar (ausentes ou apontando para outro destino).
    pub links_create: Vec<SymlinkEntry>,
    /// Symlinks que surgiram depois do snapshot (o link é apagado, nunca o destino).
    pub links_delete: Vec<RelPath>,
    /// Pastas vazias do snapshot que sumiram.
    pub dirs_create: Vec<PathEntry>,
    /// Pastas vazias que surgiram depois do snapshot.
    pub dirs_delete: Vec<RelPath>,
    pub unchanged: usize,
    /// Entradas do snapshot que hoje caem em pastas ignoradas e não são tocadas.
    pub skipped_ignored: usize,
    /// Arquivos atuais que não serão apagados nem sobrescritos: grandes demais
    /// ou ilegíveis (agora ou quando o snapshot foi tirado).
    pub protected: Vec<String>,
    /// Arquivos que ficaram fora do snapshot (grandes ou ilegíveis) e não
    /// existem mais: não há como trazê-los de volta.
    pub lost: Vec<String>,
    /// Pastas (relativas) que o snapshot tinha: nunca são removidas por ficarem vazias.
    keep_dirs: HashSet<PathBuf>,
}

impl RestorePlan {
    pub fn is_empty(&self) -> bool {
        self.changes() == 0
    }
    pub fn changes(&self) -> usize {
        self.created() + self.modified() + self.deleted()
    }
    /// Arquivos, symlinks e pastas que serão criados.
    pub fn created(&self) -> usize {
        self.create.len() + self.links_create.len() + self.dirs_create.len()
    }
    pub fn modified(&self) -> usize {
        self.modify.len()
    }
    /// Arquivos, symlinks e pastas que serão apagados.
    pub fn deleted(&self) -> usize {
        self.delete.len() + self.links_delete.len() + self.dirs_delete.len()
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

/// Estado atual de um arquivo: hash do conteúdo, ou `None` se não dá para
/// copiá-lo (grande demais ou ilegível).
struct Current {
    rel: RelPath,
    abs_rel: PathBuf,
    hash: Option<String>,
}

/// Compara o projeto atual com o snapshot `target`, sem alterar nada.
pub fn plan(ws: &Workspace, ignore: &[String], target: SnapshotRecord) -> Result<RestorePlan> {
    let manifest = snapshot::load_manifest(ws, &target.hash)?;
    let ignored = snapshot::ignore_set(ignore);
    let root = &ws.project_root;
    let is_ignored = |rel: &Path| {
        rel.components()
            .any(|c| ignored.contains(c.as_os_str().to_string_lossy().as_ref()))
    };
    let v2 = manifest.tracks_links_and_dirs();

    // Estado atual, indexado pela chave estável do caminho.
    let found = snapshot::scan(ws, ignore);
    let mut current: BTreeMap<String, Current> = BTreeMap::new();
    for abs in &found.files {
        let Some(rel) = snapshot::rel_path(root, abs) else {
            continue;
        };
        let hash = match fs::metadata(abs) {
            Ok(m) if m.len() <= MAX_FILE_BYTES => {
                fs::read(abs).ok().map(|b| snapshot::hash_bytes(&b))
            }
            _ => None,
        };
        let abs_rel = abs.strip_prefix(root).unwrap_or(abs).to_path_buf();
        current.insert(rel.key(), Current { rel, abs_rel, hash });
    }

    let mut plan = RestorePlan {
        snapshot: target,
        create: Vec::new(),
        modify: Vec::new(),
        delete: Vec::new(),
        links_create: Vec::new(),
        links_delete: Vec::new(),
        dirs_create: Vec::new(),
        dirs_delete: Vec::new(),
        unchanged: 0,
        skipped_ignored: 0,
        protected: Vec::new(),
        lost: Vec::new(),
        keep_dirs: HashSet::new(),
    };

    // O que ficou fora do snapshot nunca é apagado (nem o que está dentro,
    // se era uma pasta ilegível).
    let mut untouchable: Vec<PathBuf> = Vec::new();
    for entry in &manifest.skipped {
        let rel = snapshot::safe_entry_path(&entry.path, entry.raw.as_deref())?;
        if !is_ignored(&rel) && fs::symlink_metadata(root.join(&rel)).is_err() {
            plan.lost.push(entry.path.clone());
        }
        untouchable.push(rel);
    }
    let is_untouchable = |rel: &Path| untouchable.iter().any(|u| rel.starts_with(u));

    let keep_dir = |rel: &Path, keep: &mut HashSet<PathBuf>| {
        for a in rel.ancestors().skip(1) {
            if a.as_os_str().is_empty() || !keep.insert(a.to_path_buf()) {
                break;
            }
        }
    };

    let mut wanted = HashSet::new();
    for entry in manifest.files {
        // v1 guardava nomes não UTF-8 de forma lossy: não dá para recriá-los.
        if entry.raw.is_none() && entry.path.contains('\u{FFFD}') {
            plan.lost.push(entry.path);
            continue;
        }
        let rel = snapshot::safe_entry_path(&entry.path, entry.raw.as_deref())?;
        if is_ignored(&rel) {
            plan.skipped_ignored += 1;
            continue;
        }
        keep_dir(&rel, &mut plan.keep_dirs);
        let key = snapshot::path_key(&entry.path, entry.raw.as_deref());
        wanted.insert(key.clone());
        match current.get(&key).map(|c| &c.hash) {
            Some(Some(hash)) if *hash == entry.hash => plan.unchanged += 1,
            Some(Some(_)) => plan.modify.push(entry),
            Some(None) => plan.protected.push(entry.path),
            None => plan.create.push(entry),
        }
    }
    for (key, cur) in &current {
        if wanted.contains(key) {
            continue;
        }
        if cur.hash.is_none() || is_untouchable(&cur.abs_rel) {
            plan.protected.push(cur.rel.path.clone());
        } else {
            plan.delete.push(cur.rel.clone());
        }
    }

    if v2 {
        // Symlinks: comparados pelo destino; o link em si é o que se restaura.
        let mut wanted_links: BTreeMap<String, (PathBuf, SymlinkEntry)> = BTreeMap::new();
        for link in manifest.symlinks {
            let rel = snapshot::safe_entry_path(&link.path, link.raw.as_deref())?;
            if is_ignored(&rel) {
                plan.skipped_ignored += 1;
                continue;
            }
            keep_dir(&rel, &mut plan.keep_dirs);
            wanted_links.insert(
                snapshot::path_key(&link.path, link.raw.as_deref()),
                (rel, link),
            );
        }
        for abs in &found.symlinks {
            let Some(rel) = snapshot::rel_path(root, abs) else {
                continue;
            };
            let key = rel.key();
            match wanted_links.get(&key) {
                Some((_, link)) if same_target(abs, link) => {
                    plan.unchanged += 1;
                    wanted_links.remove(&key);
                }
                Some(_) => {}
                None if is_untouchable(abs.strip_prefix(root).unwrap_or(abs)) => {
                    plan.protected.push(rel.path)
                }
                None => plan.links_delete.push(rel),
            }
        }
        plan.links_create = wanted_links.into_values().map(|(_, l)| l).collect();

        // Pastas vazias: as do snapshot voltam; as novas (vazias) saem.
        for dir in manifest.dirs {
            let rel = snapshot::safe_entry_path(&dir.path, dir.raw.as_deref())?;
            if is_ignored(&rel) {
                plan.skipped_ignored += 1;
                continue;
            }
            keep_dir(&rel, &mut plan.keep_dirs);
            plan.keep_dirs.insert(rel.clone());
            match fs::symlink_metadata(root.join(&rel)) {
                Ok(m) if m.is_dir() => plan.unchanged += 1,
                _ => plan.dirs_create.push(dir),
            }
        }
        for abs in &found.empty_dirs {
            let abs_rel = abs.strip_prefix(root).unwrap_or(abs);
            if plan.keep_dirs.contains(abs_rel) || is_untouchable(abs_rel) {
                continue;
            }
            if let Some(rel) = snapshot::rel_path(root, abs) {
                plan.dirs_delete.push(rel);
            }
        }
    }
    plan.protected.sort();
    plan.protected.dedup();
    plan.lost.sort();

    // Nenhuma escrita começa se faltar ou estiver corrompido algum objeto.
    for entry in plan.create.iter().chain(&plan.modify) {
        snapshot::read_object(ws, &entry.hash).with_context(|| {
            format!("snapshot incompleto: não dá para restaurar {}", entry.path)
        })?;
    }
    Ok(plan)
}

/// O symlink em `abs` já aponta para o destino registrado?
fn same_target(abs: &Path, link: &SymlinkEntry) -> bool {
    #[cfg(unix)]
    {
        snapshot::link_target(abs)
            .is_some_and(|(t, raw)| t == link.target && raw == link.target_raw)
    }
    #[cfg(not(unix))]
    {
        let _ = (abs, link);
        false
    }
}

/// Sessões ainda em andamento (um agente rodando agora).
/// Antes de contar, fecha as sessões órfãs (processo morto).
pub fn active_sessions(conn: &Connection) -> Result<i64> {
    crate::session::reap_stale(conn)?;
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
                    "created": plan.created(),
                    "modified": plan.modified(),
                    "deleted": plan.deleted(),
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
                created: plan.created(),
                modified: plan.modified(),
                deleted: plan.deleted(),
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
    let keep: HashSet<PathBuf> = plan.keep_dirs.iter().map(|d| root.join(d)).collect();

    // 1. Arquivos e symlinks novos (o link é apagado, nunca o destino).
    for (rels, event_kind) in [
        (&plan.delete, kind::FILE_DELETED),
        (&plan.links_delete, kind::FILE_DELETED),
    ] {
        for rel in rels {
            let abs = root.join(snapshot::safe_entry_path(&rel.path, rel.raw.as_deref())?);
            ensure_no_symlink_parents(root, &abs)?;
            fs::remove_file(&abs)
                .with_context(|| format!("não foi possível apagar {}", rel.path))?;
            remove_empty_parents(root, &abs, &keep);
            record(event_kind, &rel.path)?;
        }
    }
    // 2. Pastas vazias novas, das mais fundas para as mais rasas.
    let mut dirs: Vec<_> = plan.dirs_delete.iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.path.matches('/').count()));
    for rel in dirs {
        let abs = root.join(snapshot::safe_entry_path(&rel.path, rel.raw.as_deref())?);
        ensure_no_symlink_parents(root, &abs)?;
        match fs::remove_dir(&abs) {
            Ok(()) => remove_empty_parents(root, &abs, &keep),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("não foi possível apagar {}/", rel.path));
            }
        }
    }
    // 3. Pastas vazias do snapshot.
    for dir in &plan.dirs_create {
        let abs = root.join(snapshot::safe_entry_path(&dir.path, dir.raw.as_deref())?);
        create_parents(root, &abs)?;
        match fs::symlink_metadata(&abs) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => bail!("{} existe e não é uma pasta", abs.display()),
            Err(_) => fs::create_dir(&abs)
                .with_context(|| format!("não foi possível criar {}/", dir.path))?,
        }
    }
    // 4. Conteúdo dos arquivos.
    for (entries, event_kind) in [
        (&plan.create, kind::FILE_CREATED),
        (&plan.modify, kind::FILE_MODIFIED),
    ] {
        for entry in entries {
            let bytes = snapshot::read_object(ws, &entry.hash)?;
            let abs = root.join(snapshot::safe_entry_path(
                &entry.path,
                entry.raw.as_deref(),
            )?);
            write_file(root, &abs, &bytes)
                .with_context(|| format!("não foi possível restaurar {}", entry.path))?;
            record(event_kind, &entry.path)?;
        }
    }
    // 5. Symlinks, por último: nada mais é escrito depois deles.
    for link in &plan.links_create {
        let abs = root.join(snapshot::safe_entry_path(&link.path, link.raw.as_deref())?);
        create_link(root, &abs, link)
            .with_context(|| format!("não foi possível recriar o symlink {}", link.path))?;
        record(kind::FILE_CREATED, &link.path)?;
    }
    Ok(())
}

#[cfg(unix)]
fn create_link(root: &Path, abs: &Path, link: &SymlinkEntry) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    create_parents(root, abs)?;
    let target: PathBuf = match &link.target_raw {
        Some(raw) => {
            let bytes = snapshot::from_hex(raw)
                .with_context(|| format!("destino inválido no snapshot: {}", link.target))?;
            std::ffi::OsStr::from_bytes(&bytes).into()
        }
        None => link.target.clone().into(),
    };
    match fs::symlink_metadata(abs) {
        Ok(m) if m.file_type().is_symlink() => fs::remove_file(abs)?,
        Ok(_) => bail!("{} já existe e não é um symlink", abs.display()),
        Err(_) => {}
    }
    std::os::unix::fs::symlink(target, abs)?;
    Ok(())
}

#[cfg(not(unix))]
fn create_link(_root: &Path, abs: &Path, _link: &SymlinkEntry) -> Result<()> {
    bail!("symlinks só são restaurados no Unix: {}", abs.display())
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

/// Remove pastas que ficaram vazias após apagar `abs`, sem subir além da raiz
/// e sem tocar nas pastas que o snapshot tinha.
fn remove_empty_parents(root: &Path, abs: &Path, keep: &HashSet<PathBuf>) {
    let mut dir = abs.parent();
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) || keep.contains(d) || fs::remove_dir(d).is_err() {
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
        assert_eq!(
            plan.delete
                .iter()
                .map(|r| r.path.as_str())
                .collect::<Vec<_>>(),
            ["lixo/novo.txt"]
        );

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
    fn symlinked_directory_is_replaced_without_writing_through_it() {
        use std::os::unix::fs::symlink;
        let p = Project::new();
        p.write("dir/a.txt", "1");
        let before = p.run_snapshot();
        let outside = tempfile::tempdir().unwrap();
        fs::remove_dir_all(p.path("dir")).unwrap();
        symlink(outside.path(), p.path("dir")).unwrap();

        let plan = p.plan(&before);
        assert_eq!(plan.links_delete.len(), 1);
        apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap();
        assert!(!outside.path().join("a.txt").exists(), "nada escrito fora");
        assert!(fs::symlink_metadata(p.path("dir")).unwrap().is_dir());
        assert_eq!(p.read("dir/a.txt"), "1");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_round_trip() {
        use std::os::unix::ffi::OsStrExt;
        let p = Project::new();
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
        // APFS (macOS) e alguns outros sistemas de arquivos recusam nomes que
        // não são UTF-8 válido: lá esse caso nem pode acontecer.
        if let Err(e) = fs::write(p.path(".").join(name), "v1") {
            eprintln!("pulando: o sistema de arquivos recusa nomes não UTF-8 ({e})");
            return;
        }
        let before = p.run_snapshot();
        fs::write(p.path(".").join(name), "v2").unwrap();
        let novo = std::ffi::OsStr::from_bytes(b"novo\xff.txt");
        fs::write(p.path(".").join(novo), "x").unwrap();

        let plan = p.plan(&before);
        assert_eq!((plan.modify.len(), plan.delete.len()), (1, 1));
        apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap();
        assert_eq!(fs::read(p.path(".").join(name)).unwrap(), b"v1");
        assert!(!p.path(".").join(novo).exists());

        fs::remove_file(p.path(".").join(name)).unwrap();
        let plan = p.plan(&before);
        assert_eq!(plan.create.len(), 1);
        apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap();
        assert_eq!(fs::read(p.path(".").join(name)).unwrap(), b"v1");
    }

    #[test]
    fn files_left_out_of_the_snapshot_are_never_deleted() {
        let p = Project::new();
        p.write("a.txt", "1");
        let big = p.path("grande.bin");
        fs::File::create(&big)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        let before = p.run_snapshot();
        p.write("a.txt", "2");

        let plan = p.plan(&before);
        assert!(plan.delete.is_empty(), "{:?}", plan.delete);
        assert_eq!(plan.protected, ["grande.bin"]);
        apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap();
        assert!(big.exists());
        assert_eq!(p.read("a.txt"), "1");

        fs::remove_file(&big).unwrap();
        assert_eq!(p.plan(&before).lost, ["grande.bin"]);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_restored_as_links() {
        use std::os::unix::fs::symlink;
        let p = Project::new();
        p.write("alvo.txt", "conteudo");
        symlink("alvo.txt", p.path("link")).unwrap();
        let before = p.run_snapshot();

        fs::remove_file(p.path("link")).unwrap();
        symlink("outro", p.path("novo-link")).unwrap();
        let plan = p.plan(&before);
        assert_eq!((plan.links_create.len(), plan.links_delete.len()), (1, 1));
        apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap();
        assert_eq!(
            fs::read_link(p.path("link")).unwrap(),
            Path::new("alvo.txt")
        );
        assert!(fs::symlink_metadata(p.path("novo-link")).is_err());

        // Destino trocado: o link é refeito, o arquivo de destino não é tocado.
        fs::remove_file(p.path("link")).unwrap();
        symlink("alvo-errado", p.path("link")).unwrap();
        let plan = p.plan(&before);
        assert_eq!(plan.links_create.len(), 1);
        apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap();
        assert_eq!(
            fs::read_link(p.path("link")).unwrap(),
            Path::new("alvo.txt")
        );
        assert_eq!(p.read("alvo.txt"), "conteudo");
        assert!(p.plan(&before).is_empty());
    }

    #[test]
    fn empty_directories_are_restored_and_removed() {
        let p = Project::new();
        fs::create_dir_all(p.path("vazia/sub")).unwrap();
        p.write("cheia/a.txt", "1");
        let before = p.run_snapshot();

        fs::remove_dir_all(p.path("vazia")).unwrap();
        fs::create_dir_all(p.path("nova/funda")).unwrap();
        fs::remove_file(p.path("cheia/a.txt")).unwrap();
        let plan = p.plan(&before);
        assert_eq!(plan.dirs_create.len(), 1);
        assert_eq!(plan.dirs_delete.len(), 1);
        apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap();
        assert!(p.path("vazia/sub").is_dir());
        assert!(!p.path("nova").exists());
        assert_eq!(p.read("cheia/a.txt"), "1");
        assert!(p.plan(&before).is_empty());
    }

    #[test]
    fn deleting_a_file_keeps_directories_the_snapshot_had() {
        let p = Project::new();
        fs::create_dir_all(p.path("logs")).unwrap();
        let before = p.run_snapshot();
        p.write("logs/novo.log", "x");
        let plan = p.plan(&before);
        apply(&p.conn, &p.ws, &p.ignore, &plan, false).unwrap();
        assert!(p.path("logs").is_dir());
        assert!(!p.path("logs/novo.log").exists());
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
