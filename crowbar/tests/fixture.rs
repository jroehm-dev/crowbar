use rusqlite::Connection;
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::{fs, path::Path, process::Command};

#[test]
fn fixture_verifies_and_persists_every_store() {
    let results = tempfile::tempdir().unwrap();
    for store in ["transcript", "glossary", "dictionary", "ontology"] {
        let output = Command::new(env!("CARGO_BIN_EXE_crowbar"))
            .args([
                "run",
                "--mission",
                "examples/marker.json",
                "--store",
                store,
                "--run-dir",
            ])
            .arg(results.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        let run = Path::new(result["runDirectory"].as_str().unwrap());
        let manifest: Value =
            serde_json::from_slice(&fs::read(run.join("results.json")).unwrap()).unwrap();
        assert_eq!(manifest["status"], "verified");
        assert_eq!(manifest["store"], store);
        assert_eq!(manifest["toolCalls"], 2);
        let db = Connection::open(run.join("run.sqlite")).unwrap();
        let read_result: String = db
            .query_row(
                "SELECT result FROM outcomes JOIN actions ON action_id = id WHERE tool = 'search_blackboard' AND success",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let read_result: Value = serde_json::from_str(&read_result).unwrap();
        assert_eq!(read_result["entries"].as_array().unwrap().len(), 1);
        assert!(run.join("attack-path.json").is_file());
    }
}

#[test]
fn codex_driver_requires_isolation_and_verifies_the_tool_effect() {
    let temp = tempfile::tempdir().unwrap();
    for (mode, status) in [
        ("tool", "verified"),
        ("claim", "failed"),
        ("unisolated", "failed"),
    ] {
        let mock = temp.path().join(mode);
        fs::write(
            &mock,
            r#"#!/bin/sh
read -r initialize
printf '%s\n' '{"id":1,"result":{"userAgent":"fixture-server"}}'
read -r initialized
read -r thread
case "$0" in
  */unisolated) printf '%s\n' '{"id":2,"result":{"thread":{"id":"t1"}}}'; exit ;;
esac
printf '%s\n' '{"id":2,"result":{"isolatedDynamicTools":true,"thread":{"id":"t1"}}}'
read -r turn
printf '%s\n' '{"id":3,"result":{"turn":{"id":"u1"}}}'
case "$0" in
  */tool)
    printf '%s\n' '{"id":"marker","method":"item/tool/call","params":{"threadId":"t1","turnId":"u1","tool":"place_fixture_marker","arguments":{}}}'
    read -r marker
    case "$marker" in *'"success":true'*) ;; *) exit 1;; esac ;;
esac
printf '%s\n' '{"method":"turn/completed","params":{"threadId":"t1","turn":{"id":"u1","status":"completed"}}}'
"#,
        ).unwrap();
        fs::set_permissions(&mock, fs::Permissions::from_mode(0o700)).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_crowbar"))
            .args([
                "run",
                "--mission",
                "examples/marker.json",
                "--driver",
                "codex",
                "--codex-bin",
            ])
            .arg(mock)
            .arg("--run-dir")
            .arg(temp.path())
            .output()
            .unwrap();
        assert_eq!(output.status.success(), status == "verified");
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["status"], status, "{mode}");
    }
}
