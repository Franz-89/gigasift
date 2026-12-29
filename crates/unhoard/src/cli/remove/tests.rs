use std::ffi::OsString;

use serde_json::{Value, json};
use unhoard_actions::{Failure as Wrong, NoBin, PlaceKind};

use super::*;
use crate::cli::args::{Command, parse};
use pc::{Disk, Pc, Person, Screen};

mod pc;

const FIRST_QUESTION: &str = "ask Move this";
const FREE_QUESTION: &str = "ask Delete for good what is listed above as in the Recycle Bin";
const LAST_QUESTION: &str = "ask Delete for good the item listed above that the Recycle Bin did";

struct Ran {
    exit: u8,
    out: String,
    err: String,
}

impl Ran {
    fn json(&self) -> Value {
        serde_json::from_str(&self.out).expect("one object and nothing else")
    }
}

/// Runs the command line. `answers` are typed one after another; `None` is no terminal.
fn delete(pc: &Pc, line: &[&str], answers: Option<&[&'static str]>) -> Ran {
    delete_seen(pc, line, answers, true)
}

fn delete_seen(pc: &Pc, line: &[&str], answers: Option<&[&'static str]>, out_is_seen: bool) -> Ran {
    let line = ["delete"].iter().chain(line).map(OsString::from);
    let Ok(Command::Delete(args)) = parse(line) else {
        panic!("a wrong command line");
    };
    let mut person = Person {
        pc,
        answers: answers.map(|answers| answers.iter().copied().collect()),
    };
    let result = remove(
        &args,
        &pc,
        &mut Desk {
            talk: &mut person,
            out: Screen { pc, name: "out" },
            err: Screen { pc, name: "err" },
            out_is_seen,
            json: args.json,
            progress: &|| pc.interrupts.progress(),
        },
    );
    let left = person.answers.map_or(0, |answers| answers.len());
    assert_eq!(left, 0, "answers that nobody asked for");
    all_was_asked(pc);
    let exit = match result {
        Ok(exit) => exit as u8,
        Err(Failure::Usage(_)) => 2,
        Err(Failure::Output(_)) => 99,
        Err(_) => 1,
    };
    Ran {
        exit,
        out: pc.events("out ").concat(),
        err: pc.events("err ").concat(),
    }
}

/// Holds for every run here: nothing is deleted for good that was not named on the screen before
/// the answer right before it, which was the whole phrase.
fn all_was_asked(pc: &Pc) {
    let log = pc.log.borrow();
    for (at, event) in log.iter().enumerate() {
        let deleted = event
            .strip_prefix("empty ")
            .or(event.strip_prefix("delete "));
        let Some(path) = deleted else { continue };
        let answer = log[..at]
            .iter()
            .rposition(|event| event.starts_with("answer "));
        let answer = answer.expect("deleted without a question");
        assert_eq!(log[answer], "answer delete forever", "{log:#?}");
        let name = path.rsplit('\\').next().unwrap();
        let shown = |event: &String| {
            (event.starts_with("out ") || event.starts_with("err ")) && event.contains(name)
        };
        assert!(log[..answer].iter().any(shown), "{path} was not shown");
    }
}

/// Nothing was moved, and no operation was even begun.
fn untouched(pc: &Pc) {
    assert_eq!(pc.events("operate "), [""; 0]);
    assert!(pc.disk.borrow().bin.is_empty());
    assert!(pc.disk.borrow().gone.is_empty());
}

fn is_there(pc: &Pc, path: &str) -> bool {
    pc.disk.borrow().entries.contains_key(path)
}

fn is_in_bin(pc: &Pc, path: &str) -> bool {
    pc.disk.borrow().is_in_bin(path)
}

/// Two items to delete, and one that nobody names.
fn downloads(disk: &mut Disk) {
    disk.file(r"C:\dl\old\a.bin", 3 << 20);
    disk.file(r"C:\dl\old\b.bin", 1 << 20);
    disk.file(r"C:\dl\setup.exe", 2 << 20);
    disk.file(r"C:\dl\keep.txt", 10);
}

const OLD: &str = r"C:\dl\old";
const SETUP: &str = r"C:\dl\setup.exe";

// The list and the first question.

#[test]
fn a_plain_run_reads_like_this() {
    let pc = Pc::new(downloads);

    let ran = delete(&pc, &[OLD, SETUP], Some(&["yes"]));

    assert_eq!(ran.exit, 0);
    assert_eq!(
        ran.out,
        r"To the Recycle Bin:
     4.0 MiB       2 files  C:\dl\old
     2.0 MiB        1 file  C:\dl\setup.exe

2 items, 6.0 MiB to the Recycle Bin. This frees no space until the Recycle Bin is emptied.

In the Recycle Bin now:
     4.0 MiB       2 files  C:\dl\old
     2.0 MiB        1 file  C:\dl\setup.exe

In the Recycle Bin: 6.0 MiB, not free until it is emptied
Freed: nothing
"
    );
    assert_eq!(ran.err, "");
    assert!(is_in_bin(&pc, OLD) && is_in_bin(&pc, SETUP));
    assert!(is_there(&pc, r"C:\dl\keep.txt"));
}

/// A path that was typed proves nothing about what lies there by now: that is scanned, and shown,
/// and compared with this scan when it is moved.
#[test]
fn what_is_moved_is_what_was_scanned_and_then_shown() {
    let pc = Pc::new(downloads);
    pc.on(FIRST_QUESTION, |pc| {
        let mut disk = pc.disk.borrow_mut();
        disk.entries.get_mut(SETUP).unwrap().modified = 9;
    });

    let ran = delete(&pc, &[OLD, SETUP], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    assert!(is_in_bin(&pc, OLD) && is_there(&pc, SETUP));
    let steps = ["scan ", "out To the", "ask ", "answer yes", "operate "];
    let places = steps.map(|step| pc.place_of(step).unwrap());
    assert!(places.is_sorted(), "{places:?}");
    assert_eq!(pc.events("scan ").len(), 1);
}

#[test]
fn everything_is_listed_before_the_question() {
    let pc = Pc::new(|disk| {
        downloads(disk);
        disk.file(r"C:\dl\cloud\note.txt", 5);
        disk.file(r"C:\dl\app\app.exe", 7);
        disk.link(r"C:\dl\shortcut");
    });
    pc.places.borrow_mut().extend([
        (r"C:\dl\cloud".to_owned(), PlaceKind::Synced),
        (r"C:\dl\app".to_owned(), PlaceKind::Program),
    ]);
    let line = [
        OLD,
        r"C:\dl\old\a.bin",
        r"C:\dl\cloud",
        r"C:\dl\app",
        r"C:\dl\shortcut",
        r"C:\dl\typo",
    ];

    let ran = delete(&pc, &line, Some(&["no"]));

    assert_eq!(ran.exit, 4);
    untouched(&pc);
    let list = &pc.log.borrow()[..pc.place_of(FIRST_QUESTION).unwrap()];
    let list = list.iter().find_map(|event| event.strip_prefix("out "));
    assert_eq!(
        list.unwrap(),
        r"To the Recycle Bin:
     4.0 MiB       2 files  C:\dl\old
         5 B        1 file  C:\dl\cloud
                            warning: it is synced, so removing it removes it from the cloud too
         0 B          link  C:\dl\shortcut

Inside one of these, so it goes with it:
  C:\dl\old\a.bin
      inside C:\dl\old

Left as it is:
  C:\dl\typo
      there is nothing by this path
  C:\dl\app
      it is, or is inside, an installed program, which its uninstaller removes

3 items, 4.0 MiB to the Recycle Bin. This frees no space until the Recycle Bin is emptied.
"
    );
}

#[test]
fn only_yes_confirms() {
    for answer in [
        "",
        "y",
        "Yes",
        "YES",
        "yes ",
        " yes",
        "no",
        "delete forever",
    ] {
        let pc = Pc::new(downloads);

        let ran = delete(&pc, &[OLD], Some(&[answer]));

        assert_eq!(ran.exit, 4, "{answer:?}");
        assert_eq!(ran.err, "Nothing was done.\n", "{answer:?}");
        untouched(&pc);
    }
}

#[test]
fn without_a_terminal_the_list_is_all_there_is() {
    let pc = Pc::new(downloads);

    let ran = delete(&pc, &[OLD], None);

    assert_eq!(ran.exit, 4);
    assert!(ran.out.contains(OLD), "{}", ran.out);
    assert!(ran.err.contains("--yes"), "{}", ran.err);
    assert_eq!(pc.events("ask "), [""; 0]);
    untouched(&pc);
}

#[test]
fn a_dry_run_only_lists() {
    for (line, exit) in [
        (&[OLD, "--dry-run"][..], 0),
        (&[OLD, "--dry-run", "--yes"], 0),
        (&[OLD, "--dry-run", "--permanently"], 0),
        (&[OLD, r"C:\dl\typo", "--dry-run"], 3),
        (&[OLD, r"C:\dl\typo", "--dry-run", "--yes"], 3),
        (&[r"C:\dl\typo", "--dry-run"], 3),
    ] {
        for answers in [None, Some(&[][..])] {
            let pc = Pc::new(downloads);

            let ran = delete(&pc, line, answers);

            assert_eq!(ran.exit, exit, "{line:?}");
            assert!(
                ran.out.contains("Dry run: nothing was done.\n"),
                "{}",
                ran.out
            );
            let asks = ran.out.contains("After the move Unhoard would ask");
            assert_eq!(asks, line.contains(&"--permanently"));
            let warns = ran.err.contains("Without --dry-run nothing would be done");
            assert_eq!(warns, line.contains(&"--yes") && exit == 3, "{}", ran.err);
            untouched(&pc);
        }
    }
}

#[test]
fn yes_asks_nothing_when_all_is_well() {
    for answers in [None, Some(&[][..])] {
        let pc = Pc::new(downloads);

        let ran = delete(&pc, &[OLD, SETUP, "--yes"], answers);

        assert_eq!(ran.exit, 0);
        assert!(is_in_bin(&pc, OLD) && is_in_bin(&pc, SETUP));
    }
}

#[test]
fn yes_does_nothing_if_anything_is_in_the_way() {
    for (other, exit, why) in [
        (r"C:\dl\typo", 1, "there is nothing"),
        (r"C:\dl\app", 1, "an installed program"),
        (r"C:\dl\cloud", 4, "it is synced"),
    ] {
        let pc = Pc::new(|disk| {
            downloads(disk);
            disk.file(r"C:\dl\app\app.exe", 7);
            disk.file(r"C:\dl\cloud\note.txt", 5);
        });
        pc.places.borrow_mut().extend([
            (r"C:\dl\app".to_owned(), PlaceKind::Program),
            (r"C:\dl\cloud".to_owned(), PlaceKind::Synced),
        ]);

        let ran = delete(&pc, &[OLD, other, "--yes"], Some(&[]));

        assert_eq!(ran.exit, exit, "{other}");
        assert!(ran.err.starts_with("Nothing was done: "), "{}", ran.err);
        assert!(
            ran.err.contains(other) && ran.err.contains(why),
            "{}",
            ran.err
        );
        assert!(!ran.err.contains(OLD), "{}", ran.err);
        untouched(&pc);
    }
}

#[test]
fn at_a_terminal_the_rest_goes_on_without_what_is_missing() {
    let pc = Pc::new(downloads);

    let ran = delete(&pc, &[OLD, r"C:\dl\typo"], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    assert!(is_in_bin(&pc, OLD));
}

#[test]
fn with_nothing_to_move_nothing_is_asked() {
    let pc = Pc::new(downloads);

    let ran = delete(&pc, &[r"C:\dl\typo", r"C:\"], Some(&[]));

    assert_eq!(ran.exit, 1);
    assert!(
        ran.out.contains("Nothing to move to the Recycle Bin."),
        "{}",
        ran.out
    );
    untouched(&pc);
}

#[test]
fn a_wildcard_is_a_wrong_command() {
    let pc = Pc::new(downloads);

    let ran = delete(&pc, &[OLD, r"C:\dl\*.tmp"], Some(&[]));

    assert_eq!(ran.exit, 2);
    assert!(ran.err.contains(r"C:\dl\*.tmp"), "{}", ran.err);
    assert_eq!(pc.events("scan "), [""; 0]);
}

#[test]
fn what_is_named_twice_goes_and_counts_once() {
    let pc = Pc::new(downloads);

    let ran = delete(&pc, &[OLD, OLD, r"C:\dl\old\a.bin"], Some(&["yes"]));

    assert_eq!(ran.exit, 0);
    assert!(
        ran.out.contains("1 item, 4.0 MiB to the Recycle Bin."),
        "{}",
        ran.out
    );
    assert_eq!(pc.events("recycle "), [OLD]);
    assert_eq!(pc.events("ask ").len(), 1);
}

#[test]
fn shared_space_is_told_with_who_shares_it() {
    let pc = Pc::new(|disk| {
        disk.file(r"C:\dl\one\film", 5 << 20);
        disk.file(r"C:\dl\one\note", 1 << 10);
        disk.file(r"C:\dl\two\note", 1 << 10);
        disk.name(r"C:\dl\one\film", r"C:\dl\two\film");
    });

    let ran = delete(&pc, &[r"C:\dl\one", r"C:\dl\two"], Some(&["no"]));

    let shared = "These share 5.0 MiB, free only once all of them are gone for good:
  C:\\dl\\one
  C:\\dl\\two
";
    assert!(ran.out.contains(shared), "{}", ran.out);
    assert!(ran.out.contains("2 items, 5.0 MiB to the"), "{}", ran.out);
}

#[test]
fn names_from_the_disk_cannot_write_to_the_terminal() {
    let name = "C:\\dl\\a\u{1b}[2K\u{202e}b";
    let pc = Pc::new(|disk| disk.file(name, 5));

    let ran = delete(&pc, &[name], Some(&["yes"]));

    assert_eq!(ran.exit, 0);
    let all = ran.out + &ran.err + &pc.events("ask ").concat();
    assert!(!all.contains(['\u{1b}', '\u{202e}']), "{all:?}");
}

// Results.

#[test]
fn what_the_bin_does_not_take_stays_and_is_told() {
    let mut pc = Pc::new(downloads);
    pc.no_bin.insert(SETUP.to_owned(), NoBin::TooLarge);

    let ran = delete(&pc, &[OLD, SETUP], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    assert!(is_there(&pc, SETUP));
    let results = ran.out.split("emptied.\n").nth(1).unwrap();
    assert_eq!(
        results,
        r"
Not done:
  C:\dl\setup.exe
      not moved: it is too large for the Recycle Bin

In the Recycle Bin now:
     4.0 MiB       2 files  C:\dl\old

In the Recycle Bin: 4.0 MiB, not free until it is emptied
Freed: nothing

Nothing happened to what the Recycle Bin did not take. To delete it for good, run the command again with --permanently: it asks first.
"
    );
}

#[test]
fn the_exit_code_tells_all_some_or_none() {
    for (stuck, exit) in [(&[][..], 0), (&[OLD], 3), (&[OLD, SETUP], 1)] {
        let pc = Pc::new(downloads);
        let fails = stuck.iter().map(|path| ((*path).to_owned(), Wrong::InUse));
        pc.fails.borrow_mut().extend(fails);

        let ran = delete(&pc, &[OLD, SETUP], Some(&["yes"]));

        assert_eq!(ran.exit, exit, "{stuck:?}");
        let told = ran.out.matches("another program is using it").count();
        assert_eq!(told, stuck.len(), "{}", ran.out);
    }
}

#[test]
fn a_log_that_is_full_stops_the_rest_and_is_told() {
    let pc = Pc::new(downloads);
    pc.log_room.set(Some(1));

    let ran = delete(&pc, &[OLD, SETUP], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    assert_eq!(pc.events("recycle "), [OLD]);
    assert!(
        ran.err.contains("the log could not be written"),
        "{}",
        ran.err
    );
    assert!(ran.out.contains("not reached"), "{}", ran.out);
}

// Several volumes.

fn two_drives(disk: &mut Disk) {
    downloads(disk);
    disk.file(r"D:\big\film.mkv", 8 << 20);
}

const FILM: &str = r"D:\big\film.mkv";

#[test]
fn two_volumes_are_one_question_and_two_operations() {
    let pc = Pc::new(two_drives);

    let ran = delete(&pc, &[OLD, FILM], Some(&["yes"]));

    assert_eq!(ran.exit, 0);
    assert_eq!(pc.events("ask ").len(), 1);
    assert_eq!(pc.events("operate "), [r"C:\dl", r"D:\big"]);
    let asked = pc.place_of("ask ").unwrap();
    assert!(pc.place_of(r"scan D:\big").unwrap() < asked);
    assert!(ran.out.contains("2 items, 12.0 MiB to the"), "{}", ran.out);
    assert!(
        ran.out.contains("In the Recycle Bin: 12.0 MiB,"),
        "{}",
        ran.out
    );
}

#[test]
fn a_volume_that_does_not_begin_does_not_stop_the_other() {
    let mut pc = Pc::new(two_drives);
    pc.log_locked.insert(r"C:\".to_owned());

    let ran = delete(&pc, &[OLD, FILM], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    assert!(is_there(&pc, OLD) && is_in_bin(&pc, FILM));
    let results = ran.out.split("emptied.\n").nth(1).unwrap();
    assert!(
        results.starts_with("\nNot done:\n  C:\\dl\\old\n      not touched: "),
        "{results}"
    );
}

#[test]
fn a_disk_that_cannot_be_scanned_is_left_out() {
    let pc = Pc::new(two_drives);
    pc.unscannable.borrow_mut().insert(r"D:\big".to_owned());

    let ran = delete(&pc, &[OLD, FILM], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    assert!(is_in_bin(&pc, OLD) && is_there(&pc, FILM));
    assert!(
        ran.out.contains("could not be scanned: access denied"),
        "{}",
        ran.out
    );
}

// What is scanned.

#[test]
fn the_index_of_the_volume_is_used_where_it_can_be() {
    for (elevated, no_index, scanned) in [
        (false, false, r"C:\dl"),
        (true, false, r"C:\"),
        (true, true, r"C:\dl"),
    ] {
        let mut pc = Pc::new(downloads);
        pc.elevated = elevated;
        pc.no_index = no_index;

        let ran = delete(&pc, &[OLD], Some(&["yes"]));

        assert_eq!(ran.exit, 0, "{}", ran.err);
        assert_eq!(pc.events("scan "), [scanned]);
        assert!(is_in_bin(&pc, OLD));
        let told = ran
            .err
            .contains("The file index of the volume cannot be used");
        assert_eq!(told, no_index, "{}", ran.err);
    }
}

#[test]
fn a_scan_that_is_due_is_saved_before_the_question() {
    let mut pc = Pc::new(downloads);
    pc.save_due = true;
    pc.save_fails = true;

    let ran = delete(&pc, &[OLD], Some(&["yes"]));

    assert_eq!(ran.exit, 0);
    assert!(pc.place_of("save ").unwrap() < pc.place_of("ask ").unwrap());
    assert!(
        ran.err.contains("the scan was not saved: the disk is full"),
        "{}",
        ran.err
    );
}

// For good.

/// One item that the Bin takes and one that it does not.
fn one_of_each() -> Pc {
    let mut pc = Pc::new(downloads);
    pc.no_bin.insert(SETUP.to_owned(), NoBin::TooLarge);
    pc
}

#[test]
fn permanently_needs_a_terminal_before_anything_is_scanned() {
    let pc = Pc::new(downloads);

    let ran = delete(&pc, &[OLD, "--permanently"], None);

    assert_eq!(ran.exit, 2);
    assert_eq!(*pc.log.borrow(), [""; 0]);
}

#[test]
fn permanently_asks_twice_more_with_a_list_for_each() {
    let pc = one_of_each();
    let answers = ["yes", "delete forever", "delete forever"];

    let ran = delete(&pc, &[OLD, SETUP, "--permanently"], Some(&answers));

    assert_eq!(ran.exit, 0);
    assert!(!is_there(&pc, SETUP) && !is_in_bin(&pc, OLD));
    let results = ran.out.split("emptied.\n").nth(1).unwrap();
    assert_eq!(
        results,
        r"
Not done:
  C:\dl\setup.exe
      not moved: it is too large for the Recycle Bin

In the Recycle Bin now:
     4.0 MiB       2 files  C:\dl\old

Deleted for good:
     4.0 MiB       2 files  C:\dl\old

Not taken by the Recycle Bin:
     2.0 MiB        1 file  C:\dl\setup.exe
                            not moved: it is too large for the Recycle Bin

Deleted for good:
     2.0 MiB        1 file  C:\dl\setup.exe

In the Recycle Bin: nothing from this command
Freed: about 6.0 MiB
"
    );
    let asked = pc.events("ask ");
    assert!(asked[1].contains("about 4.0 MiB"), "{asked:?}");
    assert!(asked[2].contains("about 2.0 MiB"), "{asked:?}");
    // It is looked at again, and not taken from the scan before.
    assert_eq!(pc.events("scan ").len(), 2);
}

#[test]
fn any_other_answer_leaves_things_where_they_are() {
    for answer in [
        "yes",
        "",
        "Delete forever",
        "delete forever ",
        "delete  forever",
    ] {
        let pc = one_of_each();

        let ran = delete(
            &pc,
            &[OLD, SETUP, "--permanently"],
            Some(&["yes", answer, answer]),
        );

        assert_eq!(ran.exit, 0, "{answer:?}");
        assert!(is_there(&pc, SETUP) && is_in_bin(&pc, OLD), "{answer:?}");
        assert!(pc.disk.borrow().gone.is_empty());
        let end = "In the Recycle Bin: 4.0 MiB, not free until it is emptied\nFreed: nothing\n";
        assert!(ran.out.ends_with(end), "{}", ran.out);
    }
}

#[test]
fn if_all_is_left_at_the_last_question_nothing_was_confirmed() {
    let pc = one_of_each();

    let ran = delete(&pc, &[SETUP, "--permanently"], Some(&["yes", "no"]));

    assert_eq!(ran.exit, 4);
    assert_eq!(
        pc.events("ask ").len(),
        2,
        "nothing is in the Bin to ask about"
    );
    assert!(is_there(&pc, SETUP));
}

#[test]
fn what_changed_in_the_bin_stays_there_and_is_not_told_as_free() {
    let pc = Pc::new(downloads);
    pc.on(FREE_QUESTION, |pc| {
        let mut disk = pc.disk.borrow_mut();
        let of = |(was, _): &&mut (String, _)| was == SETUP;
        let (_, moved) = disk.bin.values_mut().find(of).unwrap();
        moved.get_mut(SETUP).unwrap().modified = 9;
    });

    let line = [OLD, SETUP, "--permanently"];
    let ran = delete(&pc, &line, Some(&["yes", "delete forever"]));

    assert_eq!(ran.exit, 3);
    assert!(is_in_bin(&pc, SETUP) && !is_in_bin(&pc, OLD));
    assert_eq!(pc.events("scan ").len(), 1, "nothing to look at again");
    let last = ran.out.split("Deleted for good:").nth(1).unwrap();
    assert_eq!(
        last,
        r"
     4.0 MiB       2 files  C:\dl\old

In the Recycle Bin now:
     2.0 MiB        1 file  C:\dl\setup.exe
                            skipped: it changed after it went to the Recycle Bin, check it there

In the Recycle Bin: 2.0 MiB, not free until it is emptied
Freed: about 4.0 MiB
"
    );
}

#[test]
fn what_cannot_be_found_in_the_bin_again_is_told_as_there() {
    let mut pc = Pc::new(downloads);
    pc.no_receipt.insert(SETUP.to_owned());

    let line = [SETUP, "--permanently", "--json"];
    let ran = delete(&pc, &line, Some(&["yes", "delete forever"]));

    assert_eq!(ran.exit, 3);
    let item = &ran.json()["items"][0];
    assert_eq!(item["outcome"], "in_bin");
    assert_eq!(item["reason"], "not_found_in_bin");
    assert_eq!(
        ran.json()["sums"],
        json!({"to_bin": 2 << 20, "in_bin": 2 << 20, "freed": 0})
    );
}

#[test]
fn what_is_deleted_in_part_is_neither_free_nor_whole() {
    let mut pc = Pc::new(downloads);
    pc.partial.insert(OLD.to_owned(), 2);

    let ran = delete(
        &pc,
        &[OLD, "--permanently"],
        Some(&["yes", "delete forever"]),
    );

    assert_eq!(ran.exit, 3);
    assert!(
        ran.out
            .contains("only partly deleted, at least 2 items are left"),
        "{}",
        ran.out
    );
    let end = "In the Recycle Bin: 4.0 MiB, not free until it is emptied\nFreed: nothing\n";
    assert!(ran.out.ends_with(end), "{}", ran.out);
}

#[test]
fn what_changed_since_the_bin_refused_it_is_not_asked_about() {
    let pc = one_of_each();
    pc.on(FREE_QUESTION, |pc| {
        let mut disk = pc.disk.borrow_mut();
        disk.entries.get_mut(SETUP).unwrap().modified = 9;
    });

    let ran = delete(&pc, &[OLD, SETUP, "--permanently"], Some(&["yes", "no"]));

    assert_eq!(ran.exit, 3);
    assert!(is_there(&pc, SETUP));
    let left = "\nLeft as it is:\n  C:\\dl\\setup.exe\n      not touched: ";
    assert!(ran.out.contains(left), "{}", ran.out);
}

#[test]
fn what_cannot_be_looked_at_again_is_told_and_not_asked_about() {
    let pc = one_of_each();
    pc.on(FREE_QUESTION, |pc| {
        pc.unscannable.borrow_mut().insert(r"C:\dl".to_owned());
    });

    let ran = delete(
        &pc,
        &[OLD, SETUP, "--permanently"],
        Some(&["yes", "delete forever"]),
    );

    assert_eq!(ran.exit, 3);
    assert!(is_there(&pc, SETUP) && !is_in_bin(&pc, OLD));
    let after = ran.out.split("\nLeft as it is:\n").nth(1);
    let after = after.expect("nothing says why no question came");
    assert!(after.contains(SETUP), "{after}");
    assert!(after.contains("it could not be looked at again"), "{after}");
}

#[test]
fn the_last_copy_is_told_before_the_question() {
    let mut pc = one_of_each();
    pc.lost_copies = vec![vec![b"C:\\dl".to_vec(), b"setup.exe".to_vec()]];

    delete(&pc, &[SETUP, "--permanently"], Some(&["yes", "no"]));

    let told = "Duplicates of which this deletes the last copy:\n  C:\\dl\\setup.exe\n";
    let log = pc.log.borrow();
    let told = log.iter().position(|event| event.contains(told)).unwrap();
    assert!(told < pc.place_of(LAST_QUESTION).unwrap());
}

// Ctrl+C.

#[test]
fn ctrl_c_before_the_move_does_nothing() {
    for (event, answers) in [("scan ", &[][..]), (FIRST_QUESTION, &["yes"])] {
        let pc = Pc::new(downloads);
        pc.on(event, |pc| pc.press());

        let ran = delete(&pc, &[OLD, "--json"], Some(answers));

        assert_eq!(ran.exit, 4, "{event}");
        untouched(&pc);
        assert!(!ran.json()["stopped"].is_null());
    }
}

#[test]
fn ctrl_c_during_the_move_stops_between_two_items() {
    let pc = Pc::new(two_drives);
    pc.on("recycle ", |pc| pc.press());

    let ran = delete(&pc, &[OLD, SETUP, FILM], Some(&["yes"]));

    assert_eq!(ran.exit, 4);
    assert_eq!(pc.events("recycle "), [OLD]);
    assert_eq!(pc.events("operate "), [r"C:\dl"]);
    assert!(is_there(&pc, SETUP) && is_there(&pc, FILM));
    assert_eq!(ran.out.matches("not reached").count(), 2, "{}", ran.out);
    assert!(
        ran.out.contains("In the Recycle Bin: 4.0 MiB,"),
        "{}",
        ran.out
    );
}

#[test]
fn ctrl_c_before_an_operation_that_does_not_begin_is_told_as_that() {
    let mut pc = Pc::new(downloads);
    pc.log_locked.insert(r"C:\".to_owned());
    pc.on("operate ", |pc| pc.press());

    let ran = delete(&pc, &[OLD, "--json"], Some(&["yes"]));

    assert_eq!(ran.exit, 4);
    assert_eq!(ran.json()["stopped"], "cancelled");
    assert!(is_there(&pc, OLD));
}

#[test]
fn ctrl_c_at_a_later_question_ends_all_that_follows() {
    let pc = one_of_each();
    pc.on(FREE_QUESTION, |pc| pc.press());

    let line = [OLD, SETUP, "--permanently"];
    let ran = delete(&pc, &line, Some(&["yes", "delete forever"]));

    assert_eq!(ran.exit, 4);
    assert!(is_in_bin(&pc, OLD) && is_there(&pc, SETUP));
    assert_eq!(pc.events("ask ").len(), 2);
    assert!(
        ran.out.contains("In the Recycle Bin: 4.0 MiB,"),
        "{}",
        ran.out
    );
}

#[test]
fn ctrl_c_is_no_plain_no_even_if_nothing_follows() {
    for (question, answers) in [
        (FREE_QUESTION, &["yes", "no"][..]),
        (LAST_QUESTION, &["yes", "no", "no"]),
    ] {
        let mut pc = Pc::new(downloads);
        if question == LAST_QUESTION {
            pc.no_bin.insert(SETUP.to_owned(), NoBin::Full);
        }
        pc.on(question, |pc| pc.press());

        let ran = delete(&pc, &[OLD, SETUP, "--permanently"], Some(answers));

        assert_eq!(ran.exit, 4, "{question}");
        assert!(ran.err.contains("Cancelled."), "{}", ran.err);
    }
}

#[test]
fn ctrl_c_while_freeing_leaves_the_rest_in_the_bin() {
    let pc = Pc::new(downloads);
    pc.on("empty ", |pc| pc.press());

    let line = [OLD, SETUP, "--permanently"];
    let ran = delete(&pc, &line, Some(&["yes", "delete forever"]));

    assert_eq!(ran.exit, 4);
    assert!(is_in_bin(&pc, SETUP));
    let end = "In the Recycle Bin: 2.0 MiB, not free until it is emptied\nFreed: about 4.0 MiB\n";
    assert!(ran.out.ends_with(end), "{}", ran.out);
}

// Where it is written.

#[test]
fn if_the_list_cannot_be_shown_nothing_is_done() {
    for line in [&[OLD][..], &[OLD, "--yes"]] {
        let pc = Pc::new(downloads);
        pc.out_closed.set(true);

        let ran = delete(&pc, line, Some(&[]));

        assert_eq!(ran.exit, 1);
        assert!(ran.err.contains("nothing was done"), "{}", ran.err);
        untouched(&pc);
    }
}

#[test]
fn an_output_that_closes_midway_stops_nothing() {
    let pc = Pc::new(downloads);
    pc.on("recycle ", |pc| pc.out_closed.set(true));

    let ran = delete(&pc, &[OLD, SETUP], Some(&["yes"]));

    assert_eq!(ran.exit, 0);
    assert_eq!(pc.events("recycle "), [OLD, SETUP]);
    assert!(ran.err.contains("In the Recycle Bin now:"), "{}", ran.err);
    assert!(
        ran.err.contains("In the Recycle Bin: 6.0 MiB,"),
        "{}",
        ran.err
    );
}

#[test]
fn nothing_is_asked_about_a_list_that_nobody_saw() {
    let pc = one_of_each();
    pc.on("recycle ", |pc| {
        pc.out_closed.set(true);
        pc.err_closed.set(true);
    });

    let ran = delete(&pc, &[OLD, SETUP, "--permanently"], Some(&["yes"]));

    assert_eq!(ran.exit, 0);
    assert!(is_in_bin(&pc, OLD) && is_there(&pc, SETUP));
}

#[test]
fn whoever_answers_sees_the_lists_also_when_the_output_goes_elsewhere() {
    let pc = one_of_each();
    let answers = ["yes", "no", "no"];

    let ran = delete_seen(&pc, &[OLD, SETUP, "--permanently"], Some(&answers), false);

    assert_eq!(ran.exit, 0);
    for heading in [
        "To the Recycle Bin:",
        "In the Recycle Bin now:",
        "Not taken by the Recycle Bin:",
    ] {
        assert!(
            ran.out.contains(heading) && ran.err.contains(heading),
            "{heading}"
        );
    }
}

// JSON.

#[test]
fn json_is_one_object_with_everything_in_it() {
    let mut pc = Pc::new(|disk| {
        two_drives(disk);
        disk.file(r"C:\dl\app\app.exe", 7);
    });
    pc.no_bin.insert(SETUP.to_owned(), NoBin::TooLarge);
    pc.places
        .borrow_mut()
        .push((r"C:\dl\app".to_owned(), PlaceKind::Program));
    let line = [
        OLD,
        r"C:\dl\old\a.bin",
        SETUP,
        FILM,
        r"C:\dl\app",
        r"C:\dl\typo",
        "--json",
    ];

    let ran = delete(&pc, &line, Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    let list = pc.place_of("err To the Recycle Bin:").unwrap();
    assert!(list < pc.place_of("ask ").unwrap());
    let item = |path: &str, size: u64, files: u64, outcome: &str| {
        json!({
            "path": path, "action": "recycle", "size": size, "files": files, "warnings": [],
            "outcome": outcome, "reason": null, "detail": null,
        })
    };
    let mut aside = item(SETUP, 2 << 20, 1, "set_aside");
    aside["reason"] = json!("too_large");
    aside["detail"] = json!("not moved: it is too large for the Recycle Bin");
    assert_eq!(
        ran.json(),
        json!({
            "format": 1,
            "command": "delete",
            "dry_run": false,
            "items": [
                item(OLD, 4 << 20, 2, "in_bin"),
                aside,
                item(FILM, 8 << 20, 1, "in_bin"),
            ],
            "included": [{ "path": r"C:\dl\old\a.bin", "inside": OLD }],
            "shared": [],
            "refused": [{
                "path": r"C:\dl\app",
                "reason": "protected",
                "detail": "it is, or is inside, an installed program, which its uninstaller removes",
            }],
            "missing": [r"C:\dl\typo"],
            "sums": { "to_bin": 14 << 20, "in_bin": 12 << 20, "freed": 0 },
            "stopped": null,
        })
    );
}

#[test]
fn json_of_a_dry_run_has_no_outcome() {
    let pc = Pc::new(downloads);

    let ran = delete(&pc, &[OLD, "--dry-run", "--json"], None);

    assert_eq!(ran.exit, 0);
    let report = ran.json();
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["items"][0]["path"], OLD);
    assert!(report["items"][0]["outcome"].is_null());
    assert_eq!(ran.err, "");
}

#[test]
fn json_tells_that_yes_was_not_enough() {
    let pc = Pc::new(downloads);

    let ran = delete(&pc, &[OLD, r"C:\dl\typo", "--yes", "--json"], None);

    assert_eq!(ran.exit, 1);
    assert_eq!(ran.json()["stopped"], "not_confirmed");
    untouched(&pc);
}
