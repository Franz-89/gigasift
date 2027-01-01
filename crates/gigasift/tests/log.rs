#![cfg(windows)]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

/// `gigasift log` over the log of the program data in `local`.
fn log(local: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gigasift"))
        .arg("log")
        .args(args)
        .env("LOCALAPPDATA", local)
        .output()
        .unwrap()
}

/// A line as the program writes it, with its checksum.
fn sealed(fields: &[&str]) -> String {
    let body = fields.join("\t");
    format!("{body}\t{:08x}\n", crc32fast::hash(body.as_bytes()))
}

fn written(lines: &[String]) -> tempfile::TempDir {
    let local = tempfile::TempDir::new().unwrap();
    let folder = local.path().join("Gigasift").join("journal");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("operations.log"), lines.concat()).unwrap();
    local
}

/// Three entries, the oldest first: one that ended, a deletion from the Bin and one that did
/// not end, among lines that cannot be used.
fn history() -> tempfile::TempDir {
    written(&[
        sealed(&[
            "1",
            "I",
            "1",
            "1798553105",
            "recycle",
            "1048576",
            "C:\\/dir/file",
        ]),
        sealed(&["1", "E", "1", "1798553106", "bin", ""]),
        "not a line of the log\n".to_string(),
        sealed(&[
            "1",
            "I",
            "2",
            "1798553200",
            "delete-from-bin",
            "10",
            "C:\\/old%09name",
        ]),
        sealed(&["1", "E", "2", "1798553201", "deleted", ""]),
        // An ending with no intent, and a line that was altered.
        sealed(&["1", "E", "9", "1798553202", "bin", ""]),
        sealed(&["1", "E", "2", "1798553203", "bin", ""]).replace("bin", "bi"),
        sealed(&["1", "I", "3", "1798553300", "zip:5", "2048", "D:\\/folder"]),
    ])
}

fn entries(output: &Output) -> Value {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn json_lists_every_entry_the_newest_first() {
    let local = history();

    let output = log(local.path(), &["--json"]);

    assert_eq!(
        entries(&output),
        json!({
            "format": 1,
            "command": "log",
            "damaged": 3,
            "entries": [
                {
                    "action": "zip",
                    "outcome": "unfinished",
                    "reason": null,
                    "left": null,
                    "before": null,
                    "after": null,
                    "detail": "not finished: interrupted, or still going on",
                    "started": 1_798_553_300,
                    "ended": null,
                    "logical": 2048,
                    "path": "D:\\folder",
                },
                {
                    "action": "delete_from_bin",
                    "outcome": "deleted",
                    "reason": null,
                    "left": null,
                    "before": null,
                    "after": null,
                    "detail": "deleted for good",
                    "started": 1_798_553_200,
                    "ended": 1_798_553_201,
                    "logical": 10,
                    "path": "C:\\old\tname",
                },
                {
                    "action": "recycle",
                    "outcome": "in_bin",
                    "reason": null,
                    "left": null,
                    "before": null,
                    "after": null,
                    "detail": "moved to the Recycle Bin, its space is not free yet",
                    "started": 1_798_553_105,
                    "ended": 1_798_553_106,
                    "logical": 1_048_576,
                    "path": "C:\\dir\\file",
                },
            ],
        })
    );
    let warnings = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        warnings,
        "gigasift: warning: 3 lines of the log are damaged and left out\n"
    );
}

#[test]
fn an_entry_that_did_not_go_through_says_why() {
    let lines: Vec<String> = [
        ("skipped:changed", ""),
        ("aside:too-large", ""),
        ("failed:other", "the disk said no"),
        ("partial:3", ""),
    ]
    .iter()
    .enumerate()
    .flat_map(|(number, (outcome, detail))| {
        let number = number.to_string();
        [
            sealed(&["1", "I", &number, "1798553105", "delete", "1", "C:\\/x"]),
            sealed(&["1", "E", &number, "1798553106", outcome, detail]),
        ]
    })
    .collect();
    let local = written(&lines);

    let report = entries(&log(local.path(), &["--json"]));

    let why: Vec<_> = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry["outcome"].clone(), entry["reason"].clone()))
        .collect();
    assert_eq!(
        why,
        [
            (json!("partly_deleted"), json!(null)),
            (json!("failed"), json!("system_error")),
            (json!("set_aside"), json!("too_large")),
            (json!("skipped"), json!("changed")),
        ]
    );
    let detail = report["entries"][1]["detail"].as_str().unwrap();
    assert!(detail.contains("the disk said no"), "{detail}");
    assert_eq!(report["damaged"], 0);
}

#[test]
fn text_gives_date_action_size_outcome_and_path() {
    let local = history();

    let output = log(local.path(), &[]);

    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 6, "{text}");
    // The day depends on the zone of this PC; the shape does not.
    let shape = |line: &str| {
        line.chars()
            .take(16)
            .map(|c| if c.is_ascii_digit() { '9' } else { c })
            .collect::<String>()
    };
    assert_eq!(shape(lines[0]), "9999-99-99 99:99", "{text}");
    assert!(lines[0].ends_with("2.0 KiB  D:\\folder"), "{text}");
    assert!(
        lines[1].starts_with("    zip, then move the originals to the Recycle Bin"),
        "{text}"
    );
    assert!(
        lines[1].ends_with(": not finished: interrupted, or still going on"),
        "{text}"
    );
    // A control character of a name does not reach the terminal.
    assert!(lines[2].ends_with("10 B  C:\\old<U+0009>name"), "{text}");
    assert!(lines[4].ends_with("1.0 MiB  C:\\dir\\file"), "{text}");
    assert_eq!(
        lines[5],
        "    move to the Recycle Bin: moved to the Recycle Bin, its space is not free yet"
    );
}

#[test]
fn top_keeps_the_newest() {
    let local = history();

    let report = entries(&log(local.path(), &["--json", "--top", "2"]));

    let sizes: Vec<_> = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["logical"].as_u64().unwrap())
        .collect();
    assert_eq!(sizes, [2048, 10]);
}

#[test]
fn fifty_entries_are_shown_if_no_number_is_given() {
    let lines: Vec<String> = (1..=60)
        .map(|number| {
            let number = number.to_string();
            sealed(&[
                "1",
                "I",
                &number,
                "1798553105",
                "recycle",
                &number,
                "C:\\/x",
            ])
        })
        .collect();
    let local = written(&lines);

    let report = entries(&log(local.path(), &["--json"]));

    let entries = report["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 50);
    assert_eq!(
        (&entries[0]["logical"], &entries[49]["logical"]),
        (&json!(60), &json!(11))
    );
}

#[test]
fn a_log_that_is_not_there_is_empty_and_is_not_made() {
    let local = tempfile::TempDir::new().unwrap();

    let report = entries(&log(local.path(), &["--json"]));
    let text = log(local.path(), &[]);

    assert_eq!(report["entries"], json!([]));
    assert_eq!(report["damaged"], 0);
    assert_eq!(text.status.code(), Some(0));
    assert_eq!(text.stdout, b"Nothing in the log.\n");
    assert!(text.stderr.is_empty());
    assert_eq!(std::fs::read_dir(local.path()).unwrap().count(), 0);
}

#[test]
fn a_log_that_cannot_be_read_is_an_error() {
    let local = tempfile::TempDir::new().unwrap();
    let in_the_way = local
        .path()
        .join("Gigasift")
        .join("journal")
        .join("operations.log");
    std::fs::create_dir_all(in_the_way).unwrap();

    let output = log(local.path(), &["--json"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(
        text.starts_with("gigasift: cannot read the log: "),
        "{text}"
    );
}

#[test]
fn log_wrong_usage_exits_with_2() {
    for (args, complaint) in [
        (&["--top"][..], "--top needs a number"),
        (&["--top", "all"], "--top needs a number"),
        (&["all"], "unexpected argument 'all'"),
        (&["--full"], "unexpected argument '--full'"),
    ] {
        let output = log(Path::new(r"C:\nothing is read"), args);

        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(text.contains(complaint), "{args:?}: {text}");
        assert!(text.contains("gigasift log [--top N] [--json]"), "{text}");
    }
}

#[test]
fn an_entry_of_a_deletion_from_the_bin_speaks_of_the_bin() {
    let local = written(&[
        sealed(&[
            "1",
            "I",
            "1",
            "1798553105",
            "delete-from-bin",
            "1",
            "C:\\/x",
        ]),
        sealed(&["1", "E", "1", "1798553106", "skipped:missing", ""]),
        sealed(&["1", "I", "2", "1798553107", "recycle", "1", "C:\\/x"]),
        sealed(&["1", "E", "2", "1798553108", "skipped:missing", ""]),
    ]);

    let report = entries(&log(local.path(), &["--json"]));

    assert_eq!(
        [
            &report["entries"][0]["detail"],
            &report["entries"][1]["detail"]
        ],
        [
            "skipped: it is not there any more",
            "skipped: it is not in the Recycle Bin any more"
        ]
    );
}

#[test]
fn a_partly_deleted_entry_counts_what_is_left() {
    let local = written(&[
        sealed(&["1", "I", "1", "1798553105", "delete", "1", "C:\\/x"]),
        sealed(&["1", "E", "1", "1798553106", "partial:3", ""]),
    ]);

    let report = entries(&log(local.path(), &["--json"]));

    assert_eq!(report["entries"][0]["left"], 3);
}

#[test]
fn a_message_of_the_system_reaches_the_terminal_without_control_characters() {
    let local = written(&[
        sealed(&["1", "I", "1", "1798553105", "recycle", "1", "C:\\/x"]),
        sealed(&[
            "1",
            "E",
            "1",
            "1798553106",
            "failed:other",
            "a%1B[2J%0D%0Ab",
        ]),
        "damaged\n".to_string(),
    ]);

    let output = log(local.path(), &[]);

    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.ends_with("a<U+001B>[2J<U+000D><U+000A>b\n"),
        "{text:?}"
    );
    assert_eq!(text.lines().count(), 2, "{text:?}");
    assert!(!text.contains('\u{1b}'), "{text:?}");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "gigasift: warning: 1 line of the log is damaged and left out\n"
    );
}

/// A log that was altered can hold any number.
#[test]
fn a_time_with_no_date_keeps_the_columns_and_absurd_sizes_are_written() {
    let largest = u64::MAX.to_string();
    let local = written(&[
        sealed(&["1", "I", "1", "999999999999", "recycle", &largest, "C:\\/x"]),
        sealed(&["1", "I", "2", "1798553105", "recycle", &largest, "C:\\/x"]),
    ]);

    let text = String::from_utf8(log(local.path(), &[]).stdout).unwrap();
    let report = entries(&log(local.path(), &["--json"]));

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[2], "-                   16.0 EiB  C:\\x", "{text}");
    assert_eq!(
        lines[0].find("16.0 EiB"),
        lines[2].find("16.0 EiB"),
        "{text}"
    );
    assert_eq!(report["entries"][1]["started"], 999_999_999_999_i64);
    assert_eq!(report["entries"][1]["logical"], u64::MAX);
}
