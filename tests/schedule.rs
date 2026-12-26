#![cfg(feature = "testing")]

use janitor::test_utils::{TestDatabase, TestSchema};
use sqlx::ConnectOptions;

#[tokio::test]
async fn test_run_without_candidates_pushes_metrics() {
    let Some(db) = TestDatabase::new_optional_with_schema(TestSchema::Core)
        .await
        .unwrap()
    else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("janitor.conf");
    let url = db.pool().connect_options().to_url_lossy();
    std::fs::write(&config, format!("database_location: {:?}\n", url.as_str())).unwrap();

    // Nothing listens on port 1, so the push fails with a warning.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_janitor-schedule"))
        .arg("--config")
        .arg(&config)
        .args(["--prometheus", "http://127.0.0.1:1/"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Failed to push metrics to http://127.0.0.1:1/"));
}
