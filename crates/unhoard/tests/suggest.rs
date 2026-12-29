#![cfg(windows)]

use std::fs::{File, FileTimes};
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use serde_json::Value;

fn unhoard(local: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_unhoard"))
        .args(args)
        .env("LOCALAPPDATA", local)
        .output()
        .unwrap()
}

/// A file written and last changed `days` ago.
fn aged(path: &Path, days: u64) {
    std::fs::write(path, vec![7; 64 * 1024]).unwrap();
    let then = SystemTime::now() - Duration::from_secs(days * 86_400);
    let file = File::options().write(true).open(path).unwrap();
    file.set_times(FileTimes::new().set_modified(then)).unwrap();
}

#[test]
fn an_old_file_of_a_temporary_folder_is_suggested_and_left_where_it_is() {
    let local = tempfile::tempdir().unwrap();
    // Inside the temporary folder of the user, which is a place the rules know.
    let folder = tempfile::tempdir().unwrap();
    let old = folder.path().join("left-behind.bin");
    aged(&old, 30);
    let target = folder.path().to_str().unwrap();

    let output = unhoard(local.path(), &["suggest", target, "--json"]);

    let warnings = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{warnings}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["command"], "suggest");
    let suggestions = report["suggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1, "{report:#}");
    assert_eq!(suggestions[0]["rule"], "temp_files");
    assert_eq!(suggestions[0]["level"], "safe");
    assert_eq!(suggestions[0]["use_unchecked"], false);
    let paths = suggestions[0]["paths"].as_array().unwrap();
    assert_eq!(paths.len(), 1);
    assert!(paths[0].as_str().unwrap().ends_with("left-behind.bin"));
    assert!(old.is_file());

    let text = unhoard(local.path(), &["suggest", target]);
    assert_eq!(text.status.code(), Some(0));
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("Safe to delete: "), "{text}");
    assert!(text.contains("left-behind.bin"), "{text}");
    assert!(text.contains("unhoard delete <path>"), "{text}");
}

#[test]
fn an_empty_folder_has_nothing_to_suggest_and_a_missing_one_fails() {
    let local = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let empty = unhoard(local.path(), &["suggest", folder.path().to_str().unwrap()]);
    assert_eq!(empty.status.code(), Some(0));
    let text = String::from_utf8(empty.stdout).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(
        lines[0].starts_with("Only this folder was looked at"),
        "{text}"
    );
    assert_eq!(lines[1], "Nothing to suggest here.");

    let missing = folder.path().join("not-there");
    let missing = unhoard(local.path(), &["suggest", missing.to_str().unwrap()]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());

    let wrong = unhoard(local.path(), &["suggest"]);
    assert_eq!(wrong.status.code(), Some(2));
}
