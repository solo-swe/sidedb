//! `sidedb export --json` (S11, design §4.4): the binary, run as a user runs it.

use std::process::Command;

use sidedb::{Change, FieldType, KindSchema, Schema, Store};

fn sidedb(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_sidedb"))
        .args(args)
        .output()
        .unwrap()
}

fn scratch() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("sidedb-cli-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_store_is_exported_as_json_on_stdout() {
    let dir = scratch();
    let path = dir.join("items.sqlite");
    let id = {
        let schema =
            Schema::new().kind("task", KindSchema::new().field("title", FieldType::Scalar));
        let mut store = Store::open(&path, schema).unwrap();
        store
            .put(Change::create("task").set("title", "Exported"))
            .unwrap()
    };
    let output = sidedb(&["export", "--json", path.to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    let json = String::from_utf8(output.stdout).unwrap();
    assert!(
        json.starts_with("{\"sidedb_export\":1,\"items\":["),
        "{json}"
    );
    assert!(
        json.contains(&format!("{{\"id\":\"{id}\",\"kind\":\"task\",\"deleted\":false,\"fields\":{{\"title\":\"Exported\"}}")),
        "{json}"
    );
    assert!(json.ends_with("]}\n"), "{json}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn wrong_arguments_print_the_usage() {
    let cases: [&[&str]; 4] = [
        &[],
        &["export"],
        &["export", "--yaml", "items.sqlite"],
        &["import", "--json", "items.sqlite"],
    ];
    for args in cases {
        let output = sidedb(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("usage: sidedb export --json"),
            "{args:?}"
        );
        assert_eq!(output.stdout.len(), 0, "{args:?}");
    }
}

#[test]
fn a_file_it_cant_read_fails_and_isnt_created() {
    let dir = scratch();
    let missing = dir.join("missing.sqlite");
    let output = sidedb(&["export", "--json", missing.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("sidedb: "));
    assert!(!missing.exists());
    std::fs::remove_dir_all(dir).unwrap();
}
