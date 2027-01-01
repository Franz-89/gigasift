//! The built program on the Bin of the virtual disk, as a person and a script run it. Its path is
//! in `GIGASIFT_TEST_PROGRAM` and its log where `LOCALAPPDATA` says: the script that makes the
//! disks sets both.

use std::ffi::OsStr;

use serde_json::Value;

use super::*;
use crate::ci_disk::expected;
use crate::operate::{log_on_a_virtual_disk, snapshot, written};
use crate::ours::{entry_of, has_users};
use crate::setup::make_old;
use console::Console;

#[path = "program/console.rs"]
mod console;
#[path = "program/duplicates.rs"]
mod duplicates;
#[path = "program/zip.rs"]
mod zip;

/// The disk, refused unless it and that of the log are virtual ones of CI.
fn disk() -> Disk {
    let disk = Disk::new();
    log_on_a_virtual_disk(&disk);
    disk
}

fn program() -> PathBuf {
    PathBuf::from(expected("GIGASIFT_TEST_PROGRAM"))
}

/// The arguments of a command on these paths: nothing but the test disk is ever named to the
/// program.
fn arguments<'a>(
    disk: &Disk,
    command: &'a str,
    paths: &[&'a Path],
    options: &[&'a str],
) -> Vec<&'a OsStr> {
    for path in paths {
        assert!(path.starts_with(&disk.root), "{}", path.display());
    }
    let mut arguments = vec![OsStr::new(command)];
    arguments.extend(paths.iter().map(|path| path.as_os_str()));
    arguments.extend(options.iter().map(|&option| OsStr::new(option)));
    arguments
}

fn delete<'a>(disk: &Disk, paths: &[&'a Path], options: &[&'a str]) -> Vec<&'a OsStr> {
    arguments(disk, "delete", paths, options)
}

/// The program with no console and no input, as a script runs it.
struct Ran {
    code: i32,
    out: String,
    err: String,
}

fn run(arguments: &[&OsStr]) -> Ran {
    let mut child = Command::new(program())
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let out = read_all(child.stdout.take().unwrap());
    let err = read_all(child.stderr.take().unwrap());
    let status = wait(&mut child, 300).expect("the program does not end");
    let (out, err) = (out.join().unwrap(), err.join().unwrap());
    println!("{arguments:?}\n{out}{err}");
    Ran {
        code: status.code().unwrap(),
        out,
        err,
    }
}

fn console(arguments: &[&OsStr]) -> Console {
    Console::start(&program(), arguments)
}

/// Of each entry of the log about what is in `folder`: the path below it, the action, the outcome
/// and the reason. Sorted.
fn logged(folder: &Path) -> Vec<[String; 4]> {
    let ran = run(&["log", "--json", "--top", "100000"].map(OsStr::new));
    assert_eq!(ran.code, 0, "{}", ran.err);
    let report: Value = serde_json::from_str(&ran.out).unwrap();
    assert_eq!(report["damaged"], 0);
    let prefix = format!("{}\\", folder.to_str().unwrap()).to_lowercase();
    let entries = report["entries"].as_array().unwrap().iter();
    let mut found: Vec<_> = entries
        .filter_map(|entry| {
            let path = entry["path"].as_str().unwrap();
            let path = path.strip_prefix(r"\\?\").unwrap_or(path);
            let below = path.to_lowercase().strip_prefix(&prefix)?.to_owned();
            let text = |name: &str| entry[name].as_str().unwrap_or_default().to_owned();
            Some([below, text("action"), text("outcome"), text("reason")])
        })
        .collect();
    found.sort();
    found
}

fn entries(expected: &[[&str; 4]]) -> Vec<[String; 4]> {
    let mut entries: Vec<_> = expected.iter().map(|e| e.map(str::to_owned)).collect();
    entries.sort();
    entries
}

/// The originals of all that is in the Bin of the disk. Sorted.
fn originals(disk: &Disk) -> Vec<String> {
    let entries = disk.entries().into_iter();
    let mut originals: Vec<_> = entries.map(|entry| entry.original).collect();
    originals.sort();
    originals
}

fn names(paths: &[&Path]) -> Vec<String> {
    let paths = paths.iter();
    let mut names: Vec<_> = paths
        .map(|path| path.to_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

/// A file and a folder with a file two levels down.
fn a_file_and_a_folder(folder: &Path) -> (PathBuf, PathBuf) {
    let single = written(folder.join("single.txt"), 100_000);
    let full = directory(folder.join("folder"));
    written(full.join("one.txt"), 100_000);
    written(directory(full.join("inner")).join("two.txt"), 20);
    (single, full)
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn yes_moves_to_the_bin_what_can_be_restored() {
    let disk = disk();
    let folder = disk.folder();
    let (single, full) = a_file_and_a_folder(&folder);
    let before = [&single, &full].map(|path| snapshot(path));

    let ran = run(&delete(&disk, &[&single, &full], &["--yes"]));

    assert_eq!(ran.code, 0, "{}{}", ran.out, ran.err);
    assert!(!there(&single) && !there(&full));
    assert_eq!(originals(&disk), names(&[&single, &full]));
    let log = entries(&[
        ["folder", "recycle", "in_bin", ""],
        ["single.txt", "recycle", "in_bin", ""],
    ]);
    assert_eq!(logged(&folder), log);
    for (path, before) in [&single, &full].into_iter().zip(before) {
        assert!(restore(&entry_of(disk.entries(), path).content));
        assert!(snapshot(path) == before, "{}", path.display());
    }
}

/// Waits for the question before the move, with all that it is about on the screen above it and
/// nothing moved yet.
#[track_caller]
fn wait_for_the_question(console: &mut Console, disk: &Disk, items: &[&Path]) {
    let screen = console.wait_for("type yes");
    for item in items {
        let name = item.to_str().unwrap().to_lowercase();
        assert!(screen.contains(&name), "{name} is not listed:\n{screen}");
        assert!(there(item), "{name}");
    }
    assert!(screen.contains("recycle bin"), "{screen}");
    assert!(originals(disk).is_empty());
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_list_comes_before_the_question_and_only_yes_moves() {
    let disk = disk();
    let folder = disk.folder();
    let (single, full) = a_file_and_a_folder(&folder);
    let items: [&Path; 2] = [&single, &full];
    let before = items.map(snapshot);

    for answer in [Some("y"), Some("no"), None] {
        let mut console = console(&delete(&disk, &items, &[]));
        wait_for_the_question(&mut console, &disk, &items);
        match answer {
            Some(answer) => console.type_line(answer),
            None => console.press_ctrl_c(),
        }

        let (code, screen) = console.end();

        assert_eq!(code, 4, "{answer:?}:\n{screen}");
        assert!(items.map(snapshot) == before, "{answer:?}");
        assert!(originals(&disk).is_empty(), "{answer:?}");
        assert_eq!(logged(&folder), entries(&[]), "{answer:?}");
    }

    let mut console = console(&delete(&disk, &items, &[]));
    wait_for_the_question(&mut console, &disk, &items);
    console.type_line("yes");

    let (code, screen) = console.end();

    assert_eq!(code, 0, "{screen}");
    assert!(!there(&single) && !there(&full), "{screen}");
    assert_eq!(originals(&disk), names(&items));
    let log = entries(&[
        ["folder", "recycle", "in_bin", ""],
        ["single.txt", "recycle", "in_bin", ""],
    ]);
    assert_eq!(logged(&folder), log);
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_yes_typed_before_the_question_moves_nothing() {
    let disk = disk();
    let folder = disk.folder();
    let (single, full) = a_file_and_a_folder(&folder);
    let items: [&Path; 2] = [&single, &full];
    let before = items.map(snapshot);
    let arguments = delete(&disk, &items, &[]);
    let mut console = Console::start_after_typing(&program(), &arguments, &[], "yes");
    wait_for_the_question(&mut console, &disk, &items);

    console.assert_still_runs();
    console.type_line("no");

    let (code, screen) = console.end();

    assert_eq!(code, 4, "{screen}");
    assert!(items.map(snapshot) == before, "{screen}");
    assert!(originals(&disk).is_empty(), "{screen}");
    assert_eq!(logged(&folder), entries(&[]), "{screen}");
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn permanently_frees_only_what_this_run_moved() {
    let disk = disk();
    let folder = disk.folder();
    let older = written(folder.join("older.txt"), 50);
    recycle(&older, USUAL, "refuse");
    assert!(!there(&older));
    let older_entry = entry_of(disk.entries(), &older);
    let older_files = [&older_entry.card, &older_entry.content];
    let older_before = older_files.map(|path| fs::read(path).unwrap());
    let (single, full) = a_file_and_a_folder(&folder);

    // Declined at the second question: it all stays in the Bin.
    let mut first = console(&delete(&disk, &[&single, &full], &["--permanently"]));
    first.wait_for("type yes");
    first.type_line("yes");
    // Without lasting ids nothing is found again in the Bin, so nothing is asked about it.
    if has_users(&disk) {
        first.wait_for("type delete forever");
        first.type_line("yes");
    }

    let (code, screen) = first.end();

    assert!(!there(&single) && !there(&full), "{screen}");
    assert_eq!(code, if has_users(&disk) { 0 } else { 3 }, "{screen}");
    assert_eq!(originals(&disk), names(&[&older, &single, &full]));
    let declined = [
        ["folder", "recycle", "in_bin", ""],
        ["single.txt", "recycle", "in_bin", ""],
    ];
    assert_eq!(logged(&folder), entries(&declined));

    let other = written(folder.join("other.txt"), 70_000);
    let mut second = console(&delete(&disk, &[&other], &["--permanently"]));
    second.wait_for("type yes");
    second.type_line("yes");
    if has_users(&disk) {
        second.wait_for("type delete forever");
        second.type_line("delete forever");
    }

    let (code, screen) = second.end();

    assert!(!there(&other), "{screen}");
    assert_eq!(code, if has_users(&disk) { 0 } else { 3 }, "{screen}");
    // Neither what was in the Bin before nor what an earlier run left there.
    let mut kept = vec![older.as_path(), single.as_path(), full.as_path()];
    let mut log = declined.to_vec();
    log.push(["other.txt", "recycle", "in_bin", ""]);
    if has_users(&disk) {
        log.push(["other.txt", "delete_from_bin", "deleted", ""]);
    } else {
        assert!(!screen.contains("delete forever"), "{screen}");
        assert!(screen.contains("Stays in the Recycle Bin"), "{screen}");
        kept.push(&other);
    }
    assert_eq!(originals(&disk), names(&kept));
    assert_eq!(
        older_files.map(|path| fs::read(path).unwrap()),
        older_before
    );
    assert_eq!(logged(&folder), entries(&log));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_the_bin_is_off_for_stays_unless_deleted_for_good() {
    let disk = disk();
    let folder = disk.folder();
    let (single, full) = a_file_and_a_folder(&folder);
    let items: [&Path; 2] = [&single, &full];
    let before = items.map(snapshot);
    set_volume("NukeOnDelete", 1);
    let set_aside = [
        ["folder", "recycle", "set_aside", "bin_off"],
        ["single.txt", "recycle", "set_aside", "bin_off"],
    ];

    let ran = run(&delete(&disk, &items, &["--yes"]));

    // Nothing was done.
    assert_eq!(ran.code, 1, "{}{}", ran.out, ran.err);
    for item in items {
        assert!(ran.out.contains(item.to_str().unwrap()), "{}", ran.out);
    }
    assert!(ran.out.contains("--permanently"), "{}", ran.out);
    assert!(items.map(snapshot) == before);
    assert!(originals(&disk).is_empty());
    assert_eq!(logged(&folder), entries(&set_aside));

    // Declined at the question about what the Bin did not take.
    let mut declined = console(&delete(&disk, &items, &["--permanently"]));
    declined.wait_for("type yes");
    declined.type_line("yes");
    declined.wait_for("type delete forever");
    declined.type_line("delete");

    let (code, screen) = declined.end();

    assert_eq!(code, 4, "{screen}");
    assert!(items.map(snapshot) == before);
    let mut log = [set_aside, set_aside].concat();
    assert_eq!(logged(&folder), entries(&log));

    let mut console = console(&delete(&disk, &items, &["--permanently"]));
    console.wait_for("type yes");
    console.type_line("yes");
    console.wait_for("type delete forever");
    assert!(items.map(snapshot) == before);
    console.type_line("delete forever");

    let (code, screen) = console.end();

    assert_eq!(code, 0, "{screen}");
    assert!(!there(&single) && !there(&full), "{screen}");
    assert!(originals(&disk).is_empty());
    log.extend(set_aside);
    log.extend([
        ["folder", "delete_for_good", "deleted", ""],
        ["single.txt", "delete_for_good", "deleted", ""],
    ]);
    assert_eq!(logged(&folder), entries(&log));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_is_too_large_for_the_bin_stays_unless_deleted_for_good() {
    let disk = disk();
    let folder = disk.folder();
    let small = written(folder.join("small.txt"), 1_000);
    let big = file(folder.join("big.bin"), 30 * MB);
    make_old(&big);
    // In megabytes: with the margin that is left free, a small file fits and the big one is
    // larger than the Bin takes even when empty.
    set_volume("MaxCapacity", 80);
    set_volume("NukeOnDelete", 0);

    let ran = run(&delete(&disk, &[&small, &big], &["--yes"]));

    assert_eq!(ran.code, 3, "{}{}", ran.out, ran.err);
    assert!(!there(&small) && there(&big));
    assert!(ran.out.contains(big.to_str().unwrap()), "{}", ran.out);
    assert!(ran.out.contains("--permanently"), "{}", ran.out);
    assert_eq!(originals(&disk), names(&[&small]));
    let first = [
        ["big.bin", "recycle", "set_aside", "too_large"],
        ["small.txt", "recycle", "in_bin", ""],
    ];
    assert_eq!(logged(&folder), entries(&first));

    let next = written(folder.join("next.txt"), 1_000);
    let mut console = console(&delete(&disk, &[&next, &big], &["--permanently"]));
    console.wait_for("type yes");
    console.type_line("yes");
    // What is in the Bin stays there, and is not asked about where it could not be found.
    if has_users(&disk) {
        console.wait_for("type delete forever");
        console.type_line("no");
    }
    console.wait_for("type delete forever");
    assert_eq!(fs::metadata(&big).unwrap().len(), 30 * MB);
    console.type_line("delete forever");

    let (code, screen) = console.end();

    assert_eq!(code, if has_users(&disk) { 0 } else { 3 }, "{screen}");
    assert!(!there(&next) && !there(&big), "{screen}");
    assert_eq!(originals(&disk), names(&[&small, &next]));
    let mut log = first.to_vec();
    log.extend([
        ["big.bin", "recycle", "set_aside", "too_large"],
        ["big.bin", "delete_for_good", "deleted", ""],
        ["next.txt", "recycle", "in_bin", ""],
    ]);
    assert_eq!(logged(&folder), entries(&log));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn yes_with_a_missing_path_touches_nothing() {
    let disk = disk();
    let folder = disk.folder();
    let (single, full) = a_file_and_a_folder(&folder);
    let missing = folder.join("missing.txt");
    let before = [&single, &full].map(|path| snapshot(path));

    let ran = run(&delete(&disk, &[&single, &missing, &full], &["--yes"]));

    assert_eq!(ran.code, 1, "{}{}", ran.out, ran.err);
    assert!(ran.err.contains(missing.to_str().unwrap()), "{}", ran.err);
    assert!([&single, &full].map(|path| snapshot(path)) == before);
    assert!(originals(&disk).is_empty());
    assert_eq!(logged(&folder), entries(&[]));
}
