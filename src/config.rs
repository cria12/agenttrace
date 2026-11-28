//! Configuração do projeto, persistida em `.agenttrace/config.json`.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Versão atual do formato do `config.json`.
pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// Versão do formato deste arquivo.
    pub version: u32,
    /// Nome do projeto (por padrão, o nome da pasta raiz).
    pub project_name: String,
    /// Momento da criação, em ms desde a época Unix.
    pub created_at: i64,
    /// Caminho do banco, relativo a `.agenttrace/`.
    pub database: String,
    /// Pasta de snapshots, relativa a `.agenttrace/`.
    pub snapshots_dir: String,
    /// Pasta de eventos brutos, relativa a `.agenttrace/`.
    pub events_dir: String,
    /// Padrões que o watcher deve ignorar (além do `.gitignore`).
    pub ignore: Vec<String>,
    /// Auto-save: snapshot automático quando um agente de IA abre no projeto.
    /// Ausente em configs antigas, que recebem o padrão.
    #[serde(default)]
    pub autosave: AutosaveConfig,
}

/// Agentes reconhecidos pelo auto-save quando o `config.json` não diz outros.
pub const DEFAULT_AGENTS: &[&str] = &[
    "claude",
    "codex",
    "aider",
    "gemini",
    "cursor-agent",
    "opencode",
    "goose",
    "copilot",
    "amp",
    "qwen",
    "crush",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutosaveConfig {
    /// Nomes de executável que contam como agente de IA (sem `.exe`).
    pub agents: Vec<String>,
    /// Intervalo entre as varreduras de processos, em ms.
    pub interval_ms: u64,
}

impl Default for AutosaveConfig {
    fn default() -> Self {
        Self {
            agents: DEFAULT_AGENTS.iter().map(|s| s.to_string()).collect(),
            interval_ms: 2_000,
        }
    }
}

impl Config {
    pub fn new(project_name: impl Into<String>, created_at: i64) -> Self {
        Self {
            version: CONFIG_VERSION,
            project_name: project_name.into(),
            created_at,
            database: "database.sqlite".into(),
            snapshots_dir: "snapshots".into(),
            events_dir: "events".into(),
            ignore: [
                ".agenttrace",
                ".git",
                "node_modules",
                "target",
                ".venv",
                "dist",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            autosave: AutosaveConfig::default(),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("não foi possível ler {}", path.display()))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("config.json inválido em {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut json = serde_json::to_string_pretty(self)?;
        json.push('\n');
        fs::write(path, json).with_context(|| format!("não foi possível gravar {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_save_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let cfg = Config::new("demo", 123);
        cfg.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), cfg);
    }

    #[test]
    fn old_config_without_autosave_gets_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut value = serde_json::to_value(Config::new("demo", 1)).unwrap();
        value.as_object_mut().unwrap().remove("autosave");
        fs::write(&path, value.to_string()).unwrap();
        assert_eq!(
            Config::load(&path).unwrap().autosave,
            AutosaveConfig::default()
        );

        fs::write(
            &path,
            value
                .to_string()
                .replace('}', r#","autosave":{"agents":["meu-agente"]}}"#),
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.autosave.agents, ["meu-agente"]);
        assert_eq!(cfg.autosave.interval_ms, 2_000);
    }

    #[test]
    fn load_rejects_invalid_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, "{ not json").unwrap();
        let err = Config::load(&path).unwrap_err();
        assert!(format!("{err:#}").contains("config.json inválido"));
    }
}
