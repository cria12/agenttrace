//! Snapshots do projeto, endereçados por conteúdo (BLAKE3).
//!
//! ```text
//! .agenttrace/snapshots/
//! ├── objects/ab/abcdef…   conteúdo de cada arquivo, deduplicado por hash
//! └── manifests/<hash>.json lista de (caminho, hash, tamanho) do snapshot
//! ```
//!
//! O hash do snapshot é o BLAKE3 do manifesto: dois snapshots de uma árvore
//! idêntica têm o mesmo hash e não ocupam espaço extra.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::workspace::{DIR_NAME, Workspace};

/// Arquivos maiores que isto ficam fora do snapshot (registrados em `skipped`).
pub const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// v2: nomes não UTF-8 (`raw`), arquivos pulados, pastas vazias e symlinks.
pub const MANIFEST_VERSION: u32 = 2;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// Caminho relativo à raiz do projeto, com `/` como separador.
    pub path: String,
    /// Bytes exatos do caminho em hex, quando `path` não os representa
    /// (nome não UTF-8 ou com `\`). Só existe no Unix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    pub hash: String,
    pub size: u64,
}

/// Um caminho sem conteúdo associado (arquivo pulado ou pasta vazia).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PathEntry {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymlinkEntry {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// Destino do link, como `readlink` devolve (não é seguido).
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_raw: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub files: Vec<ManifestEntry>,
    /// Arquivos (ou pastas ilegíveis) que existiam mas não foram copiados:
    /// grandes demais ou ilegíveis. O restore nunca os apaga.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<PathEntry>,
    /// Pastas vazias (as demais são implícitas nos caminhos dos arquivos).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<PathEntry>,
    /// Symlinks (só no Unix). Nunca são seguidos.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symlinks: Vec<SymlinkEntry>,
}

impl Manifest {
    /// Manifestos v1 não registravam symlinks nem pastas vazias: o restore
    /// não deve mexer neles.
    pub fn tracks_links_and_dirs(&self) -> bool {
        self.version >= 2
    }
}

/// Caminho relativo com a chave estável usada para comparar árvores.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelPath {
    /// Forma legível (com `\u{FFFD}` no lugar de bytes inválidos).
    pub path: String,
    /// Bytes exatos em hex, quando `path` não basta.
    pub raw: Option<String>,
}

impl RelPath {
    pub fn key(&self) -> String {
        path_key(&self.path, self.raw.as_deref())
    }

    pub fn entry(&self) -> PathEntry {
        PathEntry {
            path: self.path.clone(),
            raw: self.raw.clone(),
        }
    }
}

/// Chave de comparação: os bytes exatos quando existem, senão o caminho.
pub fn path_key(path: &str, raw: Option<&str>) -> String {
    match raw {
        Some(raw) => format!("\0{raw}"),
        None => path.to_owned(),
    }
}

pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Converte bytes de um nome (ou destino de link) em texto + hex opcional.
#[cfg(unix)]
fn text_and_raw(bytes: &[u8]) -> (String, Option<String>) {
    match std::str::from_utf8(bytes) {
        Ok(s) if !s.contains('\\') => (s.to_owned(), None),
        _ => (
            String::from_utf8_lossy(bytes).into_owned(),
            Some(to_hex(bytes)),
        ),
    }
}

/// Caminho de `abs` relativo a `root`. `None` só quando não dá para
/// representá-lo (fora da raiz, ou nome inválido fora do Unix).
pub fn rel_path(root: &Path, abs: &Path) -> Option<RelPath> {
    let rel = abs.strip_prefix(root).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes = Vec::new();
        for c in rel.components() {
            let std::path::Component::Normal(name) = c else {
                return None;
            };
            if !bytes.is_empty() {
                bytes.push(b'/');
            }
            bytes.extend_from_slice(name.as_bytes());
        }
        if bytes.is_empty() {
            return None;
        }
        let (path, raw) = text_and_raw(&bytes);
        Some(RelPath { path, raw })
    }
    #[cfg(not(unix))]
    {
        let mut parts = Vec::new();
        for c in rel.components() {
            let std::path::Component::Normal(name) = c else {
                return None;
            };
            parts.push(name.to_str()?);
        }
        if parts.is_empty() {
            return None;
        }
        Some(RelPath {
            path: parts.join("/"),
            raw: None,
        })
    }
}

/// Destino de um symlink como texto + hex opcional.
#[cfg(unix)]
pub fn link_target(abs: &Path) -> Option<(String, Option<String>)> {
    use std::os::unix::ffi::OsStrExt;
    let target = fs::read_link(abs).ok()?;
    Some(text_and_raw(target.as_os_str().as_bytes()))
}

/// Valida um caminho vindo de um manifesto e o converte para relativo ao
/// projeto. Recusa absolutos, `..`, `.`, segmentos vazios e `.agenttrace`.
pub fn safe_entry_path(path: &str, raw: Option<&str>) -> Result<PathBuf> {
    let Some(raw) = raw else {
        return crate::restore::safe_relative(path);
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Some(bytes) = from_hex(raw) else {
            bail!("caminho inválido no snapshot: {path}");
        };
        let mut out = PathBuf::new();
        for seg in bytes.split(|b| *b == b'/') {
            if seg.is_empty()
                || seg.contains(&0)
                || seg == b"."
                || seg == b".."
                || seg == DIR_NAME.as_bytes()
            {
                bail!("caminho inseguro no snapshot: {path}");
            }
            out.push(std::ffi::OsStr::from_bytes(seg));
        }
        Ok(out)
    }
    #[cfg(not(unix))]
    {
        let _ = raw;
        bail!("o snapshot tem um nome de arquivo que não existe fora do Unix: {path}")
    }
}

/// Por que o snapshot foi tirado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    /// Início de um `run`: o estado antes da ação do agente.
    Run,
    /// `ianinja-agenttrace snapshot`.
    Manual,
    /// Tirado automaticamente antes de um restore, para que ele possa ser desfeito.
    PreRestore,
    /// Auto-save: tirado quando um agente de IA abriu no projeto.
    Auto,
}

impl SnapshotKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Manual => "manual",
            Self::PreRestore => "pre_restore",
            Self::Auto => "auto",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "run" => Self::Run,
            "manual" => Self::Manual,
            "pre_restore" => Self::PreRestore,
            "auto" => Self::Auto,
            other => bail!("tipo de snapshot desconhecido: {other}"),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotSummary {
    pub id: String,
    pub hash: String,
    pub files: usize,
    pub bytes: u64,
    /// Arquivos ou pastas que não puderam ser lidos ou excederam o limite.
    pub skipped: usize,
}

fn objects_dir(ws: &Workspace) -> PathBuf {
    ws.snapshots().join("objects")
}

fn manifests_dir(ws: &Workspace) -> PathBuf {
    ws.snapshots().join("manifests")
}

pub fn object_path(ws: &Workspace, hash: &str) -> PathBuf {
    objects_dir(ws).join(&hash[..2]).join(hash)
}

pub fn manifest_path(ws: &Workspace, hash: &str) -> PathBuf {
    manifests_dir(ws).join(format!("{hash}.json"))
}

/// Grava `bytes` em `path` só se ainda não existir, via arquivo temporário +
/// rename para nunca deixar um objeto pela metade.
fn write_once(path: &Path, bytes: &[u8]) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    let parent = path.parent().expect("caminho de objeto sempre tem pai");
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    fs::write(&tmp, bytes).with_context(|| format!("não foi possível gravar {}", tmp.display()))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// O que uma varredura da árvore encontrou (caminhos absolutos).
#[derive(Debug, Default)]
pub struct Scan {
    pub files: Vec<PathBuf>,
    /// Symlinks (só no Unix; no Windows ficam de fora como antes).
    pub symlinks: Vec<PathBuf>,
    /// Pastas sem nenhuma entrada.
    pub empty_dirs: Vec<PathBuf>,
    /// Pastas que não puderam ser listadas.
    pub unreadable_dirs: Vec<PathBuf>,
    /// Entradas que não deu nem para identificar (sem caminho confiável).
    pub unreadable: usize,
}

fn collect(dir: &Path, ignore: &HashSet<&str>, out: &mut Scan) {
    let Ok(entries) = fs::read_dir(dir) else {
        out.unreadable_dirs.push(dir.to_path_buf());
        return;
    };
    let mut any = false;
    for entry in entries {
        any = true;
        let Ok(entry) = entry else {
            out.unreadable += 1;
            continue;
        };
        if ignore.contains(entry.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            out.unreadable += 1;
            continue;
        };
        // Symlinks nunca são seguidos: evitam ciclos e saída da árvore.
        if ft.is_symlink() {
            if cfg!(unix) {
                out.symlinks.push(entry.path());
            }
        } else if ft.is_dir() {
            collect(&entry.path(), ignore, out);
        } else if ft.is_file() {
            out.files.push(entry.path());
        }
    }
    if !any {
        out.empty_dirs.push(dir.to_path_buf());
    }
}

/// Nomes ignorados em qualquer profundidade; `.agenttrace` sempre entra.
pub fn ignore_set(ignore: &[String]) -> HashSet<&str> {
    let mut set: HashSet<&str> = ignore.iter().map(String::as_str).collect();
    set.insert(DIR_NAME);
    set
}

/// Varre o projeto fora das pastas ignoradas, sem seguir symlinks. A raiz
/// nunca conta como pasta vazia.
pub fn scan(ws: &Workspace, ignore: &[String]) -> Scan {
    let ignore = ignore_set(ignore);
    let mut out = Scan::default();
    collect(&ws.project_root, &ignore, &mut out);
    out.empty_dirs.retain(|d| d != &ws.project_root);
    out
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Lê a árvore do projeto, grava os objetos e o manifesto. Não toca no banco.
/// O terceiro valor conta o que ficou de fora (pulados + ilegíveis).
pub fn capture(ws: &Workspace, ignore: &[String]) -> Result<(String, Manifest, usize)> {
    let found = scan(ws, ignore);
    let root = &ws.project_root;
    let mut unreadable = found.unreadable;
    let mut manifest = Manifest {
        version: MANIFEST_VERSION,
        ..Default::default()
    };

    for path in found.unreadable_dirs {
        match rel_path(root, &path) {
            Some(rel) => manifest.skipped.push(rel.entry()),
            None => unreadable += 1,
        }
    }
    for path in found.files {
        let Some(rel) = rel_path(root, &path) else {
            unreadable += 1;
            continue;
        };
        let too_big = fs::metadata(&path)
            .map(|m| m.len() > MAX_FILE_BYTES)
            .unwrap_or(true);
        let bytes = if too_big { None } else { fs::read(&path).ok() };
        let Some(bytes) = bytes else {
            manifest.skipped.push(rel.entry());
            continue;
        };
        let hash = hash_bytes(&bytes);
        write_once(&object_path(ws, &hash), &bytes)?;
        manifest.files.push(ManifestEntry {
            path: rel.path,
            raw: rel.raw,
            hash,
            size: bytes.len() as u64,
        });
    }
    for path in found.empty_dirs {
        match rel_path(root, &path) {
            Some(rel) => manifest.dirs.push(rel.entry()),
            None => unreadable += 1,
        }
    }
    #[cfg(unix)]
    for path in found.symlinks {
        match (rel_path(root, &path), link_target(&path)) {
            (Some(rel), Some((target, target_raw))) => manifest.symlinks.push(SymlinkEntry {
                path: rel.path,
                raw: rel.raw,
                target,
                target_raw,
            }),
            _ => unreadable += 1,
        }
    }
    let by_key = |p: &str, r: &Option<String>| path_key(p, r.as_deref());
    manifest
        .files
        .sort_by_cached_key(|e| by_key(&e.path, &e.raw));
    manifest
        .skipped
        .sort_by_cached_key(|e| by_key(&e.path, &e.raw));
    manifest
        .dirs
        .sort_by_cached_key(|e| by_key(&e.path, &e.raw));
    manifest
        .symlinks
        .sort_by_cached_key(|e| by_key(&e.path, &e.raw));

    let json = serde_json::to_vec(&manifest)?;
    let hash = hash_bytes(&json);
    write_once(&manifest_path(ws, &hash), &json)?;
    let skipped = unreadable + manifest.skipped.len();
    Ok((hash, manifest, skipped))
}

/// Captura um snapshot e o registra na tabela `snapshots`.
pub fn create(
    conn: &Connection,
    ws: &Workspace,
    session_id: &str,
    ignore: &[String],
    kind: SnapshotKind,
    label: Option<&str>,
    created_at: i64,
) -> Result<SnapshotSummary> {
    let (hash, manifest, skipped) = capture(ws, ignore)?;
    let id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO snapshots (id, session_id, hash, created_at, kind, label)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, session_id, hash, created_at, kind.as_str(), label],
    )
    .context("não foi possível registrar o snapshot")?;
    Ok(SnapshotSummary {
        id,
        hash,
        files: manifest.files.len(),
        bytes: manifest.files.iter().map(|f| f.size).sum(),
        skipped,
    })
}

pub fn load_manifest(ws: &Workspace, hash: &str) -> Result<Manifest> {
    let path = manifest_path(ws, hash);
    let raw =
        fs::read(&path).with_context(|| format!("manifesto não encontrado: {}", path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&raw)
        .with_context(|| format!("manifesto corrompido: {}", path.display()))?;
    if hash_bytes(&raw) != hash {
        bail!(
            "manifesto corrompido (hash não confere): {}",
            path.display()
        );
    }
    if manifest.version > MANIFEST_VERSION {
        bail!(
            "manifesto v{} é de uma versão mais nova do AgentTrace (esta lê até v{MANIFEST_VERSION}); atualize o ianinja-agenttrace",
            manifest.version
        );
    }
    Ok(manifest)
}

/// Lê um objeto e confere que o conteúdo ainda tem o hash esperado.
pub fn read_object(ws: &Workspace, hash: &str) -> Result<Vec<u8>> {
    if hash.len() < 2 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("hash de objeto inválido: {hash}");
    }
    let path = object_path(ws, hash);
    let bytes = fs::read(&path).with_context(|| format!("objeto ausente: {}", path.display()))?;
    if hash_bytes(&bytes) != hash {
        bail!("objeto corrompido (hash não confere): {}", path.display());
    }
    Ok(bytes)
}

/// Um snapshot registrado no banco.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotRecord {
    pub id: String,
    pub session_id: String,
    pub hash: String,
    pub created_at: i64,
    pub kind: SnapshotKind,
    pub label: Option<String>,
    /// Comando da sessão que tirou o snapshot.
    pub command: Option<String>,
}

impl SnapshotRecord {
    /// Descrição curta para listagens.
    pub fn describe(&self) -> String {
        if let Some(label) = &self.label {
            return label.clone();
        }
        match self.kind {
            SnapshotKind::Run => format!("antes de `{}`", self.command.as_deref().unwrap_or("?")),
            SnapshotKind::Manual => "snapshot manual".into(),
            SnapshotKind::PreRestore => "antes de um restore".into(),
            SnapshotKind::Auto => "auto-save".into(),
        }
    }
}

const RECORD_SQL: &str =
    "SELECT s.id, s.session_id, s.hash, s.created_at, s.kind, s.label, x.command
                            FROM snapshots s JOIN sessions x ON x.id = s.session_id";

fn record_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(SnapshotRecord, String)> {
    Ok((
        SnapshotRecord {
            id: r.get(0)?,
            session_id: r.get(1)?,
            hash: r.get(2)?,
            created_at: r.get(3)?,
            kind: SnapshotKind::Manual,
            label: r.get(5)?,
            command: r.get(6)?,
        },
        r.get(4)?,
    ))
}

fn query_records(
    conn: &Connection,
    sql_tail: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<SnapshotRecord>> {
    let mut stmt = conn.prepare(&format!("{RECORD_SQL} {sql_tail}"))?;
    let rows = stmt
        .query_map(params, record_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(mut rec, kind)| {
            rec.kind = SnapshotKind::parse(&kind)?;
            Ok(rec)
        })
        .collect()
}

/// Todos os snapshots, do mais recente para o mais antigo.
pub fn list(conn: &Connection) -> Result<Vec<SnapshotRecord>> {
    query_records(conn, "ORDER BY s.created_at DESC, s.rowid DESC", [])
}

/// Prefixo mínimo aceito para identificar um snapshot ou sessão.
pub const MIN_PREFIX: usize = 4;

/// Resolve o alvo de um restore.
///
/// - sem alvo: o snapshot de `run` ou de auto-save mais recente (o projeto
///   antes da última ação de agente);
/// - id (ou prefixo) de snapshot, hash de snapshot, ou id de sessão (usa o
///   primeiro snapshot daquela sessão).
pub fn resolve(conn: &Connection, target: Option<&str>) -> Result<SnapshotRecord> {
    let Some(target) = target.map(str::trim) else {
        return query_records(
            conn,
            "WHERE s.kind IN ('run', 'auto') ORDER BY s.created_at DESC, s.rowid DESC LIMIT 1",
            [],
        )?
        .pop()
        .context("nenhum snapshot de `run` ou auto-save encontrado; rode um agente com `ianinja-agenttrace run`, deixe `ianinja-agenttrace autosave` ligado ou informe o snapshot");
    };
    if target.len() < MIN_PREFIX {
        bail!("informe ao menos {MIN_PREFIX} caracteres do snapshot ({target:?} é curto demais)");
    }
    let pattern = format!("{}%", target.replace(['%', '_'], ""));
    let mut found = query_records(
        conn,
        "WHERE s.id LIKE ?1 OR s.hash LIKE ?1 ORDER BY s.created_at, s.rowid",
        [&pattern],
    )?;
    // Vários snapshots com o mesmo hash são o mesmo conteúdo: tanto faz qual.
    found.dedup_by(|a, b| a.hash == b.hash && a.hash.starts_with(target));
    if found.is_empty() {
        // Id de sessão: o primeiro snapshot dela é o estado antes do agente.
        found = query_records(
            conn,
            "WHERE s.session_id IN (SELECT id FROM sessions WHERE id LIKE ?1)
             ORDER BY s.created_at, s.rowid",
            [&pattern],
        )?;
        let sessions: HashSet<_> = found.iter().map(|r| r.session_id.clone()).collect();
        if sessions.len() > 1 {
            bail!(
                "{target:?} corresponde a {} sessões; use mais caracteres",
                sessions.len()
            );
        }
        found.truncate(1);
    }
    match found.len() {
        0 => bail!("nenhum snapshot ou sessão corresponde a {target:?}"),
        1 => Ok(found.pop().unwrap()),
        n => bail!("{target:?} corresponde a {n} snapshots; use mais caracteres"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace;

    fn project() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        let (ws, _) = workspace::init(dir.path()).unwrap();
        let p = &ws.project_root;
        fs::write(p.join("a.txt"), "alpha").unwrap();
        fs::create_dir_all(p.join("src/deep")).unwrap();
        fs::write(p.join("src/deep/b.rs"), "fn main() {}").unwrap();
        fs::write(p.join("src/dup.txt"), "alpha").unwrap();
        fs::create_dir_all(p.join("node_modules/pkg")).unwrap();
        fs::write(p.join("node_modules/pkg/index.js"), "ignored").unwrap();
        (dir, ws)
    }

    fn ignore() -> Vec<String> {
        vec!["node_modules".into()]
    }

    #[test]
    fn captures_tree_and_respects_ignore() {
        let (_d, ws) = project();
        let (hash, manifest, skipped) = capture(&ws, &ignore()).unwrap();
        let paths: Vec<_> = manifest.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a.txt", "src/deep/b.rs", "src/dup.txt"]);
        assert_eq!(skipped, 0);
        assert_eq!(load_manifest(&ws, &hash).unwrap(), manifest);
    }

    #[test]
    fn objects_hold_original_bytes_and_dedupe() {
        let (_d, ws) = project();
        let (_, manifest, _) = capture(&ws, &ignore()).unwrap();
        let a = &manifest.files[0];
        assert_eq!(fs::read(object_path(&ws, &a.hash)).unwrap(), b"alpha");
        // a.txt e src/dup.txt têm o mesmo conteúdo → mesmo objeto.
        assert_eq!(a.hash, manifest.files[2].hash);
        let objects = fs::read_dir(objects_dir(&ws))
            .unwrap()
            .flat_map(|d| fs::read_dir(d.unwrap().path()).unwrap())
            .count();
        assert_eq!(objects, 2);
    }

    #[test]
    fn hash_is_stable_and_tracks_changes() {
        let (_d, ws) = project();
        let (h1, _, _) = capture(&ws, &ignore()).unwrap();
        let (h2, _, _) = capture(&ws, &ignore()).unwrap();
        assert_eq!(h1, h2);

        fs::write(ws.project_root.join("a.txt"), "beta").unwrap();
        let (h3, _, _) = capture(&ws, &ignore()).unwrap();
        assert_ne!(h1, h3);
    }

    #[test]
    fn create_registers_row() {
        let (_d, ws) = project();
        let mut conn = crate::db::open(&ws.database()).unwrap();
        crate::db::migrate(&mut conn).unwrap();
        let sid = crate::session::create(&conn, "x", "x", 1).unwrap();

        let snap = create(&conn, &ws, &sid, &ignore(), SnapshotKind::Manual, None, 2).unwrap();
        assert_eq!(snap.files, 3);
        assert_eq!(snap.bytes, 5 + 12 + 5);
        let stored: String = conn
            .query_row(
                "SELECT hash FROM snapshots WHERE id = ?1",
                [&snap.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, snap.hash);
    }

    fn db_with_session(ws: &Workspace, command: &str) -> (Connection, String) {
        let mut conn = crate::db::open(&ws.database()).unwrap();
        crate::db::migrate(&mut conn).unwrap();
        let sid = crate::session::create(&conn, "x", command, 1).unwrap();
        (conn, sid)
    }

    #[test]
    fn list_and_resolve() {
        let (_d, ws) = project();
        let (conn, run_sid) = db_with_session(&ws, "claude");
        let run = create(&conn, &ws, &run_sid, &ignore(), SnapshotKind::Run, None, 10).unwrap();
        fs::write(ws.project_root.join("a.txt"), "mudou").unwrap();
        let manual_sid = crate::session::create(&conn, "x", "snapshot", 20).unwrap();
        let manual = create(
            &conn,
            &ws,
            &manual_sid,
            &ignore(),
            SnapshotKind::Manual,
            Some("marco"),
            20,
        )
        .unwrap();

        let all = list(&conn).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, manual.id, "mais recente primeiro");
        assert_eq!(all[0].describe(), "marco");
        assert_eq!(all[1].describe(), "antes de `claude`");

        // Sem alvo: o último snapshot de `run`, não o manual.
        assert_eq!(resolve(&conn, None).unwrap().id, run.id);
        // Prefixos de id, de hash e de sessão.
        assert_eq!(resolve(&conn, Some(&manual.id[..8])).unwrap().id, manual.id);
        assert_eq!(resolve(&conn, Some(&run.hash[..10])).unwrap().id, run.id);
        assert_eq!(resolve(&conn, Some(&run_sid)).unwrap().id, run.id);

        assert!(resolve(&conn, Some("abc")).is_err(), "prefixo curto demais");
        assert!(resolve(&conn, Some("zzzzzzzz")).is_err());
    }

    #[test]
    fn resolve_without_run_snapshot_fails() {
        let (_d, ws) = project();
        let (conn, _) = db_with_session(&ws, "x");
        let err = resolve(&conn, None).unwrap_err();
        assert!(err.to_string().contains("nenhum snapshot"));
    }

    #[test]
    fn read_object_detects_corruption() {
        let (_d, ws) = project();
        let (_, manifest, _) = capture(&ws, &ignore()).unwrap();
        let hash = &manifest.files[0].hash;
        assert_eq!(read_object(&ws, hash).unwrap(), b"alpha");

        fs::write(object_path(&ws, hash), "adulterado").unwrap();
        assert!(read_object(&ws, hash).is_err());
        assert!(read_object(&ws, "../../etc").is_err());
    }
}
