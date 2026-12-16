use serde_json::Value;
use std::process::Command;

#[test]
fn project_overrides_do_not_change_global_versions() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str], success: bool| {
        let output = Command::new(env!("CARGO_BIN_EXE_oga-cli"))
            .env("OGA_DB", dir.path().join("oga.db"))
            .current_dir(dir.path())
            .arg("memory")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    run(&["set", "style", "plain", "--global"], true);
    run(&["set", "style", "short"], true);
    run(&["set", "lang", "English", "--global"], true);
    let list = run(&["list"], true);
    assert!(
        list.contains("global") && list.contains("project") && !list.contains("plain"),
        "{list}"
    );
    run(
        &[
            "set",
            "style",
            "formal",
            "--global",
            "--expected-version",
            "1",
        ],
        true,
    );
    run(
        &["remove", "style", "--global", "--expected-version", "1"],
        false,
    );
    run(&["remove", "style", "--expected-version", "1"], true);
    let list: Value = serde_json::from_str(&run(&["list", "--json"], true)).unwrap();
    assert_eq!(list[1]["scope"], "global");
    assert_eq!(list[1]["value"], "formal");
    assert_eq!(list[1]["version"], 2);
}

#[test]
fn replacing_a_global_memory_invalidates_existing_editors() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_oga-cli"))
            .env("OGA_DB", dir.path().join("oga.db"))
            .args(["memory", "--global", "--json"])
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["set", "style", "first"]).status.success());
    assert!(
        run(&["remove", "style", "--expected-version", "1"])
            .status
            .success()
    );
    assert_eq!(run(&["get", "style"]).stdout, b"null\n");
    assert!(run(&["set", "style", "replacement"]).status.success());
    assert!(
        !run(&["set", "style", "stale", "--expected-version", "1"])
            .status
            .success()
    );
    assert!(
        !run(&["remove", "style", "--expected-version", "1"])
            .status
            .success()
    );
    let saved: Value = serde_json::from_slice(&run(&["get", "style"]).stdout).unwrap();
    assert_eq!(saved["value"], "replacement");
}
