use std::process::Command;

/// The caller of the DIST command falls back to a plain export only when janitor-dist exits
/// with status 2.
#[test]
fn test_no_build_system_exits_2() {
    let td = tempfile::tempdir().unwrap();
    let tree = td.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(tree.join("README"), "No build system here.\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_janitor-dist"))
        .arg("--directory")
        .arg(&tree)
        .arg("--target-dir")
        .arg(td.path())
        .env_remove("SCHROOT")
        .env_remove("DIST_RESULT")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
