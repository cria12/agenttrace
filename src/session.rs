//! Persistência de sessões e eventos no SQLite.

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    Active,
    Completed,
    Failed,
    Aborted,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "active" => Self::Active,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "aborted" => Self::Aborted,
            other => bail!("status de sessão desconhecido: {other}"),
        })
    }
}

/// Tipos de evento gravados pelo executor.
pub mod kind {
    pub const SESSION_STARTED: &str = "session_started";
    pub const SNAPSHOT_CREATED: &str = "snapshot_created";
    pub const PROCESS_SPAWNED: &str = "process_spawned";
    pub const STDOUT: &str = "stdout";
    pub const STDERR: &str = "stderr";
    pub const INTERRUPTED: &str = "interrupted";
    pub const PROCESS_EXITED: &str = "process_exited";
    pub const ERROR: &str = "error";
    pub const FILE_CREATED: &str = "file_created";
    pub const FILE_MODIFIED: &str = "file_modified";
    pub const FILE_DELETED: &str = "file_deleted";
    pub const RESTORE_COMPLETED: &str = "restore_completed";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub agent_name: String,
    pub command: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub status: SessionStatus,
    pub pid: Option<i64>,
    pub exit_code: Option<i64>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Default, Clone)]
pub struct NewEvent<'a> {
    pub session_id: &'a str,
    pub kind: &'a str,
    pub file_path: Option<&'a str>,
    pub command: Option<&'a str>,
    pub payload: Option<&'a str>,
    pub timestamp: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRow {
    pub id: i64,
    pub kind: String,
    pub file_path: Option<String>,
    pub command: Option<String>,
    pub payload: Option<String>,
    pub timestamp: i64,
}

/// Cria uma sessão `active` e devolve seu id (UUID v4).
pub fn create(
    conn: &Connection,
    agent_name: &str,
    command: &str,
    started_at: i64,
) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO sessions (id, agent_name, command, started_at, status) VALUES (?1, ?2, ?3, ?4, 'active')",
        params![id, agent_name, command, started_at],
    )
    .context("não foi possível criar a sessão")?;
    Ok(id)
}

pub fn set_pid(conn: &Connection, session_id: &str, pid: u32) -> Result<()> {
    conn.execute(
        "UPDATE sessions SET pid = ?2 WHERE id = ?1",
        params![session_id, pid],
    )?;
    Ok(())
}

pub fn add_event(conn: &Connection, ev: &NewEvent<'_>) -> Result<i64> {
    conn.execute(
        "INSERT INTO events (session_id, type, file_path, command, payload, timestamp)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            ev.session_id,
            ev.kind,
            ev.file_path,
            ev.command,
            ev.payload,
            ev.timestamp
        ],
    )
    .with_context(|| format!("não foi possível gravar o evento {}", ev.kind))?;
    Ok(conn.last_insert_rowid())
}

/// Fecha a sessão. `ended_at` nunca fica antes de `started_at`, mesmo que o
/// relógio do sistema volte no tempo durante a execução.
pub fn finish(
    conn: &Connection,
    session_id: &str,
    ended_at: i64,
    status: SessionStatus,
    exit_code: Option<i32>,
    duration_ms: i64,
) -> Result<()> {
    let changed = conn.execute(
        "UPDATE sessions
            SET ended_at = MAX(?2, started_at), status = ?3, exit_code = ?4, duration_ms = ?5
          WHERE id = ?1",
        params![
            session_id,
            ended_at,
            status.as_str(),
            exit_code,
            duration_ms
        ],
    )?;
    if changed == 0 {
        bail!("sessão {session_id} não existe");
    }
    Ok(())
}

/// Fecha como abortadas as sessões "ativas" cujo processo já não existe: o
/// `run` morreu sem conseguir fechar a sessão (SIGKILL, queda de energia).
/// Devolve quantas foram fechadas. Sessões ainda sem pid (o `run` está no
/// snapshot) ficam como estão. No Windows não há como checar e nada muda.
pub fn reap_stale(conn: &Connection) -> Result<usize> {
    let mut stmt = conn.prepare(
        "SELECT id, pid, started_at FROM sessions WHERE status = 'active' AND pid IS NOT NULL",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let now = crate::now_ms();
    let mut reaped = 0;
    for (id, pid, started_at) in rows {
        if process_alive(pid) {
            continue;
        }
        // Só fecha se ainda estiver ativa: o `run` pode ter terminado agora.
        reaped += conn.execute(
            "UPDATE sessions
                SET ended_at = MAX(?2, started_at), status = 'aborted', duration_ms = ?3
              WHERE id = ?1 AND status = 'active'",
            params![id, now, (now - started_at).max(0)],
        )?;
    }
    Ok(reaped)
}

/// `true` se o processo existe (ou não dá para saber).
fn process_alive(pid: i64) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        if pid <= 0 {
            return false;
        }
        // SAFETY: sinal 0 só verifica se o processo existe; não toca memória.
        let rc = unsafe { libc::kill(pid, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

pub fn get(conn: &Connection, session_id: &str) -> Result<Option<SessionRow>> {
    let row = conn
        .query_row(
            "SELECT id, agent_name, command, started_at, ended_at, status, pid, exit_code, duration_ms
               FROM sessions WHERE id = ?1",
            [session_id],
            |r| {
                Ok((
                    SessionRow {
                        id: r.get(0)?,
                        agent_name: r.get(1)?,
                        command: r.get(2)?,
                        started_at: r.get(3)?,
                        ended_at: r.get(4)?,
                        status: SessionStatus::Active,
                        pid: r.get(6)?,
                        exit_code: r.get(7)?,
                        duration_ms: r.get(8)?,
                    },
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    row.map(|(mut s, status)| {
        s.status = SessionStatus::parse(&status)?;
        Ok(s)
    })
    .transpose()
}

/// Eventos da sessão em ordem de gravação.
pub fn events(conn: &Connection, session_id: &str) -> Result<Vec<EventRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, type, file_path, command, payload, timestamp
           FROM events WHERE session_id = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map([session_id], |r| {
            Ok(EventRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                file_path: r.get(2)?,
                command: r.get(3)?,
                payload: r.get(4)?,
                timestamp: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn conn() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let mut c = db::open(&dir.path().join("t.sqlite")).unwrap();
        db::migrate(&mut c).unwrap();
        (dir, c)
    }

    #[cfg(unix)]
    #[test]
    fn reap_stale_closes_sessions_whose_process_is_gone() {
        let (_d, c) = conn();
        // Um processo que já saiu (e foi colhido): o pid não existe mais.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        let orphan = create(&c, "x", "x", 100).unwrap();
        set_pid(&c, &orphan, dead).unwrap();
        // Este processo está vivo.
        let alive = create(&c, "y", "y", 100).unwrap();
        set_pid(&c, &alive, std::process::id()).unwrap();
        // Sem pid ainda (no meio do snapshot): não mexe.
        let starting = create(&c, "z", "z", 100).unwrap();

        assert_eq!(reap_stale(&c).unwrap(), 1);
        let s = get(&c, &orphan).unwrap().unwrap();
        assert_eq!(s.status, SessionStatus::Aborted);
        assert!(s.ended_at.is_some());
        assert_eq!(
            get(&c, &alive).unwrap().unwrap().status,
            SessionStatus::Active
        );
        assert_eq!(
            get(&c, &starting).unwrap().unwrap().status,
            SessionStatus::Active
        );
        assert_eq!(reap_stale(&c).unwrap(), 0);
    }

    #[test]
    fn lifecycle_roundtrip() {
        let (_d, c) = conn();
        let id = create(&c, "claude", "claude -p oi", 100).unwrap();
        set_pid(&c, &id, 4242).unwrap();

        let s = get(&c, &id).unwrap().unwrap();
        assert_eq!(s.status, SessionStatus::Active);
        assert_eq!(s.pid, Some(4242));
        assert_eq!(s.ended_at, None);

        finish(&c, &id, 250, SessionStatus::Completed, Some(0), 150).unwrap();
        let s = get(&c, &id).unwrap().unwrap();
        assert_eq!(s.status, SessionStatus::Completed);
        assert_eq!(s.ended_at, Some(250));
        assert_eq!(s.exit_code, Some(0));
        assert_eq!(s.duration_ms, Some(150));
    }

    #[test]
    fn finish_clamps_clock_going_backwards() {
        let (_d, c) = conn();
        let id = create(&c, "x", "x", 1_000).unwrap();
        finish(&c, &id, 900, SessionStatus::Failed, Some(1), 5).unwrap();
        assert_eq!(get(&c, &id).unwrap().unwrap().ended_at, Some(1_000));
    }

    #[test]
    fn finish_unknown_session_fails() {
        let (_d, c) = conn();
        assert!(finish(&c, "nope", 1, SessionStatus::Failed, None, 0).is_err());
        assert!(get(&c, "nope").unwrap().is_none());
    }

    #[test]
    fn events_keep_insertion_order() {
        let (_d, c) = conn();
        let id = create(&c, "x", "x", 1).unwrap();
        for (i, payload) in ["a\n", "b\n"].iter().enumerate() {
            add_event(
                &c,
                &NewEvent {
                    session_id: &id,
                    kind: kind::STDOUT,
                    payload: Some(payload),
                    timestamp: 10 + i as i64,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let evs = events(&c, &id).unwrap();
        let payloads: Vec<_> = evs.iter().map(|e| e.payload.as_deref().unwrap()).collect();
        assert_eq!(payloads, ["a\n", "b\n"]);
        assert!(evs.iter().all(|e| e.kind == kind::STDOUT));
    }
}
