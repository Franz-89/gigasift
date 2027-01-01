#![cfg(windows)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

fn gigasift(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gigasift"))
        .args(args)
        .output()
        .unwrap()
}

fn system_root() -> String {
    format!("{}\\", std::env::var("SystemDrive").unwrap().to_uppercase())
}

#[test]
fn volumes_json_lists_the_system_drive() {
    let output = gigasift(&["volumes", "--json"]);

    assert_eq!(output.status.code(), Some(0));
    // A locked or offline drive of this PC is reported, and nothing else.
    let warnings = String::from_utf8(output.stderr).unwrap();
    for line in warnings.lines() {
        assert!(line.starts_with("gigasift: warning: "), "{warnings}");
    }
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["format"], 1);
    assert_eq!(report["command"], "volumes");
    let system = report["volumes"]
        .as_array()
        .unwrap()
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
    let output = gigasift(&["volumes"]);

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

/// Runs `delete` with no terminal to answer at, and with the saved scans in `local`.
///
/// This is the real program on a real disk: every line here must be one that ends before anything
/// is moved, which is with `--dry-run`, or without `--yes`, as nobody is there to say yes.
fn delete(args: &[&str], local: &Path) -> Output {
    let ends = args.contains(&"--dry-run") || !args.contains(&"--yes");
    assert!(ends, "this would use the Recycle Bin of this PC: {args:?}");
    removal("delete", args, local)
}

/// As [`delete`].
fn zip(args: &[&str], local: &Path) -> Output {
    let ends = args.contains(&"--dry-run") || !args.contains(&"--yes");
    assert!(ends, "this would use the Recycle Bin of this PC: {args:?}");
    removal("zip", args, local)
}

fn removal(command: &str, args: &[&str], local: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gigasift"))
        .arg(command)
        .args(args)
        .env("LOCALAPPDATA", local)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn zip_writes_nothing_on_every_way_that_ends_before_the_move() {
    let folder = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let old = folder.path().join("old");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("a.txt"), vec![b'a'; 100_000]).unwrap();
    let note = folder.path().join("note.txt");
    std::fs::write(&note, "a note").unwrap();
    let [old, note] = [&old, &note].map(|path| path.to_str().unwrap());
    let run = |args: &[&str]| {
        let output = zip(args, local.path());
        let left = |folder: &str| std::fs::read_dir(folder).unwrap().count();
        assert_eq!(left(folder.path().to_str().unwrap()), 2, "{args:?}");
        assert_eq!(left(old), 1, "{args:?}");
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (
            output.status.code(),
            text(output.stdout),
            text(output.stderr),
        )
    };

    let (code, out, err) = run(&[old, note, "--dry-run", "--json"]);
    assert_eq!(code, Some(3), "{err}");
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["command"], "zip");
    let items = report["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{report}");
    assert_eq!(items[0]["action"], "zip");
    assert!(
        items[0]["zip_to"].as_str().unwrap().ends_with(r"\old.zip"),
        "{report}"
    );
    let expected = items[0]["expected_size"].as_u64().unwrap();
    assert!(expected > 0 && expected < 100_000, "{report}");
    assert!(
        report["refused"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("note.txt"),
        "{report}"
    );

    // Nobody is there to say yes.
    let (code, out, err) = run(&[old]);
    assert_eq!(code, Some(4), "{err}");
    assert!(out.starts_with("To zip."), "{out}");
    assert!(err.contains("Nothing was done"), "{err}");

    let (code, out, err) = run(&[old, "--permanently"]);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(err.contains("--permanently needs a terminal"), "{err}");

    assert_usage_error(&["zip"], "nothing to zip");
}

/// One test for all, so that an elevated run reads the index of the whole drive once.
#[test]
fn delete_leaves_everything_on_every_way_that_ends_before_the_move() {
    let folder = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let old = folder.path().join("old");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("a.bin"), vec![1; 100_000]).unwrap();
    std::fs::write(old.join("b.bin"), vec![1; 50_000]).unwrap();
    let note = folder.path().join("note.txt");
    std::fs::write(&note, "a note").unwrap();
    let missing = folder.path().join("typo");
    let [old, note, missing] = [&old, &note, &missing].map(|path| path.to_str().unwrap());
    let run = |args: &[&str]| {
        let output = delete(args, local.path());
        let left = |folder: &str| std::fs::read_dir(folder).unwrap().count();
        assert_eq!(left(folder.path().to_str().unwrap()), 2, "{args:?}");
        assert_eq!(left(old), 2, "{args:?}");
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (
            output.status.code(),
            text(output.stdout),
            text(output.stderr),
        )
    };

    let (code, out, err) = run(&[old, note, "--dry-run", "--json"]);
    assert_eq!(code, Some(0), "{err}");
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["command"], "delete");
    assert_eq!(report["dry_run"], true);
    let items = report["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{report}");
    for (item, (name, files)) in items.iter().zip([(r"\old", 2), (r"\note.txt", 1)]) {
        assert!(item["path"].as_str().unwrap().ends_with(name), "{item}");
        assert_eq!(item["files"], files);
        assert_eq!(item["action"], "recycle");
        assert!(item["outcome"].is_null());
    }
    assert!(report["sums"]["to_bin"].as_u64().unwrap() >= 150_000);

    // Nobody is there to say yes.
    let (code, out, err) = run(&[old, note]);
    assert_eq!(code, Some(4), "{err}");
    assert!(out.starts_with("To the Recycle Bin:\n"), "{out}");
    assert!(out.contains("2 files  ") && out.contains(r"\old"), "{out}");
    assert!(err.contains("Nothing was done"), "{err}");

    let (code, out, err) = run(&[old, missing, "--dry-run", "--yes"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(out.contains("Left as it is:\n"), "{out}");
    assert!(err.contains("typo") && !err.contains(r"\old"), "{err}");

    // Nothing that is there: nothing to scan either.
    let (code, out, err) = run(&[missing, &system_root()]);
    assert_eq!(code, Some(1), "{err}");
    assert!(out.starts_with("Left as it is:\n"), "{out}");

    let (code, out, err) = run(&[old, "--permanently"]);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(err.contains("--permanently needs a terminal"), "{err}");
}

/// Text that gets smaller, and noise that does not.
fn files_to_press(folder: &Path) {
    let text = "a line that comes again and again\n".repeat(10_000);
    std::fs::write(folder.join("text.txt"), text).unwrap();
    std::fs::write(folder.join("small.txt"), "small").unwrap();
    let mut seed = 1u64;
    let noise = std::iter::repeat_with(|| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 56) as u8
    });
    let noise: Vec<u8> = noise.take(100_000).collect();
    std::fs::write(folder.join("noise.bin"), noise).unwrap();
}

#[test]
fn compress_and_decompress_go_there_and_back_and_are_in_the_log() {
    let folder = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let app = folder.path().join("app");
    std::fs::create_dir(&app).unwrap();
    files_to_press(&app);
    let text = std::fs::read(app.join("text.txt")).unwrap();
    let path = app.to_str().unwrap();
    let run = |command, options: &[&str]| {
        let args: Vec<&str> = [path].iter().chain(options).copied().collect();
        let output = removal(command, &args, local.path());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        (output, report)
    };

    let (output, dry) = run("compress", &["--dry-run", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(dry["command"], "compress");
    assert_eq!(dry["items"][0]["files"], 2);
    assert_eq!(dry["items"][0]["after"], Value::Null);
    assert_eq!(dry["items"][0]["left"]["small"], 1);

    let (output, done) = run("compress", &["--yes", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let item = &done["items"][0];
    assert_eq!(
        (&item["changed"], &item["not_reached"]),
        (&1.into(), &0.into())
    );
    assert_eq!(item["left"]["not_smaller"], 1);
    let after = item["after"].as_u64().unwrap();
    assert!(after < item["before"].as_u64().unwrap() / 2, "{item}");
    assert_eq!(std::fs::read(app.join("text.txt")).unwrap(), text);

    let (output, back) = run("decompress", &["--yes", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(back["items"][0]["changed"], 1);
    assert!(back["after"].as_u64() > back["before"].as_u64());
    assert_eq!(std::fs::read(app.join("text.txt")).unwrap(), text);
    let (output, _) = run("decompress", &["--yes"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let told = String::from_utf8(output.stdout).unwrap();
    assert!(told.contains("no file here is compressed"), "{told}");

    let output = gigasift_keeping_in(local.path(), &["log", "--json"]);
    let log: Value = serde_json::from_slice(&output.stdout).unwrap();
    let entries = log["entries"].as_array().unwrap();
    let action = |entry: &Value| entry["action"].as_str().unwrap().to_owned();
    let actions: Vec<_> = entries.iter().map(action).collect();
    assert_eq!(actions, ["decompress", "compress"]);
    assert_eq!(entries[1]["outcome"], "resized");
    assert_eq!(entries[1]["after"], after);
}

#[test]
fn compress_killed_halfway_leaves_every_file_whole_and_can_go_on() {
    const FILES: usize = 60;
    let folder = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let app = folder.path().join("app");
    std::fs::create_dir(&app).unwrap();
    let content = |number: usize| -> Vec<u8> {
        let lines = (number * 1_000_003..).flat_map(|n| format!("{n} is a number\n").into_bytes());
        lines.take(2 << 20).collect()
    };
    for number in 0..FILES {
        std::fs::write(app.join(number.to_string()), content(number)).unwrap();
    }
    let log = local.path().join(r"Gigasift\journal\operations.log");
    let mut command = Command::new(env!("CARGO_BIN_EXE_gigasift"));
    command.arg("compress").arg(&app).args(["--yes", "--json"]);
    command
        .env("LOCALAPPDATA", local.path())
        .stdin(Stdio::null());
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command.spawn().unwrap();
    while std::fs::metadata(&log).map_or(0, |log| log.len()) == 0 {
        assert_eq!(child.try_wait().unwrap(), None, "it ended before its log");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    std::thread::sleep(std::time::Duration::from_millis(150));
    child.kill().unwrap();
    child.wait().unwrap();

    let assert_whole = || {
        for number in 0..FILES {
            let found = std::fs::read(app.join(number.to_string())).unwrap();
            assert!(found == content(number), "{number}");
        }
    };
    assert_whole();
    let path = app.to_str().unwrap();
    let output = removal("compress", &[path, "--yes", "--json"], local.path());
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let item = &report["items"][0];
    let (changed, already) = (&item["changed"], &item["left"]["already"]);
    println!("after the kill: {already} were done, {changed} were left");
    let sum = changed.as_u64().unwrap() + already.as_u64().unwrap_or(0);
    assert_eq!(sum, FILES as u64, "{item}");
    assert_whole();
}

#[test]
fn compress_changes_nothing_on_every_way_that_ends_before_the_work() {
    let folder = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    files_to_press(folder.path());
    let text = folder.path().join("text.txt");
    let text = text.to_str().unwrap();
    let missing = folder.path().join("missing");
    let missing = missing.to_str().unwrap();
    // A small folder of Windows, as what is around it is scanned.
    let windows = std::env::var("SystemRoot").unwrap() + r"\System32\drivers\etc";
    for (args, exit, told) in [
        (vec![text], 4, "no terminal to answer at"),
        (vec![text, "--dry-run"], 0, "Dry run"),
        (vec![text, missing, "--dry-run"], 3, "nothing is there"),
        (vec![text, missing, "--yes"], 1, "nothing is there"),
        (vec![&windows, "--dry-run"], 1, "protected system"),
        (vec![&windows, text, "--yes"], 1, "Nothing was done"),
        (vec![], 2, "nothing to compress"),
        (vec![text, "--permanently"], 2, "--permanently"),
    ] {
        let output = removal("compress", &args, local.path());
        assert_eq!(output.status.code(), Some(exit), "{args:?} {output:?}");
        let (out, err) = (&output.stdout, &output.stderr);
        let all = [out.as_slice(), err].concat();
        let all = String::from_utf8_lossy(&all).into_owned();
        assert!(all.contains(told), "{args:?} {all}");
    }
    // Opened to write, a compressed file would be brought back, and not be one here.
    let output = removal("decompress", &[text, "--dry-run", "--json"], local.path());
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["items"][0]["files"], 0, "{report}");
}

#[test]
fn delete_does_not_take_wildcards() {
    let local = tempfile::tempdir().unwrap();

    let output = delete(&[r"C:\nowhere\*.tmp"], local.path());

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn wrong_lines_of_delete_are_told_with_the_usage() {
    assert_usage_error(&["delete"], "nothing to delete");
    assert_usage_error(&["delete", "--dry-run"], "nothing to delete");
    assert_usage_error(&["delete", "x", "--force"], "--force");
    assert_usage_error(
        &["delete", "x", "--yes", "--permanently"],
        "--permanently always asks",
    );
}

fn assert_usage_error(args: &[&str], complaint: &str) {
    let output = gigasift(args);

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
fn help_is_given_wherever_it_is_asked_for() {
    for args in [
        &["--help", "--bogus"][..],
        &["--version", "--help"],
        &["volumes", "--json", "--help"],
        &["volumes", "--help", "--bogus"],
        &["scan", "a", "--help"],
        &["scan", "--top", "1", "-h"],
        &["delete", "a", "--help"],
        &["zip", "a", "-h"],
        &["duplicates", "a", "--delete", "--help"],
        &["suggest", "a", "--help"],
        &["log", "--top", "--help"],
    ] {
        let output = gigasift(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.starts_with("Usage:"), "{args:?}: {text}");
    }
}

#[test]
fn help_and_version_are_printed() {
    for args in [&["--help"][..], &["-h"], &["volumes", "--help"]] {
        let output = gigasift(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("Usage:"), "{args:?}: {text}");
        assert!(text.contains("volumes [--json]"), "{args:?}: {text}");
    }
    for args in [["--version"], ["-V"]] {
        let output = gigasift(&args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim_end(),
            concat!("gigasift ", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[cfg(target_env = "msvc")]
#[test]
fn executable_carries_the_application_manifest() {
    let executable = std::fs::read(env!("CARGO_BIN_EXE_gigasift")).unwrap();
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

#[test]
fn scan_folder_json_has_all_fields() {
    let folder = tempfile::TempDir::new().unwrap();
    let big = folder.path().join("big");
    std::fs::create_dir(&big).unwrap();
    std::fs::write(big.join("data"), vec![1; 200_000]).unwrap();
    std::fs::write(folder.path().join("note"), vec![1; 100_000]).unwrap();
    let root = folder.path().to_str().unwrap();

    let output = gigasift(&["scan", root, "--json", "--top", "2", "--full", "--no-save"]);

    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["format"], 1);
    assert_eq!(report["command"], "scan");
    assert_eq!(report["method"], "walk");
    assert_eq!(report["full_scan_reason"], "requested");
    let stages = &report["stage_seconds"];
    assert!(stages["scan"].as_f64().unwrap() >= 0.0);
    for stage in ["load", "refresh"] {
        assert!(stages.get(stage).unwrap().is_null(), "{stage}: {stages}");
    }
    assert!(stages.get("save").is_none(), "{stages}");
    let scan_seconds = report["scan_seconds"].as_f64().unwrap();
    assert!(scan_seconds >= 0.0);
    assert!(report["total_seconds"].as_f64().unwrap() >= scan_seconds);
    assert_eq!(report["files"], 2);
    assert_eq!(report["dirs"], 2);
    assert_eq!(report["logical"], 300_000);
    assert!(report["allocated"].as_u64().unwrap() >= 300_000);
    assert!(report["volume_used"].is_null());
    assert!(report["unattributed"].is_null());
    assert_eq!(report["unreadable"], 0);
    assert!(report["peak_memory"].as_u64().unwrap() > 1 << 20);
    let top = report["top"].as_array().unwrap();
    assert_eq!(top.len(), 2);
    // The folder and its only file weigh the same.
    assert_eq!(top[0]["path"], format!("{root}\\big"));
    assert_eq!(top[1]["path"], format!("{root}\\big\\data"));
    assert!(top[0]["allocated"].as_u64().unwrap() >= 200_000);
}

#[test]
fn scan_folder_prints_totals_and_largest_folders() {
    let folder = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(folder.path().join("big")).unwrap();
    std::fs::write(folder.path().join("big").join("data"), vec![1; 1 << 20]).unwrap();

    let output = gigasift(&["scan", folder.path().to_str().unwrap()]);

    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    let value = |label: &str| {
        let line = text.lines().find(|line| line.starts_with(label));
        line.unwrap_or_else(|| panic!("{label}: {text}"))[label.len()..].trim()
    };
    assert_eq!(value("Method"), "folder by folder");
    assert_eq!(value("Files"), "1");
    assert_eq!(value("Folders"), "2");
    assert_eq!(value("File sizes"), "1.0 MiB");
    assert_eq!(value("Size on disk"), "1.0 MiB");
    let largest = text.lines().find(|line| line.ends_with("\\big")).unwrap();
    assert!(largest.contains("1.0 MiB"), "{largest}");
    // Files are listed with the folders.
    assert!(text.contains("Largest entries:"), "{text}");
    assert!(text.contains("\\big\\data"), "{text}");
}

#[test]
fn scan_of_a_folder_saves_nothing() {
    let folder = tempfile::TempDir::new().unwrap();
    let local = tempfile::TempDir::new().unwrap();
    std::fs::write(folder.path().join("data"), [1; 10]).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_gigasift"))
        .args(["scan", folder.path().to_str().unwrap(), "--json"])
        .env("LOCALAPPDATA", local.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["full_scan_reason"], "not_supported");
    assert_eq!(std::fs::read_dir(local.path()).unwrap().count(), 0);
}

#[test]
fn scan_missing_folder_exits_with_1() {
    let folder = tempfile::TempDir::new().unwrap();
    let missing = folder.path().join("missing");

    let output = gigasift(&["scan", missing.to_str().unwrap(), "--json"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("not found"), "{text}");
}

#[test]
fn scan_wrong_usage_exits_with_2() {
    assert_usage_error(&["scan"], "nothing to scan");
    assert_usage_error(&["scan", "a", "b"], "unexpected argument 'b'");
    assert_usage_error(&["scan", "a", "--top"], "--top needs a number");
    assert_usage_error(&["scan", "a", "--top", "many"], "--top needs a number");
    assert_usage_error(&["scan", "--jsno"], "unexpected argument '--jsno'");
}

#[test]
fn help_says_what_top_lists() {
    let text = String::from_utf8(gigasift(&["--help"]).stdout).unwrap();

    assert!(
        text.contains("list the N largest entries, files and folders"),
        "{text}"
    );
}

#[test]
fn arguments_reach_the_terminal_without_control_characters() {
    for args in [&["a\u{1b}b"][..], &["scan", "x", "a\u{1b}b"]] {
        let text = String::from_utf8(gigasift(args).stderr).unwrap();

        assert!(text.contains("'a<U+001B>b'"), "{args:?}: {text:?}");
        assert!(!text.contains('\u{1b}'), "{args:?}: {text:?}");
    }
}

#[test]
fn the_reason_a_scan_failed_is_printed_without_control_characters() {
    let folder = tempfile::TempDir::new().unwrap();
    // NTFS takes the C1 controls in names; a file is not a folder to scan.
    let file = folder.path().join("a\u{9b}b");
    std::fs::write(&file, b"1").unwrap();

    let output = gigasift(&["scan", file.to_str().unwrap()]);

    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("a<U+009B>b: it is a file"), "{text:?}");
    assert!(!text.contains('\u{9b}'), "{text:?}");
}

#[test]
fn a_scan_states_the_entries_and_the_memory_of_the_tree() {
    let folder = tempfile::TempDir::new().unwrap();
    std::fs::write(folder.path().join("one"), b"1").unwrap();
    std::fs::write(folder.path().join("two"), b"22").unwrap();

    let path = folder.path().to_str().unwrap();
    let output = gigasift(&["scan", path, "--json", "--top", "0"]);

    assert_eq!(output.status.code(), Some(0));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    // The folder and its two files.
    assert_eq!(report["entries"], 3);
    let tree_bytes = report["tree_bytes"].as_u64().unwrap();
    assert!((1..1 << 20).contains(&tree_bytes), "{tree_bytes}");
}

#[test]
fn a_folder_with_other_things_is_not_taken_for_the_saved_scans() {
    let folder = tempfile::TempDir::new().unwrap();
    std::fs::write(folder.path().join("letter.txt"), b"mine").unwrap();
    let path = folder.path().to_str().unwrap();

    let output = gigasift(&["scan", path, "--json", "--bench-store", path]);

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn reading_the_file_table_is_left_out_of_the_help_and_needs_a_drive() {
    let help = gigasift(&["--help"]);
    assert!(!String::from_utf8(help.stdout).unwrap().contains("bench"));

    for args in [&["bench-read"][..], &["bench-read", "C:", "more"]] {
        assert_eq!(gigasift(args).status.code(), Some(2), "{args:?}");
    }
    let folder = tempfile::TempDir::new().unwrap();
    let output = gigasift(&["bench-read", folder.path().to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn unknown_options_exit_with_2() {
    assert_usage_error(&["volumes", "-x"], "unexpected argument '-x'");
    assert_usage_error(&["volumes", "-hx"], "unexpected argument '-h'");
    assert_usage_error(
        &["volumes", "--json=yes"],
        "unexpected argument '--json=yes'",
    );
    assert_usage_error(&["scan", "a", "--full=1"], "unexpected argument '--full=1'");
    assert_usage_error(&["scan", "a", "-x"], "unexpected argument '-x'");
}

#[test]
fn what_follows_two_dashes_is_a_path_and_not_an_option() {
    let folder = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(folder.path().join("--json")).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_gigasift"))
        .args(["scan", "--", "--json"])
        .current_dir(folder.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("Scanned "), "{text}");
    assert!(
        text.lines().next().unwrap().contains("\\--json in "),
        "{text}"
    );
}

/// NTFS takes names that are not Unicode.
#[test]
fn a_folder_whose_name_is_not_unicode_is_scanned() {
    let folder = tempfile::TempDir::new().unwrap();
    let odd = OsString::from_wide(&[u16::from(b'a'), 0xd800, u16::from(b'b')]);
    let odd = folder.path().join(odd);
    std::fs::create_dir(&odd).unwrap();
    std::fs::write(odd.join("data"), b"1").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_gigasift"))
        .arg("scan")
        .arg(&odd)
        .arg("--json")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["files"], 1);
}

/// The program with its saved scans and fingerprints in a folder of the test.
fn gigasift_keeping_in(data: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gigasift"))
        .args(args)
        .env("LOCALAPPDATA", data)
        .output()
        .unwrap()
}

#[test]
fn duplicates_finds_two_copies_and_keeps_what_it_read_for_the_next_time() {
    let files = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for name in ["one.bin", "two.bin"] {
        std::fs::write(files.path().join(name), vec![7_u8; 2 << 20]).unwrap();
    }
    let folder = files.path().to_str().unwrap();

    for run in 1..=2 {
        let output = gigasift_keeping_in(data.path(), &["duplicates", folder, "--json"]);

        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        // The temporary folder is application data, which is searched because it was chosen.
        assert!(
            errors.contains("warning: a search of a whole disk leaves this folder out"),
            "{errors}"
        );
        assert_eq!(output.status.code(), Some(0), "run {run}: {errors}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["group_count"], 1, "run {run}: {errors}");
        // A folder is walked, so not every name of its files is known.
        assert_eq!(report["recoverable_at_most"], true);
        let members = report["groups"][0]["members"].as_array().unwrap();
        assert_eq!(members.len(), 2);
        assert!(members[0].as_str().unwrap().ends_with("\\one.bin"));
    }
    let saved = data.path().join("Gigasift").join("fingerprints");
    assert_eq!(std::fs::read_dir(saved).unwrap().count(), 1);

    let larger = gigasift_keeping_in(data.path(), &["duplicates", folder, "--min-size", "3MB"]);
    assert_eq!(larger.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(larger.stdout).unwrap(),
        "no duplicates found\n"
    );
}

#[test]
fn duplicates_says_why_it_does_not_search_a_folder_of_windows() {
    let data = tempfile::tempdir().unwrap();
    let cursors = format!("{}\\Cursors", std::env::var("SystemRoot").unwrap());

    let output = gigasift_keeping_in(data.path(), &["duplicates", &cursors]);

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let errors = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(errors.contains("nothing is searched here"), "{errors}");
}

/// With no terminal nobody can choose, which is told before the search, as that can take long.
#[test]
fn duplicates_delete_needs_a_terminal_and_searches_nothing_without_one() {
    let files = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for name in ["one.bin", "two.bin"] {
        std::fs::write(files.path().join(name), vec![7_u8; 2 << 20]).unwrap();
    }
    let folder = files.path().to_str().unwrap();

    let output = gigasift_keeping_in(data.path(), &["duplicates", folder, "--delete"]);

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let errors = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(errors.contains("--delete needs a terminal"), "{errors}");
    // No search, and no scan of it, was kept.
    assert_eq!(std::fs::read_dir(data.path()).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(files.path()).unwrap().count(), 2);
}

#[test]
fn a_file_is_told_once_to_be_no_folder() {
    let folder = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let file = folder.path().join("one.bin");
    std::fs::write(&file, b"1").unwrap();
    let file = file.to_str().unwrap();

    for command in ["scan", "duplicates", "suggest"] {
        let output = gigasift_keeping_in(data.path(), &[command, file, "--json"]);

        assert_eq!(output.status.code(), Some(1), "{command}");
        assert!(output.stdout.is_empty(), "{command}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("gigasift: cannot scan {file}: it is a file, scan the folder that holds it\n"),
            "{command}"
        );
    }
}

/// As the paths of the scan are written, so that one path has one spelling.
#[test]
fn a_typed_path_that_is_not_unicode_is_written_as_those_of_the_scan_are() {
    let folder = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let odd = OsString::from_wide(&[u16::from(b'a'), 0xd800, u16::from(b'b')]);

    let output = Command::new(env!("CARGO_BIN_EXE_gigasift"))
        .arg("delete")
        .arg(folder.path().join(odd))
        .args(["--dry-run", "--json"])
        .env("LOCALAPPDATA", data.path())
        .output()
        .unwrap();

    // Nothing at all could be done.
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let missing = report["missing"][0].as_str().unwrap();
    assert!(missing.ends_with("\\a<U+D800>b"), "{missing}");
}

#[test]
fn a_typed_name_that_ends_in_a_dot_is_refused_by_every_command() {
    let files = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    // The folder that Windows would take it for.
    std::fs::create_dir(files.path().join("old")).unwrap();
    std::fs::write(files.path().join("old").join("a.bin"), b"a").unwrap();
    let typed = format!("{}\\old.", files.path().display());

    for command in ["scan", "duplicates", "suggest"] {
        let output = gigasift_keeping_in(data.path(), &[command, &typed]);

        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{command}: {errors}");
        assert!(output.stdout.is_empty(), "{command}");
        assert!(errors.contains(r"write \\?\ before"), "{command}: {errors}");
    }
    let output = gigasift_keeping_in(data.path(), &["delete", &typed, "--dry-run", "--json"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["refused"][0]["reason"], "ends_in_dot_or_space",
        "{report:#}"
    );
    assert_eq!(report["refused"][0]["path"], typed.as_str(), "{report:#}");

    // What acts gives no advice that would only lead to the next refusal.
    for line in [
        &["delete", &typed, "--dry-run"][..],
        &["zip", &typed, "--dry-run"],
        &["duplicates", &typed, "--delete"],
    ] {
        let output = gigasift_keeping_in(data.path(), line);
        let mut said = String::from_utf8_lossy(&output.stdout).into_owned();
        said.push_str(&String::from_utf8_lossy(&output.stderr));
        assert!(said.contains("does not remove or zip"), "{line:?}: {said}");
        assert!(!said.contains("write \\\\?\\"), "{line:?}: {said}");
        assert_eq!(output.status.code(), Some(1), "{line:?}: {said}");
    }
}

#[test]
fn a_name_that_ends_in_a_dot_written_in_full_is_read_and_not_acted_on() {
    let files = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let folder = format!(r"\\?\{}\old.", files.path().display());
    std::fs::create_dir(&folder).unwrap();
    for name in ["one.bin", "two.bin"] {
        std::fs::write(format!(r"{folder}\{name}"), vec![7_u8; 2 << 20]).unwrap();
    }

    for command in ["scan", "suggest", "duplicates"] {
        let output = gigasift_keeping_in(data.path(), &[command, &folder, "--json"]);

        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(0), "{command}: {errors}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        match command {
            "scan" => assert_eq!(report["files"], 2, "{report:#}"),
            "duplicates" => assert_eq!(report["group_count"], 1, "{report:#}"),
            _ => assert_eq!(report["suggestions"].as_array().unwrap().len(), 0),
        }
    }

    let file = format!(r"{folder}\one.bin");
    let output = gigasift_keeping_in(data.path(), &["delete", &file, "--dry-run", "--json"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["refused"][0]["reason"], "unopenable_name",
        "{report:#}"
    );
    let why = report["refused"][0]["detail"].as_str().unwrap();
    assert!(why.contains("does not remove or zip"), "{why}");
}

#[test]
fn a_path_that_windows_would_read_as_another_is_printed_so_that_it_is_taken_back() {
    let files = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let folder = files.path().display().to_string();
    std::fs::create_dir(format!(r"\\?\{folder}\old.")).unwrap();
    std::fs::write(format!(r"\\?\{folder}\old.\a.bin"), vec![1; 1 << 20]).unwrap();

    let output = gigasift_keeping_in(data.path(), &["scan", &folder, "--json"]);

    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let paths: Vec<&str> = report["top"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(!paths.is_empty(), "{report:#}");
    for path in paths {
        assert!(
            path.starts_with(r"\\?\") && path.contains(r"\old."),
            "{path}"
        );
        assert!(std::fs::metadata(path).is_ok(), "{path}");
    }
}

#[test]
fn what_tools_keep_inside_projects_is_searched_only_when_it_is_what_was_chosen() {
    let files = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let git = files.path().join("project").join(".git");
    std::fs::create_dir_all(git.join("objects")).unwrap();
    for name in ["one.bin", "two.bin"] {
        std::fs::write(git.join("objects").join(name), vec![7_u8; 2 << 20]).unwrap();
    }
    let groups = |folder: &std::path::Path| {
        let folder = folder.to_str().unwrap();
        let output = gigasift_keeping_in(data.path(), &["duplicates", folder, "--json"]);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        let said = errors.contains("keep inside projects");
        (report["group_count"].as_u64().unwrap(), said)
    };

    assert_eq!(groups(files.path()), (0, true));
    assert_eq!(groups(&git), (1, false));
    assert_eq!(groups(&git.join("objects")), (1, false));
}

#[test]
fn no_command_that_reads_takes_wildcards() {
    let data = tempfile::tempdir().unwrap();
    for command in ["scan", "suggest", "duplicates"] {
        for path in [r"C:\nothing\*", r"\\?\C:\nothing\?"] {
            let output = gigasift_keeping_in(data.path(), &[command, path]);

            let told = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(2), "{command} {path}: {told}");
            assert!(output.stdout.is_empty());
            assert!(told.contains(path), "{told}");
        }
    }
}
