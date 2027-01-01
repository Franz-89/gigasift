//! The questions of the built program, asked at a console of its own. Nothing here agrees to
//! one: the helper refuses that off the virtual disks of CI. Each test ends with all its files
//! where they were.

#![cfg(windows)]

#[path = "../../gigasift-win/tests/support/ci_disk.rs"]
mod ci_disk;
#[allow(dead_code, reason = "the tests on the virtual disks use the rest")]
#[path = "../../gigasift-win/tests/bin/program/console.rs"]
mod console;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use console::Console;
use tempfile::TempDir;

/// A folder with two groups of duplicates, and the folder where the program keeps its own data.
struct Files {
    files: TempDir,
    data: TempDir,
    made: Vec<(PathBuf, Vec<u8>)>,
}

impl Files {
    fn new() -> Self {
        let files = tempfile::tempdir().unwrap();
        let folder = files.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let made = [
            ("one.bin", 7, 2 << 20),
            ("two.bin", 7, 2 << 20),
            ("three.bin", 9, 1 << 20),
            ("four.bin", 9, 1 << 20),
        ]
        .map(|(name, byte, length)| {
            let path = folder.join(name);
            let content = vec![byte; length];
            fs::write(&path, &content).unwrap();
            (path, content)
        });
        Self {
            files,
            data: tempfile::tempdir().unwrap(),
            made: made.into(),
        }
    }

    fn folder(&self) -> PathBuf {
        self.files.path().join("folder")
    }

    /// The program on the folder of these files, with its data away from that of the person.
    fn start(&self, command: &str, options: &[&str]) -> Console {
        self.started(command, options, None)
    }

    /// The same, with a line typed before the program runs.
    fn started(&self, command: &str, options: &[&str], typed: Option<&str>) -> Console {
        let folder = self.folder();
        let mut arguments = vec![OsStr::new(command), folder.as_os_str()];
        arguments.extend(options.iter().map(OsStr::new));
        let program = Path::new(env!("CARGO_BIN_EXE_gigasift"));
        let variables = [("LOCALAPPDATA", self.data.path().as_os_str())];
        match typed {
            Some(line) => Console::start_after_typing(program, &arguments, &variables, line),
            None => Console::start_with(program, &arguments, &variables),
        }
    }

    /// All that was made is there as it was, and nothing else, such as a zip.
    #[track_caller]
    fn assert_untouched(&self) {
        for (path, content) in &self.made {
            assert!(fs::read(path).unwrap() == *content, "{}", path.display());
        }
        assert_eq!(
            fs::read_dir(self.folder()).unwrap().count(),
            self.made.len()
        );
        assert_eq!(fs::read_dir(self.files.path()).unwrap().count(), 1);
    }
}

/// Ends a run that was told no, or was cancelled.
#[track_caller]
fn assert_declined(console: Console, files: &Files) -> String {
    let (code, screen) = console.end();
    assert_eq!(code, 4, "{screen}");
    files.assert_untouched();
    screen
}

#[test]
fn delete_moves_nothing_for_any_other_answer_than_yes() {
    for answer in ["y", ""] {
        let files = Files::new();
        let mut console = files.start("delete", &[]);
        console.wait_for("type yes");

        console.type_line(answer);

        let screen = assert_declined(console, &files);
        assert!(
            screen.contains("Nothing was done."),
            "{answer:?}:\n{screen}"
        );
    }
}

#[test]
fn ctrl_c_at_the_question_does_nothing() {
    let files = Files::new();
    let mut console = files.start("delete", &[]);
    console.wait_for("type yes");

    console.press_ctrl_c();

    let screen = assert_declined(console, &files);
    assert!(screen.contains("Cancelled, nothing was done."), "{screen}");
}

#[test]
fn an_answer_typed_before_the_question_does_not_count() {
    let files = Files::new();
    let mut console = files.started("delete", &[], Some("no"));
    console.wait_for("type yes");

    // It would have ended the run, had it been taken for the answer.
    console.assert_still_runs();
    console.type_line("no");
    assert_declined(console, &files);
}

/// What the test above rests on: what is typed before a program runs waits in the console for it,
/// so that only the program can have thrown it away.
#[test]
fn what_is_typed_before_a_program_runs_reaches_it() {
    let shell = PathBuf::from(std::env::var_os("ComSpec").unwrap());

    let console = Console::start_after_typing(&shell, &[], &[], "exit 7");

    assert_eq!(console.end().0, 7);
}

#[test]
fn delete_permanently_declined_at_the_first_question_does_nothing() {
    let files = Files::new();
    let mut console = files.start("delete", &["--permanently"]);
    console.wait_for("type yes");

    console.type_line("no");

    let screen = assert_declined(console, &files);
    assert!(!screen.contains("delete forever to go on"), "{screen}");
}

#[test]
fn compress_declined_or_cancelled_writes_nothing_in_the_log() {
    for answer in [Some("y"), None] {
        let files = Files::new();
        let mut console = files.start("compress", &[]);
        console.wait_for("type yes");

        match answer {
            Some(answer) => console.type_line(answer),
            None => console.press_ctrl_c(),
        }

        assert_declined(console, &files);
        assert!(!files.data.path().join(r"Gigasift\journal").exists());
    }
}

#[test]
fn zip_declined_makes_no_zip_and_moves_nothing() {
    for options in [&[][..], &["--permanently"]] {
        let files = Files::new();
        let mut console = files.start("zip", options);
        console.wait_for("type yes");

        console.type_line("no");

        assert_declined(console, &files);
    }
}

#[test]
fn a_group_is_asked_again_skipped_or_left_and_nothing_is_done() {
    let files = Files::new();
    let mut console = files.start("duplicates", &["--delete"]);
    console.wait_for("which copy stays?");

    // There is no ninth copy: the same group is asked again.
    console.type_line("9");
    console.wait_for("which copy stays?");
    console.type_line("");
    console.wait_for("which copy stays?");
    console.type_line("q");

    let (code, screen) = console.end();

    assert_eq!(code, 0, "{screen}");
    assert!(
        screen.contains("Nothing was chosen to delete: nothing was done."),
        "{screen}"
    );
    files.assert_untouched();
}

#[test]
fn a_dry_run_with_a_choice_lists_and_does_nothing() {
    let files = Files::new();
    let mut console = files.start("duplicates", &["--delete", "--dry-run"]);
    console.wait_for("which copy stays?");
    console.type_line("2");
    console.wait_for("which copy stays?");
    console.type_line("");

    let (code, screen) = console.end();

    assert_eq!(code, 0, "{screen}");
    assert!(screen.contains("Dry run: nothing was done."), "{screen}");
    assert!(!screen.contains("Type yes"), "{screen}");
    files.assert_untouched();
}

#[test]
#[should_panic(expected = "virtual disks of CI")]
fn the_helper_types_no_yes_here() {
    let shell = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    Console::start_after_typing(&shell, &[], &[], " YES ");
}

#[test]
#[should_panic(expected = "virtual disks of CI")]
fn the_helper_types_no_delete_forever_here() {
    let shell = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    Console::start(&shell, &[]).type_line("delete forever");
}
