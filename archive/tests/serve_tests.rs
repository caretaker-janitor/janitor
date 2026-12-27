//! `janitor-archive serve` stops on Ctrl-C.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

janitor::test_with_database! {
    async fn serve_stops_on_ctrl_c(_test_db: TestDatabase) {
        let tmp = tempfile::tempdir().unwrap();
        let conf = tmp.path().join("janitor.conf");
        let db = TestDatabaseConfig::default().base_url;
        let text = format!("database_location: {db:?}\nartifact_location: {:?}\n", tmp.path());
        std::fs::write(&conf, text).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_janitor-archive"))
            .arg("--config").arg(&conf)
            .arg("--dists-directory").arg(tmp.path().join("dists"))
            .args(["--port=0", "--public-port=0", "--no-gpg", "serve"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap().contains("Public archive listening")));
        for _ in 0..100 {
            Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                return;
            }
        }
        child.kill().unwrap();
        panic!("serve did not stop on Ctrl-C");
    }
}
