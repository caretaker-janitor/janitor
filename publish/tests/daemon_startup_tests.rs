//! Start the janitor-publish binary against a real database.

use janitor::{test_utils::TestDatabase, test_with_database};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// How long janitor-publish may take to start or to give up.
const STARTUP: Duration = Duration::from_secs(60);

/// Read the log of the run with `config`, and remove both files.
fn take_log(config: &Path) -> String {
    let log = std::fs::read_to_string(config.with_extension("log")).unwrap();
    std::fs::remove_file(config.with_extension("log")).unwrap();
    std::fs::remove_file(config).unwrap();
    log
}

/// Write a config that names `test_db` as the database; return its path.
fn write_config(test_db: &TestDatabase) -> PathBuf {
    let mut url = url::Url::parse(
        &std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgresql://localhost/postgres".to_string()),
    )
    .unwrap();
    url.set_path(&test_db.database_name);
    let path = std::env::temp_dir().join(format!("{}.conf", test_db.database_name));
    std::fs::write(&path, format!("database_location: {:?}\n", url.as_str())).unwrap();
    path
}

/// Start janitor-publish with `config` on a free port; its log goes to
/// `<config>.log`.
fn start_publish(config: &Path, extra: &[&str]) -> (Child, u16) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log = std::fs::File::create(config.with_extension("log")).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_janitor-publish"))
        .arg("--config")
        .arg(config)
        .arg("--port")
        .arg(port.to_string())
        .args(extra)
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    (child, port)
}

/// Wait for `child` to exit; kill it and panic if it still runs after
/// [`STARTUP`].
fn wait_for_exit(mut child: Child) -> ExitStatus {
    let deadline = Instant::now() + STARTUP;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("janitor-publish still runs after {:?}", STARTUP);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// When the merge proposals cannot be counted (here: no schema, so no
/// merge_proposal table), janitor-publish ends with an error, as a daemon
/// and with --once.
fn assert_ends_when_count_fails(test_db: &TestDatabase, extra: &[&str]) {
    let config = write_config(test_db);
    let (child, _port) = start_publish(&config, extra);
    let status = wait_for_exit(child);
    let log = take_log(&config);
    assert_eq!(status.code(), Some(1), "{log}");
    assert!(
        log.contains("Failed to count merge proposals"),
        "no count error in the log: {log}"
    );
}

test_with_database! {
    async fn daemon_ends_when_count_fails(test_db: TestDatabase) {
        assert_ends_when_count_fails(&test_db, &[]);
    }
}

test_with_database! {
    async fn once_ends_when_count_fails(test_db: TestDatabase) {
        assert_ends_when_count_fails(&test_db, &["--once"]);
    }
}

test_with_database! {
    schema = Core;
    async fn daemon_serves_once_counted(test_db: TestDatabase) {
        let config = write_config(&test_db);
        let (mut child, port) = start_publish(&config, &[]);
        let deadline = Instant::now() + STARTUP;
        let listening = loop {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break true;
            }
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let exited = child.try_wait().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let log = take_log(&config);
        assert!(listening, "janitor-publish did not listen: {exited:?} {log}");
        assert!(!log.contains("Failed to count merge proposals"), "{log}");
    }
}
