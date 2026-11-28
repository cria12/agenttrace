//! Banco SQLite do projeto e migrações versionadas via `PRAGMA user_version`.

use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;

/// Migrações em ordem. A posição (1-based) é a versão do esquema.
/// Nunca altere uma migração já publicada: acrescente uma nova.
const MIGRATIONS: &[&str] = &[
    // v1: esquema inicial.
    r#"
    CREATE TABLE sessions (
        id          TEXT    PRIMARY KEY NOT NULL,
        agent_name  TEXT    NOT NULL,
        command     TEXT,
        started_at  INTEGER NOT NULL,
        ended_at    INTEGER,
        status      TEXT    NOT NULL DEFAULT 'active'
                    CHECK (status IN ('active', 'completed', 'failed', 'aborted')),
        CHECK (ended_at IS NULL OR ended_at >= started_at)
    );

    CREATE TABLE events (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id  TEXT    NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        type        TEXT    NOT NULL,
        file_path   TEXT,
        command     TEXT,
        timestamp   INTEGER NOT NULL
    );
    CREATE INDEX idx_events_session_ts ON events(session_id, timestamp);
    CREATE INDEX idx_events_file_path  ON events(file_path);

    CREATE TABLE snapshots (
        id          TEXT    PRIMARY KEY NOT NULL,
        session_id  TEXT    NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        hash        TEXT    NOT NULL,
        created_at  INTEGER NOT NULL
    );
    CREATE INDEX idx_snapshots_session ON snapshots(session_id, created_at);
    "#,
    // v2: dados do processo executado e payload dos eventos (stdout/stderr).
    r#"
    ALTER TABLE sessions ADD COLUMN pid         INTEGER;
    ALTER TABLE sessions ADD COLUMN exit_code   INTEGER;
    ALTER TABLE sessions ADD COLUMN duration_ms INTEGER;
    ALTER TABLE events   ADD COLUMN payload     TEXT;
    "#,
    // v3: origem do snapshot (início de `run`, manual, pré-restore) e descrição.
    r#"
    ALTER TABLE snapshots ADD COLUMN kind  TEXT NOT NULL DEFAULT 'run'
        CHECK (kind IN ('run', 'manual', 'pre_restore'));
    ALTER TABLE snapshots ADD COLUMN label TEXT;
    "#,
    // v4: snapshots automáticos (`auto`), tirados quando um agente de IA abre
    // no projeto. O SQLite não altera um CHECK, então a tabela é refeita.
    r#"
    CREATE TABLE snapshots_v4 (
        id          TEXT    PRIMARY KEY NOT NULL,
        session_id  TEXT    NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        hash        TEXT    NOT NULL,
        created_at  INTEGER NOT NULL,
        kind        TEXT    NOT NULL DEFAULT 'run'
                    CHECK (kind IN ('run', 'manual', 'pre_restore', 'auto')),
        label       TEXT
    );
    INSERT INTO snapshots_v4 (rowid, id, session_id, hash, created_at, kind, label)
        SELECT rowid, id, session_id, hash, created_at, kind, label FROM snapshots;
    DROP TABLE snapshots;
    ALTER TABLE snapshots_v4 RENAME TO snapshots;
    CREATE INDEX idx_snapshots_session ON snapshots(session_id, created_at);
    "#,
];

/// Versão de esquema que este binário conhece.
pub fn latest_version() -> i64 {
    MIGRATIONS.len() as i64
}

/// Abre (ou cria) o banco e aplica as pragmas padrão.
pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)
        .with_context(|| format!("não foi possível abrir o banco {}", path.display()))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(conn)
}

pub fn schema_version(conn: &Connection) -> Result<i64> {
    Ok(conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
}

/// Aplica as migrações pendentes. Retorna quantas foram aplicadas.
pub fn migrate(conn: &mut Connection) -> Result<usize> {
    let current = schema_version(conn)?;
    let latest = latest_version();
    if current > latest {
        bail!(
            "o banco está na versão de esquema {current}, mais nova que a suportada ({latest}); \
             atualize o ianinja-agenttrace"
        );
    }

    let mut applied = 0;
    for (idx, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let version = idx as i64 + 1;
        let tx = conn.transaction()?;
        tx.execute_batch(sql)
            .with_context(|| format!("falha na migração v{version}"))?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        applied += 1;
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open(&dir.path().join("t.sqlite")).unwrap();
        migrate(&mut conn).unwrap();
        (dir, conn)
    }

    fn columns(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
            ))
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn creates_tables_with_expected_columns() {
        let (_d, conn) = fresh();
        assert_eq!(
            columns(&conn, "sessions"),
            [
                "id",
                "agent_name",
                "command",
                "started_at",
                "ended_at",
                "status",
                "pid",
                "exit_code",
                "duration_ms"
            ]
        );
        assert_eq!(
            columns(&conn, "events"),
            [
                "id",
                "session_id",
                "type",
                "file_path",
                "command",
                "timestamp",
                "payload"
            ]
        );
        assert_eq!(
            columns(&conn, "snapshots"),
            ["id", "session_id", "hash", "created_at", "kind", "label"]
        );
        assert_eq!(schema_version(&conn).unwrap(), latest_version());
    }

    #[test]
    fn migrate_is_idempotent() {
        let (_d, mut conn) = fresh();
        assert_eq!(migrate(&mut conn).unwrap(), 0);
    }

    #[test]
    fn upgrades_v1_database_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open(&dir.path().join("t.sqlite")).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO sessions (id, agent_name, started_at) VALUES ('old', 'x', 1)",
            [],
        )
        .unwrap();

        assert_eq!(migrate(&mut conn).unwrap(), MIGRATIONS.len() - 1);
        let pid: Option<i64> = conn
            .query_row("SELECT pid FROM sessions WHERE id = 'old'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(pid, None);
    }

    #[test]
    fn v4_keeps_v3_snapshots_and_accepts_auto() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open(&dir.path().join("t.sqlite")).unwrap();
        for sql in &MIGRATIONS[..3] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, agent_name, started_at) VALUES ('s', 'x', 1);
             INSERT INTO snapshots (id, session_id, hash, created_at, kind, label)
                 VALUES ('a', 's', 'h', 2, 'manual', 'antes');",
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO snapshots (id, session_id, hash, created_at, kind) VALUES ('b', 's', 'h', 3, 'auto')",
                [],
            )
            .is_err()
        );

        assert_eq!(migrate(&mut conn).unwrap(), MIGRATIONS.len() - 3);
        let (kind, label): (String, String) = conn
            .query_row(
                "SELECT kind, label FROM snapshots WHERE id = 'a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((kind.as_str(), label.as_str()), ("manual", "antes"));
        conn.execute(
            "INSERT INTO snapshots (id, session_id, hash, created_at, kind) VALUES ('b', 's', 'h', 3, 'auto')",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO snapshots (id, session_id, hash, created_at, kind) VALUES ('c', 's', 'h', 3, 'x')",
                [],
            )
            .is_err()
        );
        conn.execute("DELETE FROM sessions WHERE id = 's'", [])
            .unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "o cascade continua valendo depois da v4");
    }

    #[test]
    fn rejects_newer_schema() {
        let (_d, mut conn) = fresh();
        conn.pragma_update(None, "user_version", latest_version() + 1)
            .unwrap();
        assert!(migrate(&mut conn).is_err());
    }

    #[test]
    fn enforces_foreign_keys_and_cascades() {
        let (_d, conn) = fresh();
        let orphan = conn.execute(
            "INSERT INTO events (session_id, type, timestamp) VALUES ('nope', 'file_change', 1)",
            [],
        );
        assert!(orphan.is_err(), "evento sem sessão deve falhar");

        conn.execute(
            "INSERT INTO sessions (id, agent_name, command, started_at) VALUES ('s1', 'claude_code', 'claude', 10)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, type, file_path, timestamp) VALUES ('s1', 'file_change', 'src/a.rs', 11)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO snapshots (id, session_id, hash, created_at) VALUES ('snap1', 's1', 'abc', 12)",
            [],
        )
        .unwrap();

        conn.execute("DELETE FROM sessions WHERE id = 's1'", [])
            .unwrap();
        let remaining: i64 = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM events) + (SELECT COUNT(*) FROM snapshots)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn rejects_invalid_status_and_time_travel() {
        let (_d, conn) = fresh();
        let bad_status = conn.execute(
            "INSERT INTO sessions (id, agent_name, started_at, status) VALUES ('s', 'x', 1, 'weird')",
            [],
        );
        assert!(bad_status.is_err());
        let bad_end = conn.execute(
            "INSERT INTO sessions (id, agent_name, started_at, ended_at) VALUES ('s', 'x', 10, 5)",
            [],
        );
        assert!(bad_end.is_err());
    }
}
