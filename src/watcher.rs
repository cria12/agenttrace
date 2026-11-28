//! Observação do sistema de arquivos durante uma sessão.
//!
//! O watcher acompanha a árvore do projeto (via `notify`) e transforma os
//! eventos crus do sistema operacional em três mudanças de alto nível:
//! [`ChangeKind::Created`], [`ChangeKind::Modified`] e [`ChangeKind::Deleted`].
//!
//! A classificação compara o estado atual do disco com o último estado
//! conhecido de cada arquivo (tamanho + hash BLAKE3), semeado pelo manifesto
//! do snapshot inicial. Isso deixa o resultado independente das diferenças
//! entre inotify, FSEvents e ReadDirectoryChangesW, elimina eventos
//! repetidos (salvar sem alterar o conteúdo não gera `Modified`) e trata
//! renomeações como `Deleted` + `Created`.
//!
//! Pastas ignoradas (`.git`, `.agenttrace`, `node_modules`, `target` e o que
//! estiver em `config.ignore`) nem chegam a ser observadas: cada diretório é
//! registrado individualmente, então `node_modules` com 100 mil pastas não
//! consome watches do kernel.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use tokio::sync::mpsc;

use crate::now_ms;
use crate::session::kind;
use crate::snapshot::{MAX_FILE_BYTES, Manifest};

/// Pastas que nunca são observadas, independentemente da configuração.
pub const ALWAYS_IGNORED: [&str; 4] = [".git", ".agenttrace", "node_modules", "target"];

/// Janela de silêncio usada para agrupar rajadas de eventos do mesmo arquivo
/// (ex.: create + write + close de um único `echo x > f`).
const DEBOUNCE: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Created,
    Modified,
    Deleted,
}

impl ChangeKind {
    /// Tipo de evento gravado na tabela `events`.
    pub fn event_kind(self) -> &'static str {
        match self {
            Self::Created => kind::FILE_CREATED,
            Self::Modified => kind::FILE_MODIFIED,
            Self::Deleted => kind::FILE_DELETED,
        }
    }
}

/// Uma mudança observada em um arquivo do projeto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub kind: ChangeKind,
    /// Caminho relativo à raiz do projeto, com `/` como separador.
    pub path: String,
    /// Tamanho atual; `None` quando o arquivo não existe mais.
    pub size: Option<u64>,
    /// BLAKE3 do conteúdo atual; `None` para arquivos apagados, maiores que
    /// [`MAX_FILE_BYTES`] ou que sumiram antes de serem lidos.
    pub hash: Option<String>,
    /// Hash anterior conhecido (para `Modified` e `Deleted`).
    pub previous_hash: Option<String>,
    /// Momento em que a mudança foi observada (ms desde a época Unix).
    pub timestamp: i64,
}

impl FileChange {
    pub fn payload(&self) -> serde_json::Value {
        serde_json::json!({
            "size": self.size,
            "hash": self.hash,
            "previous_hash": self.previous_hash,
        })
    }
}

/// Filtro de caminhos ignorados: um caminho é ignorado se qualquer um de seus
/// componentes (relativos à raiz) estiver na lista.
#[derive(Debug, Clone)]
pub struct IgnoreSet(HashSet<String>);

impl IgnoreSet {
    pub fn new(extra: &[String]) -> Self {
        let mut set: HashSet<String> = ALWAYS_IGNORED.iter().map(|s| s.to_string()).collect();
        set.extend(extra.iter().cloned());
        Self(set)
    }

    pub fn is_ignored(&self, relative: &Path) -> bool {
        relative.components().any(|c| match c {
            Component::Normal(name) => self.0.contains(name.to_string_lossy().as_ref()),
            _ => false,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Known {
    size: u64,
    hash: Option<String>,
}

/// Estado conhecido + regras de classificação. Separado do `notify` para ser
/// testável de forma determinística.
struct Tracker {
    root: PathBuf,
    ignore: IgnoreSet,
    known: BTreeMap<String, Known>,
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn hash_file(path: &Path) -> io::Result<(u64, Option<String>)> {
    let meta = fs::metadata(path)?;
    if meta.len() > MAX_FILE_BYTES {
        return Ok((meta.len(), None));
    }
    let mut hasher = blake3::Hasher::new();
    let size = io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    Ok((size, Some(hasher.finalize().to_hex().to_string())))
}

impl Tracker {
    fn new(root: PathBuf, ignore: IgnoreSet, initial: Option<&Manifest>) -> Self {
        let mut known = BTreeMap::new();
        if let Some(m) = initial {
            for f in &m.files {
                let k = Known {
                    size: f.size,
                    hash: Some(f.hash.clone()),
                };
                known.insert(f.path.clone(), k);
            }
            // Arquivos que ficaram fora do snapshot (grandes ou ilegíveis)
            // também já existiam: não são "criados" na primeira mudança.
            for s in &m.skipped {
                if let Ok(meta) = fs::metadata(root.join(&s.path))
                    && meta.is_file()
                {
                    let k = Known {
                        size: meta.len(),
                        hash: None,
                    };
                    known.insert(s.path.clone(), k);
                }
            }
        }
        Self {
            root,
            ignore,
            known,
        }
    }

    /// Reavalia `path` e devolve as mudanças que ele representa. `created`
    /// indica que o sistema operacional reportou uma criação: se o arquivo já
    /// sumiu, registramos o arquivo efêmero como criado e apagado.
    /// Diretórios novos encontrados são devolvidos em `new_dirs`.
    fn process(
        &mut self,
        path: &Path,
        created: bool,
        new_dirs: &mut Vec<PathBuf>,
    ) -> Vec<FileChange> {
        let Some(rel) = relative(&self.root, path) else {
            return Vec::new();
        };
        if self.ignore.is_ignored(Path::new(&rel)) {
            return Vec::new();
        }
        let mut out = Vec::new();
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => {
                // Pasta criada ou movida para dentro do projeto: o SO não
                // reporta os arquivos que já vieram dentro dela.
                self.scan_dir(path, new_dirs, &mut out);
            }
            Ok(meta) if meta.is_file() => self.update_file(path, rel, &mut out),
            Ok(_) => {} // symlinks e arquivos especiais ficam de fora, como no snapshot
            Err(_) => {
                if self.known.contains_key(&rel) {
                    self.delete(rel, &mut out);
                } else if self.has_children(&rel) {
                    // Pasta apagada ou movida para fora.
                    let prefix = format!("{rel}/");
                    let children: Vec<String> = self
                        .known
                        .range(prefix.clone()..)
                        .take_while(|(k, _)| k.starts_with(&prefix))
                        .map(|(k, _)| k.clone())
                        .collect();
                    for child in children {
                        self.delete(child, &mut out);
                    }
                } else if created {
                    out.push(self.change(ChangeKind::Created, rel.clone(), None, None, None));
                    out.push(self.change(ChangeKind::Deleted, rel, None, None, None));
                }
            }
        }
        out
    }

    fn has_children(&self, rel: &str) -> bool {
        let prefix = format!("{rel}/");
        self.known
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with(&prefix))
    }

    fn scan_dir(&mut self, dir: &Path, new_dirs: &mut Vec<PathBuf>, out: &mut Vec<FileChange>) {
        new_dirs.push(dir.to_path_buf());
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let Some(rel) = relative(&self.root, &path) else {
                continue;
            };
            if self.ignore.is_ignored(Path::new(&rel)) {
                continue;
            }
            match entry.file_type() {
                Ok(ft) if ft.is_dir() => self.scan_dir(&path, new_dirs, out),
                Ok(ft) if ft.is_file() => self.update_file(&path, rel, out),
                _ => {}
            }
        }
    }

    fn update_file(&mut self, path: &Path, rel: String, out: &mut Vec<FileChange>) {
        let Ok((size, hash)) = hash_file(path) else {
            // Sumiu entre o stat e a leitura: o evento de remoção vai chegar.
            return;
        };
        let current = Known { size, hash };
        match self.known.get(&rel) {
            Some(prev) if *prev == current => {}
            Some(prev) => {
                let previous = prev.hash.clone();
                out.push(self.change(
                    ChangeKind::Modified,
                    rel.clone(),
                    Some(size),
                    current.hash.clone(),
                    previous,
                ));
                self.known.insert(rel, current);
            }
            None => {
                out.push(self.change(
                    ChangeKind::Created,
                    rel.clone(),
                    Some(size),
                    current.hash.clone(),
                    None,
                ));
                self.known.insert(rel, current);
            }
        }
    }

    fn delete(&mut self, rel: String, out: &mut Vec<FileChange>) {
        let prev = self.known.remove(&rel).and_then(|k| k.hash);
        out.push(self.change(ChangeKind::Deleted, rel, None, None, prev));
    }

    fn change(
        &self,
        kind: ChangeKind,
        path: String,
        size: Option<u64>,
        hash: Option<String>,
        previous_hash: Option<String>,
    ) -> FileChange {
        FileChange {
            kind,
            path,
            size,
            hash,
            previous_hash,
            timestamp: now_ms(),
        }
    }
}

/// Lista a raiz e todas as subpastas não ignoradas.
fn watchable_dirs(root: &Path, ignore: &IgnoreSet) -> Vec<PathBuf> {
    let mut out = vec![root.to_path_buf()];
    let mut i = 0;
    while i < out.len() {
        if let Ok(entries) = fs::read_dir(&out[i]) {
            for entry in entries.flatten() {
                let path = entry.path();
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                let ignored = path
                    .strip_prefix(root)
                    .map(|rel| ignore.is_ignored(rel))
                    .unwrap_or(true);
                if is_dir && !ignored {
                    out.push(path);
                }
            }
        }
        i += 1;
    }
    out
}

type Raw = (PathBuf, bool);
type Shared = Arc<Mutex<Option<RecommendedWatcher>>>;

/// Observador ativo. Mudanças chegam pelo receptor devolvido em [`start`];
/// o canal fecha depois de [`Watcher::stop`].
///
/// [`start`]: Watcher::start
pub struct Watcher {
    inner: Shared,
    worker: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Começa a observar `root`. `initial` é o manifesto do snapshot tirado
    /// logo antes, usado como estado conhecido de cada arquivo.
    pub fn start(
        root: &Path,
        extra_ignore: &[String],
        initial: Option<&Manifest>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<FileChange>)> {
        let root = root
            .canonicalize()
            .with_context(|| format!("caminho inválido: {}", root.display()))?;
        let ignore = IgnoreSet::new(extra_ignore);
        let tracker = Tracker::new(root.clone(), ignore.clone(), initial);

        let (raw_tx, raw_rx) = std_mpsc::channel::<Raw>();
        let handler = move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            let created = match ev.kind {
                EventKind::Create(_) => true,
                EventKind::Modify(_) | EventKind::Remove(_) | EventKind::Any => false,
                EventKind::Access(notify::event::AccessKind::Close(
                    notify::event::AccessMode::Write,
                )) => false,
                _ => return, // leituras e outros acessos não alteram nada
            };
            for path in ev.paths {
                let _ = raw_tx.send((path, created));
            }
        };
        let mut watcher =
            notify::recommended_watcher(handler).context("não foi possível iniciar o watcher")?;
        for dir in watchable_dirs(&root, &ignore) {
            watcher
                .watch(&dir, RecursiveMode::NonRecursive)
                .with_context(|| format!("não foi possível observar {}", dir.display()))?;
        }
        let inner: Shared = Arc::new(Mutex::new(Some(watcher)));

        let (tx, rx) = mpsc::unbounded_channel();
        let shared = Arc::clone(&inner);
        let worker = std::thread::Builder::new()
            .name("agenttrace-watcher".into())
            .spawn(move || worker_loop(tracker, raw_rx, tx, shared))
            .context("não foi possível criar a thread do watcher")?;

        Ok((
            Self {
                inner,
                worker: Some(worker),
            },
            rx,
        ))
    }

    /// Para de observar e espera o processamento dos eventos pendentes.
    /// Depois disso o receptor esvazia e fecha.
    pub fn stop(mut self) {
        self.shutdown();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    fn shutdown(&self) {
        // Derrubar o watcher do notify fecha o canal cru e encerra a thread.
        if let Ok(mut guard) = self.inner.lock() {
            guard.take();
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(
    mut tracker: Tracker,
    raw_rx: std_mpsc::Receiver<Raw>,
    tx: mpsc::UnboundedSender<FileChange>,
    watcher: Shared,
) {
    // Bloqueia até o primeiro evento; depois junta tudo que chegar dentro da
    // janela de debounce, mantendo a ordem da primeira ocorrência.
    while let Ok(first) = raw_rx.recv() {
        let mut batch: Vec<Raw> = vec![first];
        while let Ok(next) = raw_rx.recv_timeout(DEBOUNCE) {
            match batch.iter_mut().find(|(p, _)| *p == next.0) {
                Some(entry) => entry.1 |= next.1,
                None => batch.push(next),
            }
        }
        let mut new_dirs = Vec::new();
        for (path, created) in batch {
            for change in tracker.process(&path, created, &mut new_dirs) {
                if tx.send(change).is_err() {
                    return;
                }
            }
        }
        if !new_dirs.is_empty()
            && let Ok(mut guard) = watcher.lock()
            && let Some(w) = guard.as_mut()
        {
            for dir in new_dirs {
                let _ = w.watch(&dir, RecursiveMode::NonRecursive);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::ManifestEntry;

    fn tracker(dir: &Path, initial: Option<&Manifest>) -> Tracker {
        Tracker::new(
            dir.canonicalize().unwrap(),
            IgnoreSet::new(&["dist".into()]),
            initial,
        )
    }

    fn kinds(changes: &[FileChange]) -> Vec<(ChangeKind, &str)> {
        changes.iter().map(|c| (c.kind, c.path.as_str())).collect()
    }

    #[test]
    fn ignore_set_matches_any_component() {
        let set = IgnoreSet::new(&["dist".into()]);
        for p in [
            ".git/HEAD",
            ".agenttrace/database.sqlite",
            "node_modules/x/index.js",
            "target/debug/app",
            "web/node_modules/a.js",
            "dist/bundle.js",
        ] {
            assert!(set.is_ignored(Path::new(p)), "{p} deveria ser ignorado");
        }
        for p in ["src/main.rs", "targets.txt", "my.git/x", "README.md"] {
            assert!(
                !set.is_ignored(Path::new(p)),
                "{p} não deveria ser ignorado"
            );
        }
    }

    #[test]
    fn classifies_create_modify_delete_by_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = tracker(dir.path(), None);
        let f = t.root.join("a.txt");
        let mut nd = Vec::new();

        fs::write(&f, "um").unwrap();
        let c = t.process(&f, true, &mut nd);
        assert_eq!(kinds(&c), [(ChangeKind::Created, "a.txt")]);
        assert_eq!(c[0].size, Some(2));
        assert_eq!(
            c[0].hash.as_deref(),
            Some(blake3::hash(b"um").to_hex().as_str())
        );

        // Mesmo conteúdo: nenhum evento duplicado.
        assert!(t.process(&f, false, &mut nd).is_empty());

        fs::write(&f, "dois").unwrap();
        let c = t.process(&f, false, &mut nd);
        assert_eq!(kinds(&c), [(ChangeKind::Modified, "a.txt")]);
        assert_eq!(c[0].size, Some(4));
        assert_eq!(
            c[0].previous_hash.as_deref(),
            Some(blake3::hash(b"um").to_hex().as_str())
        );

        fs::remove_file(&f).unwrap();
        let c = t.process(&f, false, &mut nd);
        assert_eq!(kinds(&c), [(ChangeKind::Deleted, "a.txt")]);
        assert_eq!(c[0].size, None);
        assert_eq!(c[0].hash, None);
        assert!(c[0].previous_hash.is_some());

        // Remoção repetida não gera outro evento.
        assert!(t.process(&f, false, &mut nd).is_empty());
    }

    #[test]
    fn initial_manifest_seeds_known_state() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("old.txt"), "v1").unwrap();
        let manifest = Manifest {
            version: 1,
            files: vec![ManifestEntry {
                path: "old.txt".into(),
                hash: blake3::hash(b"v1").to_hex().to_string(),
                size: 2,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut t = tracker(dir.path(), Some(&manifest));
        let f = t.root.join("old.txt");
        let mut nd = Vec::new();

        assert!(t.process(&f, false, &mut nd).is_empty());
        fs::write(&f, "v2").unwrap();
        assert_eq!(
            kinds(&t.process(&f, false, &mut nd)),
            [(ChangeKind::Modified, "old.txt")]
        );
    }

    #[test]
    fn ephemeral_file_is_created_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = tracker(dir.path(), None);
        let f = t.root.join("tmp.lock");
        let c = t.process(&f, true, &mut Vec::new());
        assert_eq!(
            kinds(&c),
            [
                (ChangeKind::Created, "tmp.lock"),
                (ChangeKind::Deleted, "tmp.lock")
            ]
        );
        // Sem notificação de criação, um caminho desconhecido é só ruído.
        assert!(t.process(&f, false, &mut Vec::new()).is_empty());
    }

    #[test]
    fn new_directory_is_scanned_and_removed_directory_deletes_children() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = tracker(dir.path(), None);
        let sub = t.root.join("pkg");
        fs::create_dir_all(sub.join("inner")).unwrap();
        fs::write(sub.join("a.rs"), "a").unwrap();
        fs::write(sub.join("inner/b.rs"), "b").unwrap();
        fs::create_dir_all(sub.join("node_modules")).unwrap();
        fs::write(sub.join("node_modules/x.js"), "x").unwrap();

        let mut nd = Vec::new();
        let c = t.process(&sub, true, &mut nd);
        assert_eq!(
            kinds(&c),
            [
                (ChangeKind::Created, "pkg/a.rs"),
                (ChangeKind::Created, "pkg/inner/b.rs")
            ]
        );
        assert_eq!(nd, [sub.clone(), sub.join("inner")]);

        fs::remove_dir_all(&sub).unwrap();
        let c = t.process(&sub, false, &mut Vec::new());
        assert_eq!(
            kinds(&c),
            [
                (ChangeKind::Deleted, "pkg/a.rs"),
                (ChangeKind::Deleted, "pkg/inner/b.rs")
            ]
        );
    }

    #[test]
    fn ignored_and_outside_paths_produce_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = tracker(dir.path(), None);
        for name in [".git", ".agenttrace", "node_modules", "target", "dist"] {
            let d = t.root.join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("f"), "x").unwrap();
            assert!(t.process(&d.join("f"), true, &mut Vec::new()).is_empty());
            assert!(t.process(&d, true, &mut Vec::new()).is_empty());
        }
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("f"), "x").unwrap();
        assert!(
            t.process(&other.path().join("f"), true, &mut Vec::new())
                .is_empty()
        );
    }

    #[test]
    fn watchable_dirs_skip_ignored_trees() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for d in ["src/a", "node_modules/p/q", "target/debug", ".git/objects"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let mut dirs: Vec<_> = watchable_dirs(&root, &IgnoreSet::new(&[]))
            .into_iter()
            .map(|p| relative(&root, &p).unwrap_or_default())
            .collect();
        dirs.sort();
        assert_eq!(dirs, ["", "src", "src/a"]);
    }

    /// Recebe mudanças até ficar `quiet` sem novidades.
    async fn collect(rx: &mut mpsc::UnboundedReceiver<FileChange>) -> Vec<FileChange> {
        let mut out = Vec::new();
        while let Ok(Some(c)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            out.push(c);
        }
        out
    }

    #[tokio::test]
    async fn live_watcher_reports_real_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        let (w, mut rx) = Watcher::start(&root, &[], None).unwrap();

        fs::write(root.join("src/novo.rs"), "fn a() {}").unwrap();
        fs::write(root.join("node_modules/pkg/i.js"), "x").unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/out"), "x").unwrap();
        let c = collect(&mut rx).await;
        assert_eq!(kinds(&c), [(ChangeKind::Created, "src/novo.rs")]);

        fs::write(root.join("src/novo.rs"), "fn b() {}").unwrap();
        let c = collect(&mut rx).await;
        assert_eq!(kinds(&c), [(ChangeKind::Modified, "src/novo.rs")]);

        // Pasta criada depois do início também passa a ser observada.
        fs::create_dir_all(root.join("lib")).unwrap();
        let _ = collect(&mut rx).await;
        fs::write(root.join("lib/x.txt"), "1").unwrap();
        let c = collect(&mut rx).await;
        assert_eq!(kinds(&c), [(ChangeKind::Created, "lib/x.txt")]);

        fs::remove_file(root.join("src/novo.rs")).unwrap();
        let c = collect(&mut rx).await;
        assert_eq!(kinds(&c), [(ChangeKind::Deleted, "src/novo.rs")]);

        w.stop();
        assert!(rx.recv().await.is_none(), "canal deve fechar após stop");
    }
}
