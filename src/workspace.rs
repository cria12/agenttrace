//! Criação da pasta `.agenttrace/` de um projeto.
//!
//! ```text
//! .agenttrace/
//! ├── database.sqlite
//! ├── snapshots/
//! ├── events/
//! └── config.json
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::{db, now_ms};

pub const DIR_NAME: &str = ".agenttrace";
pub const DATABASE_FILE: &str = "database.sqlite";
pub const SNAPSHOTS_DIR: &str = "snapshots";
pub const EVENTS_DIR: &str = "events";
pub const CONFIG_FILE: &str = "config.json";

/// Caminhos da pasta `.agenttrace/` de um projeto.
#[derive(Debug, Clone)]
pub struct Workspace {
    /// Raiz do projeto monitorado.
    pub project_root: PathBuf,
    /// A pasta `.agenttrace/` dentro dele.
    pub root: PathBuf,
}

impl Workspace {
    pub fn for_project(project_root: &Path) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            root: project_root.join(DIR_NAME),
        }
    }

    /// Procura um projeto inicializado a partir de `start`, subindo até a raiz
    /// do sistema de arquivos (como o git faz com `.git`).
    pub fn discover(start: &Path) -> Result<Self> {
        let start = start
            .canonicalize()
            .with_context(|| format!("caminho inválido: {}", start.display()))?;
        for dir in start.ancestors() {
            let ws = Self::for_project(dir);
            if ws.root.is_dir() && ws.database().is_file() {
                return Ok(ws);
            }
        }
        bail!(
            "nenhum {DIR_NAME}/ encontrado em {} ou acima; rode `ianinja-agenttrace init` primeiro",
            start.display()
        )
    }

    pub fn database(&self) -> PathBuf {
        self.root.join(DATABASE_FILE)
    }
    pub fn snapshots(&self) -> PathBuf {
        self.root.join(SNAPSHOTS_DIR)
    }
    pub fn events(&self) -> PathBuf {
        self.root.join(EVENTS_DIR)
    }
    pub fn config(&self) -> PathBuf {
        self.root.join(CONFIG_FILE)
    }
}

/// O que o `init` fez, para a CLI relatar.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct InitReport {
    /// `false` quando o projeto já estava inicializado.
    pub created_workspace: bool,
    pub created_config: bool,
    pub created_database: bool,
    pub migrations_applied: usize,
    pub schema_version: i64,
}

impl InitReport {
    pub fn already_initialized(&self) -> bool {
        !self.created_workspace
            && !self.created_config
            && !self.created_database
            && self.migrations_applied == 0
    }
}

/// Inicializa (ou completa) `.agenttrace/` em `project_root`.
///
/// É idempotente: nunca sobrescreve um `config.json` existente nem apaga dados;
/// apenas cria o que falta e aplica migrações pendentes.
pub fn init(project_root: &Path) -> Result<(Workspace, InitReport)> {
    if !project_root.is_dir() {
        bail!("{} não é um diretório", project_root.display());
    }
    let project_root = project_root
        .canonicalize()
        .with_context(|| format!("caminho inválido: {}", project_root.display()))?;
    let ws = Workspace::for_project(&project_root);
    let mut report = InitReport::default();

    if ws.root.exists() && !ws.root.is_dir() {
        bail!("{} existe mas não é um diretório", ws.root.display());
    }
    report.created_workspace = !ws.root.exists();

    for dir in [ws.root.clone(), ws.snapshots(), ws.events()] {
        fs::create_dir_all(&dir)
            .with_context(|| format!("não foi possível criar {}", dir.display()))?;
    }

    let config_path = ws.config();
    if config_path.exists() {
        // Valida o arquivo existente em vez de sobrescrevê-lo.
        Config::load(&config_path)?;
    } else {
        let name = project_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "projeto".into());
        Config::new(name, now_ms()).save(&config_path)?;
        report.created_config = true;
    }

    report.created_database = !ws.database().exists();
    let mut conn = db::open(&ws.database())?;
    report.migrations_applied = db::migrate(&mut conn)?;
    report.schema_version = db::schema_version(&conn)?;

    Ok((ws, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_full_layout() {
        let dir = tempfile::tempdir().unwrap();
        let (ws, report) = init(dir.path()).unwrap();

        assert!(ws.root.is_dir());
        assert!(ws.snapshots().is_dir());
        assert!(ws.events().is_dir());
        assert!(ws.database().is_file());
        assert!(ws.config().is_file());
        assert!(report.created_workspace && report.created_config && report.created_database);
        assert_eq!(report.migrations_applied as i64, db::latest_version());
        assert!(!report.already_initialized());

        let cfg = Config::load(&ws.config()).unwrap();
        let expected_name = dir.path().canonicalize().unwrap();
        assert_eq!(
            cfg.project_name,
            expected_name.file_name().unwrap().to_string_lossy()
        );
    }

    #[test]
    fn second_init_is_noop_and_preserves_config() {
        let dir = tempfile::tempdir().unwrap();
        let (ws, _) = init(dir.path()).unwrap();

        let mut cfg = Config::load(&ws.config()).unwrap();
        cfg.project_name = "renomeado".into();
        cfg.save(&ws.config()).unwrap();

        let (_, report) = init(dir.path()).unwrap();
        assert!(report.already_initialized());
        assert_eq!(
            Config::load(&ws.config()).unwrap().project_name,
            "renomeado"
        );
    }

    #[test]
    fn repairs_missing_subdirectories() {
        let dir = tempfile::tempdir().unwrap();
        let (ws, _) = init(dir.path()).unwrap();
        fs::remove_dir(ws.events()).unwrap();

        let (_, report) = init(dir.path()).unwrap();
        assert!(ws.events().is_dir());
        assert!(!report.created_workspace);
    }

    #[test]
    fn fails_when_agenttrace_is_a_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(DIR_NAME), "x").unwrap();
        assert!(init(dir.path()).is_err());
    }

    #[test]
    fn fails_on_corrupt_config() {
        let dir = tempfile::tempdir().unwrap();
        let (ws, _) = init(dir.path()).unwrap();
        fs::write(ws.config(), "lixo").unwrap();
        assert!(init(dir.path()).is_err());
    }

    #[test]
    fn discover_walks_up_from_subdirectory() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        let nested = dir.path().join("a/b");
        fs::create_dir_all(&nested).unwrap();

        let ws = Workspace::discover(&nested).unwrap();
        assert_eq!(ws.project_root, dir.path().canonicalize().unwrap());
    }

    #[test]
    fn discover_fails_without_init() {
        let dir = tempfile::tempdir().unwrap();
        let err = Workspace::discover(dir.path()).unwrap_err();
        assert!(err.to_string().contains("init"));
    }

    #[test]
    fn fails_when_root_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(init(&dir.path().join("nao-existe")).is_err());
    }
}
