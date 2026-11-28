use assert_cmd::Command;
use predicates::prelude::*;
use predicates::str::contains;
use rusqlite::Connection;

fn bin() -> Command {
    Command::cargo_bin("ianinja-agenttrace").unwrap()
}

#[test]
fn init_creates_layout_in_current_dir() {
    let dir = tempfile::tempdir().unwrap();

    bin()
        .arg("init")
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(contains("AgentTrace inicializado"));

    let root = dir.path().join(".agenttrace");
    assert!(root.join("database.sqlite").is_file());
    assert!(root.join("snapshots").is_dir());
    assert!(root.join("events").is_dir());
    assert!(root.join("config.json").is_file());

    let conn = Connection::open(root.join("database.sqlite")).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(tables, ["events", "sessions", "snapshots"]);
}

#[test]
fn init_with_path_flag_and_rerun() {
    let dir = tempfile::tempdir().unwrap();

    bin()
        .args(["init", "--path"])
        .arg(dir.path())
        .assert()
        .success();
    bin()
        .args(["init", "-p"])
        .arg(dir.path())
        .assert()
        .success()
        .stdout(contains("já estava inicializado"));
}

#[test]
fn init_fails_on_missing_dir() {
    let dir = tempfile::tempdir().unwrap();
    bin()
        .args(["init", "--path"])
        .arg(dir.path().join("nao-existe"))
        .assert()
        .failure()
        .stderr(contains("erro:"));
}

fn session_rows(dir: &std::path::Path) -> Vec<(String, String, Option<i64>, Option<i64>)> {
    let conn = Connection::open(dir.join(".agenttrace/database.sqlite")).unwrap();
    conn.prepare("SELECT agent_name, status, exit_code, pid FROM sessions")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[cfg(unix)]
#[test]
fn run_records_successful_session() {
    let dir = tempfile::tempdir().unwrap();
    bin().arg("init").current_dir(dir.path()).assert().success();

    bin()
        .args(["run", "echo hi"])
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(contains("hi"))
        .stderr(contains("completed"));

    let rows = session_rows(dir.path());
    assert_eq!(rows.len(), 1);
    let (agent, status, exit, pid) = &rows[0];
    assert_eq!(agent, "echo");
    assert_eq!(status, "completed");
    assert_eq!(*exit, Some(0));
    assert!(pid.is_some());

    let conn = Connection::open(dir.path().join(".agenttrace/database.sqlite")).unwrap();
    let stdout: String = conn
        .query_row(
            "SELECT payload FROM events WHERE type = 'stdout'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stdout, "hi\n");
}

#[cfg(unix)]
#[test]
fn run_propagates_exit_code_and_accepts_unquoted_args() {
    let dir = tempfile::tempdir().unwrap();
    bin().arg("init").current_dir(dir.path()).assert().success();

    bin()
        .args(["run", "--agent", "meu-agente", "sh", "-c", "'exit 7'"])
        .current_dir(dir.path())
        .assert()
        .code(7);

    let rows = session_rows(dir.path());
    assert_eq!(rows[0].0, "meu-agente");
    assert_eq!(rows[0].1, "failed");
    assert_eq!(rows[0].2, Some(7));
}

#[cfg(unix)]
#[test]
fn run_from_subdirectory_finds_project() {
    let dir = tempfile::tempdir().unwrap();
    bin().arg("init").current_dir(dir.path()).assert().success();
    let nested = dir.path().join("a/b");
    std::fs::create_dir_all(&nested).unwrap();

    bin()
        .args(["run", "true"])
        .current_dir(&nested)
        .assert()
        .success();
    assert_eq!(session_rows(dir.path()).len(), 1);
}

#[test]
fn run_without_init_fails() {
    let dir = tempfile::tempdir().unwrap();
    bin()
        .args(["run", "echo hi"])
        .current_dir(dir.path())
        .assert()
        .failure()
        .stderr(contains("init"));
}

#[cfg(unix)]
#[test]
fn run_records_file_events_and_reports_them() {
    let dir = tempfile::tempdir().unwrap();
    bin().arg("init").current_dir(dir.path()).assert().success();

    bin()
        .args([
            "run",
            "echo a > f.txt; sleep 0.3; echo b >> f.txt; sleep 0.3; rm f.txt; mkdir node_modules; echo x > node_modules/y.js",
        ])
        .current_dir(dir.path())
        .assert()
        .success()
        .stderr(contains("arquivos  3 mudanças"));

    let conn = Connection::open(dir.path().join(".agenttrace/database.sqlite")).unwrap();
    let events: Vec<(String, String)> = conn
        .prepare("SELECT type, file_path FROM events WHERE type LIKE 'file_%' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let expected = [
        ("file_created", "f.txt"),
        ("file_modified", "f.txt"),
        ("file_deleted", "f.txt"),
    ]
    .map(|(k, p)| (k.to_string(), p.to_string()));
    assert_eq!(events, expected);
}

fn snapshot_ids(dir: &std::path::Path) -> Vec<(String, String)> {
    let conn = Connection::open(dir.join(".agenttrace/database.sqlite")).unwrap();
    conn.prepare("SELECT id, kind FROM snapshots ORDER BY created_at, rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Criar arquivo → agente modifica → restore com confirmação → validar.
#[cfg(unix)]
#[test]
fn restore_after_run_with_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    bin().arg("init").current_dir(d).assert().success();
    std::fs::write(d.join("app.txt"), "versão boa\n").unwrap();

    bin()
        .args(["run", "echo estragado > app.txt; echo lixo > novo.txt"])
        .current_dir(d)
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(d.join("app.txt")).unwrap(),
        "estragado\n"
    );

    // Dry-run não muda nada.
    bin()
        .args(["restore", "--dry-run"])
        .current_dir(d)
        .assert()
        .success()
        .stdout(
            contains("~ app.txt")
                .and(contains("- novo.txt"))
                .and(contains("dry-run")),
        );
    assert!(d.join("novo.txt").exists());

    // "n" cancela.
    bin()
        .arg("restore")
        .current_dir(d)
        .write_stdin("n\n")
        .assert()
        .failure()
        .stderr(contains("Cancelado"));
    // EOF também cancela.
    bin()
        .arg("restore")
        .current_dir(d)
        .write_stdin("")
        .assert()
        .failure();
    assert_eq!(
        std::fs::read_to_string(d.join("app.txt")).unwrap(),
        "estragado\n"
    );

    // "s" restaura.
    bin()
        .arg("restore")
        .current_dir(d)
        .write_stdin("s\n")
        .assert()
        .success()
        .stdout(contains("restaurado").and(contains("desfazer")));
    assert_eq!(
        std::fs::read_to_string(d.join("app.txt")).unwrap(),
        "versão boa\n"
    );
    assert!(!d.join("novo.txt").exists());

    // Banco preservado: a sessão do run continua lá, mais a do restore.
    let rows = session_rows(d);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| r.0 == "echo"));
    assert!(
        rows.iter()
            .any(|r| r.0 == "agenttrace" && r.1 == "completed")
    );

    // Agora o projeto já bate com o snapshot.
    bin()
        .arg("restore")
        .current_dir(d)
        .assert()
        .success()
        .stdout(contains("Nada a restaurar"));

    // Desfazer: restaurar o backup pre_restore traz o trabalho do agente de volta.
    let backup = snapshot_ids(d)
        .into_iter()
        .find(|(_, k)| k == "pre_restore")
        .unwrap()
        .0;
    bin()
        .args(["restore", "--yes", &backup[..8]])
        .current_dir(d)
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(d.join("app.txt")).unwrap(),
        "estragado\n"
    );
    assert!(d.join("novo.txt").exists());
}

#[test]
fn manual_snapshot_list_and_restore() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    bin().arg("init").current_dir(d).assert().success();

    bin()
        .args(["snapshot", "--list"])
        .current_dir(d)
        .assert()
        .success()
        .stdout(contains("Nenhum"));
    bin()
        .args(["restore", "--yes"])
        .current_dir(d)
        .assert()
        .failure()
        .stderr(contains("run"));

    std::fs::create_dir(d.join("src")).unwrap();
    std::fs::write(d.join("src/lib.rs"), "v1").unwrap();
    bin()
        .args(["snapshot", "-m", "antes da refatoração"])
        .current_dir(d)
        .assert()
        .success()
        .stdout(contains("snapshot"));
    let id = snapshot_ids(d)[0].0.clone();

    bin()
        .args(["snapshot", "--list"])
        .current_dir(d)
        .assert()
        .success()
        .stdout(
            contains(&id[..12])
                .and(contains("manual"))
                .and(contains("antes da refatoração")),
        );

    std::fs::write(d.join("src/lib.rs"), "v2").unwrap();
    bin()
        .args(["restore", "-y", &id[..6]])
        .current_dir(d)
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(d.join("src/lib.rs")).unwrap(), "v1");
    assert!(d.join(".agenttrace/database.sqlite").is_file());
    assert!(d.join(".agenttrace/config.json").is_file());

    bin()
        .args(["restore", "-y", "zz"])
        .current_dir(d)
        .assert()
        .failure()
        .stderr(contains("erro:"));
}

/// Sobe `serve` numa porta livre e consulta a API por TCP de verdade.
#[test]
fn serve_answers_json_on_localhost() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::process::{Command as StdCommand, Stdio};

    let dir = tempfile::tempdir().unwrap();
    bin().arg("init").current_dir(dir.path()).assert().success();

    let mut child = StdCommand::new(assert_cmd::cargo::cargo_bin("ianinja-agenttrace"))
        .args(["serve", "--port", "0"])
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    // Mantém o pipe aberto: o servidor ainda imprime a URL do dashboard.
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    stdout.read_line(&mut line).unwrap();
    let addr = line.trim().rsplit("http://").next().unwrap().to_string();
    assert!(addr.starts_with("127.0.0.1:"), "{line}");

    let get = |path: &str, host: &str| {
        let mut s = TcpStream::connect(&addr).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    };
    let res = get("/api/metrics", &addr);
    let home = get("/", &addr);
    let spa = get("/sessoes/qualquer", &addr);
    let api404 = get("/api/nao-existe", &addr);
    child.kill().ok();
    let _ = child.wait();
    drop(stdout);
    assert!(res.starts_with("HTTP/1.1 200"), "{res}");
    assert!(
        res.contains("application/json") && res.contains("\"sessions\""),
        "{res}"
    );
    // A raiz entrega o dashboard embutido (ou a página de instruções).
    for page in [&home, &spa] {
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        assert!(page.contains("text/html"), "{page}");
    }
    // `/api/*` desconhecido continua sendo 404 em JSON, nunca o index.html.
    assert!(api404.starts_with("HTTP/1.1 404"), "{api404}");
    assert!(api404.contains("application/json"), "{api404}");
}

#[cfg(unix)]
fn watch_json(dir: &std::path::Path, extra: &[&str]) -> Vec<serde_json::Value> {
    let out = bin()
        .args(["watch", "--no-follow", "--json", "-n", "1000"])
        .args(extra)
        .current_dir(dir)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).expect(l))
        .collect()
}

#[cfg(unix)]
#[test]
fn watch_prints_history_as_json_lines() {
    let dir = tempfile::tempdir().unwrap();
    bin().arg("init").current_dir(dir.path()).assert().success();
    bin()
        .args(["run", "sh -c 'echo oi; echo x > novo.txt'"])
        .current_dir(dir.path())
        .assert()
        .success();

    let events = watch_json(dir.path(), &[]);
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert!(types.contains(&"session_started"), "{types:?}");
    assert!(types.contains(&"process_exited"), "{types:?}");
    assert!(types.contains(&"file_created"), "{types:?}");
    // Sem --all, stdout/stderr ficam de fora.
    assert!(!types.contains(&"stdout"), "{types:?}");
    // Em ordem cronológica.
    let ids: Vec<i64> = events.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");

    let all = watch_json(dir.path(), &["--all"]);
    assert!(
        all.iter()
            .any(|e| e["type"] == "stdout" && e["payload"] == "oi\n")
    );
}

#[cfg(unix)]
#[test]
fn watch_filters_by_session_and_limits_history() {
    let dir = tempfile::tempdir().unwrap();
    bin().arg("init").current_dir(dir.path()).assert().success();
    for _ in 0..2 {
        bin()
            .args(["run", "true"])
            .current_dir(dir.path())
            .assert()
            .success();
    }
    let all = watch_json(dir.path(), &[]);
    let first = all[0]["session_id"].as_str().unwrap().to_string();
    let only = watch_json(dir.path(), &["-s", &first[..8]]);
    assert!(!only.is_empty() && only.len() < all.len());
    assert!(only.iter().all(|e| e["session_id"] == first.as_str()));

    let out = bin()
        .args(["watch", "--no-follow", "-n", "2"])
        .current_dir(dir.path())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(!text.contains('\x1b'), "sem cor fora de TTY: {text}");
    assert!(text.contains("finalizado"), "{text}");
}

#[test]
fn watch_without_init_fails() {
    let dir = tempfile::tempdir().unwrap();
    bin()
        .args(["watch", "--no-follow"])
        .current_dir(dir.path())
        .assert()
        .failure();
}

#[cfg(windows)]
#[test]
fn run_on_windows_uses_cmd_and_propagates_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    bin().arg("init").current_dir(dir.path()).assert().success();

    bin()
        .args(["run", "echo hi"])
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout(contains("hi"))
        .stderr(contains("completed"));

    bin()
        .args(["run", "--agent", "meu-agente", "exit /b 7"])
        .current_dir(dir.path())
        .assert()
        .code(7);

    let rows = session_rows(dir.path());
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1, "completed");
    assert_eq!(rows[1].0, "meu-agente");
    assert_eq!(rows[1].2, Some(7));
}
