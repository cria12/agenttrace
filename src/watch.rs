//! `ianinja-agenttrace watch`: acompanha os eventos do projeto no terminal,
//! como um `tail -f` da caixa-preta.
//!
//! Usa o mesmo mecanismo do stream SSE do servidor: consulta
//! `PRAGMA data_version` a cada [`live::POLL_INTERVAL`] e só lê eventos novos
//! quando outra conexão gravou no banco. Parado, custa praticamente zero.

use std::io::Write;
use std::time::Duration;

use anyhow::Context;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::live;
use crate::server::{EVENT_COLUMNS, EventDto, event_from_row};
use crate::session::kind;

/// Eventos lidos por consulta enquanto o watch alcança o fim do banco.
const BATCH: i64 = 500;
/// Tamanho máximo de uma linha de stdout/stderr exibida.
const MAX_TEXT: usize = 200;

#[derive(Debug, Clone, Default)]
pub struct WatchOptions {
    /// Só eventos de sessões cujo id começa com este prefixo.
    pub session: Option<String>,
    /// Inclui stdout/stderr dos agentes.
    pub all: bool,
    /// Uma linha JSON por evento (para `jq`, scripts, CI).
    pub json: bool,
    /// Quantos eventos anteriores mostrar antes de acompanhar.
    pub last: usize,
    /// Mostra o histórico e sai, sem acompanhar.
    pub no_follow: bool,
    /// Usa cores ANSI.
    pub color: bool,
}

impl WatchOptions {
    pub fn matches(&self, e: &EventDto) -> bool {
        if !self.all && (e.kind == kind::STDOUT || e.kind == kind::STDERR) {
            return false;
        }
        match &self.session {
            Some(prefix) => e.session_id.starts_with(prefix.as_str()),
            None => true,
        }
    }
}

/// Os `n` eventos mais recentes que passam no filtro, do mais antigo ao mais novo.
pub fn history(
    conn: &Connection,
    opts: &WatchOptions,
    n: usize,
) -> rusqlite::Result<Vec<EventDto>> {
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(n);
    let mut before = i64::MAX;
    let sql = format!("SELECT {EVENT_COLUMNS} FROM events WHERE id < ?1 ORDER BY id DESC LIMIT ?2");
    let mut stmt = conn.prepare_cached(&sql)?;
    'outer: loop {
        let rows: Vec<EventDto> = stmt
            .query_map(params![before, BATCH], event_from_row)?
            .collect::<Result<_, _>>()?;
        let full = rows.len() as i64 == BATCH;
        for e in rows {
            before = e.id;
            if opts.matches(&e) {
                out.push(e);
                if out.len() == n {
                    break 'outer;
                }
            }
        }
        if !full {
            break;
        }
    }
    out.reverse();
    Ok(out)
}

/// Acompanha o banco até `stop` resolver (Ctrl-C). Escreve em `out`.
pub async fn follow<W: Write>(
    conn: &Connection,
    opts: &WatchOptions,
    out: &mut W,
    stop: impl std::future::Future<Output = ()>,
) -> anyhow::Result<usize> {
    let mut printed = 0;
    for e in history(conn, opts, opts.last)? {
        write_event(out, &e, opts)?;
        printed += 1;
    }
    out.flush()?;
    if opts.no_follow {
        return Ok(printed);
    }

    let mut last = live::max_id(conn)?;
    let mut version = live::data_version(conn)?;
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = tokio::time::sleep(live::POLL_INTERVAL) => {}
        }
        let v = live::data_version(conn).context("falha ao ler o banco")?;
        if v == version {
            continue;
        }
        version = v;
        loop {
            let events = live::fetch_after(conn, last, None, BATCH)?;
            let full = events.len() as i64 == BATCH;
            for e in &events {
                last = e.id;
                if opts.matches(e) {
                    write_event(out, e, opts)?;
                    printed += 1;
                }
            }
            if !full {
                break;
            }
        }
        out.flush()?;
    }
    Ok(printed)
}

pub fn write_event<W: Write>(
    out: &mut W,
    e: &EventDto,
    opts: &WatchOptions,
) -> std::io::Result<()> {
    if opts.json {
        let line = serde_json::to_string(e).map_err(std::io::Error::other)?;
        return writeln!(out, "{line}");
    }
    writeln!(out, "{}", format_line(e, opts.color))
}

#[derive(Clone, Copy)]
enum Tone {
    Info,
    Ok,
    Warn,
    Bad,
    Accent,
    Dim,
}

impl Tone {
    fn code(self) -> &'static str {
        match self {
            Tone::Info => "36",   // ciano
            Tone::Ok => "32",     // verde
            Tone::Warn => "33",   // amarelo
            Tone::Bad => "31",    // vermelho
            Tone::Accent => "35", // magenta
            Tone::Dim => "2",
        }
    }
}

fn paint(s: &str, tone: Tone, color: bool) -> String {
    if color {
        format!("\x1b[{}m{s}\x1b[0m", tone.code())
    } else {
        s.to_string()
    }
}

/// Uma linha legível: `HH:MM:SS  sessão  ícone rótulo  detalhe`.
pub fn format_line(e: &EventDto, color: bool) -> String {
    let p = e.payload.as_ref();
    let num = |k: &str| p.and_then(|v| v.get(k)).and_then(Value::as_i64);
    let text = |k: &str| {
        p.and_then(|v| v.get(k))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let file = e.file_path.clone().unwrap_or_default();

    let (icon, label, tone, detail) = match e.kind.as_str() {
        kind::SESSION_STARTED => (
            "▶",
            "sessão iniciada",
            Tone::Info,
            e.command.clone().unwrap_or_default(),
        ),
        kind::SNAPSHOT_CREATED => (
            "◆",
            "snapshot",
            Tone::Dim,
            match num("files") {
                Some(n) => format!("{n} arquivos"),
                None => String::new(),
            },
        ),
        kind::PROCESS_SPAWNED => (
            "⚙",
            "processo",
            Tone::Dim,
            num("pid")
                .map(|pid| format!("pid {pid}"))
                .unwrap_or_default(),
        ),
        kind::FILE_CREATED => ("+", "criado", Tone::Ok, file),
        kind::FILE_MODIFIED => ("~", "modificado", Tone::Warn, file),
        kind::FILE_DELETED => ("-", "apagado", Tone::Bad, file),
        kind::PROCESS_EXITED => {
            let code = num("exit_code");
            let dur = num("duration_ms")
                .map(|d| format!(" · {}", human_ms(d)))
                .unwrap_or_default();
            let ok = code == Some(0);
            let what = match (code, num("signal")) {
                (Some(c), _) => format!("código {c}"),
                (None, Some(s)) => format!("sinal {s}"),
                _ => "sem código".into(),
            };
            (
                if ok { "■" } else { "✖" },
                "finalizado",
                if ok { Tone::Ok } else { Tone::Bad },
                format!("{what}{dur}"),
            )
        }
        kind::INTERRUPTED => ("⚠", "interrompido", Tone::Warn, String::new()),
        kind::ERROR => ("✖", "erro", Tone::Bad, text("message").unwrap_or_default()),
        kind::RESTORE_COMPLETED => (
            "↺",
            "restore concluído",
            Tone::Accent,
            match (num("created"), num("modified"), num("deleted")) {
                (Some(c), Some(m), Some(d)) => format!("+{c} ~{m} -{d}"),
                _ => String::new(),
            },
        ),
        kind::STDOUT | kind::STDERR => {
            let raw = match p {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => String::new(),
            };
            let is_err = e.kind == kind::STDERR;
            (
                "│",
                if is_err { "stderr" } else { "stdout" },
                if is_err { Tone::Bad } else { Tone::Dim },
                truncate(raw.trim_end_matches(['\n', '\r']), MAX_TEXT),
            )
        }
        other => ("·", other, Tone::Dim, file),
    };

    let time = e.timestamp_utc.get(11..19).unwrap_or(&e.timestamp_utc);
    let sid = &e.session_id[..8.min(e.session_id.len())];
    let head = format!("{icon} {label:<17}");
    let mut line = format!(
        "{}  {}  {}",
        paint(time, Tone::Dim, color),
        paint(sid, Tone::Dim, color),
        paint(&head, tone, color),
    );
    if !detail.is_empty() {
        line.push(' ');
        line.push_str(&detail);
    }
    line.trim_end().to_string()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max).collect();
    t.push('…');
    t
}

fn human_ms(ms: i64) -> String {
    let d = Duration::from_millis(ms.max(0) as u64);
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", d.as_secs_f64())
    } else {
        format!("{}m{:02}s", d.as_secs() / 60, d.as_secs() % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(kind: &str, file: Option<&str>, payload: Option<Value>) -> EventDto {
        EventDto {
            id: 1,
            session_id: "abcdef1234567890".into(),
            kind: kind.into(),
            file_path: file.map(Into::into),
            command: Some("claude -p 'oi'".into()),
            payload,
            timestamp: 0,
            timestamp_utc: "2026-01-02 03:04:05".into(),
        }
    }

    #[test]
    fn formats_file_events_without_color() {
        let l = format_line(&ev(kind::FILE_MODIFIED, Some("src/a.rs"), None), false);
        assert!(l.starts_with("03:04:05  abcdef12  ~ modificado"), "{l}");
        assert!(l.ends_with("src/a.rs"), "{l}");
    }

    #[test]
    fn formats_exit_and_session() {
        let l = format_line(
            &ev(
                kind::PROCESS_EXITED,
                None,
                Some(json!({"exit_code": 2, "duration_ms": 1500})),
            ),
            false,
        );
        assert!(
            l.contains("✖ finalizado") && l.contains("código 2 · 1.5 s"),
            "{l}"
        );
        let l = format_line(&ev(kind::SESSION_STARTED, None, None), false);
        assert!(
            l.contains("sessão iniciada") && l.ends_with("claude -p 'oi'"),
            "{l}"
        );
    }

    #[test]
    fn color_only_when_asked() {
        let e = ev(kind::FILE_CREATED, Some("x"), None);
        assert!(!format_line(&e, false).contains('\x1b'));
        assert!(format_line(&e, true).contains("\x1b[32m"));
    }

    #[test]
    fn filters_output_and_session() {
        let mut o = WatchOptions::default();
        let out = ev(kind::STDOUT, None, Some(json!("oi\n")));
        assert!(!o.matches(&out));
        o.all = true;
        assert!(o.matches(&out));
        o.session = Some("abc".into());
        assert!(o.matches(&out));
        o.session = Some("zzz".into());
        assert!(!o.matches(&out));
    }

    #[test]
    fn stdout_is_trimmed_and_truncated() {
        let long = "x".repeat(500);
        let l = format_line(
            &ev(kind::STDOUT, None, Some(json!(format!("{long}\n")))),
            false,
        );
        assert!(l.ends_with('…') && !l.contains('\n'), "{l}");
    }

    #[test]
    fn human_durations() {
        assert_eq!(human_ms(42), "42 ms");
        assert_eq!(human_ms(2500), "2.5 s");
        assert_eq!(human_ms(125_000), "2m05s");
    }
}
