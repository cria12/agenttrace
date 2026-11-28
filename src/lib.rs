//! IA Ninja AgentTrace: núcleo local-first.
//!
//! Este crate expõe a lógica usada pela CLI `ianinja-agenttrace`:
//! - [`workspace`]: cria e valida a pasta `.agenttrace/` de um projeto;
//! - [`config`]: leitura e escrita do `config.json`;
//! - [`db`]: abertura do SQLite e migrações do esquema;
//! - [`session`]: sessões e eventos no banco;
//! - [`snapshot`]: snapshots do projeto endereçados por conteúdo;
//! - [`watcher`]: observação do sistema de arquivos durante a sessão;
//! - [`runner`]: executor que roda o agente e registra tudo;
//! - [`restore`]: memória temporal, volta o projeto a um snapshot.
//! - [`server`]: API HTTP local (Axum) em `127.0.0.1:4545`;
//! - [`watch`]: acompanha os eventos no terminal (`tail -f`);
//! - [`autosave`]: snapshot automático quando um agente de IA abre.

pub mod autosave;
pub mod config;
pub mod dashboard;
pub mod db;
pub mod live;
pub mod restore;
pub mod runner;
pub mod server;
pub mod session;
pub mod snapshot;
pub mod watch;
pub mod watcher;
pub mod workspace;

use std::time::{SystemTime, UNIX_EPOCH};

/// Formata um timestamp (ms) como `AAAA-MM-DD HH:MM:SS` em UTC.
pub fn format_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Algoritmo civil_from_days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Timestamp atual em milissegundos desde a época Unix.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn format_utc_known_dates() {
        assert_eq!(super::format_utc(0), "1970-01-01 00:00:00");
        assert_eq!(super::format_utc(951_782_400_000), "2000-02-29 00:00:00");
        assert_eq!(super::format_utc(1_798_761_599_999), "2026-12-31 23:59:59");
    }
}
