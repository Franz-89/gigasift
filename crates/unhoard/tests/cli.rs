#![cfg(windows)]

use std::process::{Command, Output};

use serde_json::Value;

fn unhoard(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_unhoard"))
        .args(args)
        .output()
        .unwrap()
}

fn system_root() -> String {
    format!("{}\\", std::env::var("SystemDrive").unwrap().to_uppercase())
}

#[test]
fn volumes_json_lists_the_system_drive() {
    let output = unhoard(&["volumes", "--json"]);

    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let volumes: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    let system = volumes
        .iter()
        .find(|volume| volume["root"] == system_root().as_str())
        .expect("the system drive is listed");

    assert_eq!(system["file_system"], "NTFS");
    assert_eq!(system["kind"], "fixed");
    let total = system["total"].as_u64().unwrap();
    let free = system["free"].as_u64().unwrap();
    assert!(total > 1 << 30, "{total}");
    assert!(free <= total, "{free} of {total}");
    assert!(system["rotational"].is_boolean() || system["rotational"].is_null());
    assert!(system["label"].is_string());
    // A string: JSON readers that use doubles would round a 64-bit number.
    let id = system["volume_id"].as_str().unwrap();
    assert_eq!(id.len(), 16);
    assert!(u64::from_str_radix(id, 16).unwrap() > 0);
}

#[test]
fn volumes_prints_a_table() {
    let output = unhoard(&["volumes"]);

    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout).unwrap();
    let mut lines = text.lines();
    let header = lines.next().unwrap();
    for column in [
        "ROOT",
        "LABEL",
        "FILE SYSTEM",
        "KIND",
        "DISK",
        "TOTAL",
        "FREE",
    ] {
        assert!(header.contains(column), "{header}");
    }
    let system = lines
        .find(|line| line.starts_with(&system_root()))
        .expect("the system drive is listed");
    assert!(system.contains("NTFS"), "{system}");
    assert!(system.contains("fixed"), "{system}");
    assert!(system.contains("iB"), "{system}");
}

fn assert_usage_error(args: &[&str], complaint: &str) {
    let output = unhoard(args);

    assert_eq!(output.status.code(), Some(2), "{args:?}");
    assert!(output.stdout.is_empty(), "{args:?}");
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains(complaint), "{args:?}: {text}");
    assert!(text.contains("Usage:"), "{args:?}: {text}");
}

#[test]
fn unknown_command_exits_with_2() {
    assert_usage_error(&["frobnicate"], "unknown command 'frobnicate'");
}

#[test]
fn wrong_usage_exits_with_2() {
    assert_usage_error(&[], "no command");
    assert_usage_error(&["volumes", "--jsno"], "unexpected argument '--jsno'");
    assert_usage_error(&["--frobnicate"], "unknown command '--frobnicate'");
}

#[test]
fn help_with_extra_arguments_exits_with_2() {
    assert_usage_error(&["--help", "--bogus"], "unexpected argument '--bogus'");
    assert_usage_error(
        &["volumes", "--help", "--bogus"],
        "unexpected argument '--bogus'",
    );
    assert_usage_error(
        &["volumes", "--help", "--json"],
        "unexpected argument '--json'",
    );
    assert_usage_error(&["--version", "--help"], "unexpected argument '--help'");
}

#[test]
fn help_and_version_are_printed() {
    for args in [&["--help"][..], &["-h"], &["volumes", "--help"]] {
        let output = unhoard(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("Usage:"), "{args:?}: {text}");
        assert!(text.contains("volumes [--json]"), "{args:?}: {text}");
    }
    for args in [["--version"], ["-V"]] {
        let output = unhoard(&args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim_end(),
            concat!("unhoard ", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[cfg(target_env = "msvc")]
#[test]
fn executable_carries_the_application_manifest() {
    let executable = std::fs::read(env!("CARGO_BIN_EXE_unhoard")).unwrap();
    let executable = String::from_utf8_lossy(&executable);

    for expected in [
        "level=\"asInvoker\"",
        ">true</longPathAware>",
        ">UTF-8<",
        // Windows 10 and 11.
        "{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}",
    ] {
        assert!(executable.contains(expected), "{expected}");
    }
}
