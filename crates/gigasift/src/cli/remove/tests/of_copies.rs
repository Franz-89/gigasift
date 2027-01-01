//! `duplicates --delete`, from the groups that a search found on the PC in memory.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::{Options, Source, Stamp, find};

use super::*;
use crate::cli::remove::scanned::Area;

/// Files of one size have one content.
struct Content<'a>(&'a Tree);

impl Source for Content<'_> {
    type File = Cursor<Vec<u8>>;

    fn open(&self, node: NodeId) -> io::Result<Self::File> {
        let size = self.0.totals(node).logical;
        Ok(Cursor::new(vec![7; usize::try_from(size).unwrap()]))
    }

    fn stamp(&self, file: &Self::File) -> io::Result<Stamp> {
        Ok(Stamp {
            size: file.get_ref().len() as u64,
            modified: 1,
            changed: 0,
        })
    }

    fn modified(&self, stamp: &Stamp) -> i64 {
        stamp.modified
    }

    fn lasting_id(&self, _: u64) -> bool {
        true
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        let children = self.0.children(node);
        Ok(children.map(|child| self.0.name(child).to_vec()).collect())
    }

    fn has_extra_data(&self, _: NodeId) -> io::Result<bool> {
        Ok(false)
    }
}

/// `gigasift duplicates C:\dl --delete`, followed by `line`.
pub(super) fn duplicates(pc: &Pc, line: &[&str], answers: &[&'static str]) -> Ran {
    let folder = Target::Folder(PathBuf::from(r"C:\dl"));
    duplicates_of(pc, folder, line, answers)
}

/// As [`duplicates`], of what `target` names.
fn duplicates_of(pc: &Pc, target: Target, line: &[&str], answers: &[&'static str]) -> Ran {
    let line = ["duplicates", r"C:\dl", "--delete"].iter().chain(line);
    let Ok(Command::Duplicates(args)) = parse(line.map(OsString::from)) else {
        panic!("a wrong command line");
    };
    let removal = args.delete.expect("--delete");
    let mut person = Person {
        pc,
        answers: Some(answers.iter().copied().collect()),
    };
    let engine = pc;
    let mut desk = Desk {
        talk: &mut person,
        out: Screen { pc, name: "out" },
        err: Screen { pc, name: "err" },
        out_is_seen: true,
        json: removal.json,
        progress: &|| pc.interrupts.progress(),
    };
    let area = Area::of(target);
    let Ok(scanned) = scan(&engine, &mut desk, area) else {
        panic!("no scan");
    };
    let options = Options {
        min_size: 1,
        ..Options::default()
    };
    let source = Content(scanned.tree());
    let search = find(scanned.tree(), &source, &options, &[], &Progress::default());
    let search = search.unwrap();
    let result = copies::delete(&removal, &engine, &mut desk, scanned, &search, args.top);
    let left = person.answers.map_or(0, |answers| answers.len());
    assert_eq!(left, 0, "answers that nobody asked for");
    all_was_asked(pc);
    let exit = match result {
        Ok(exit) => exit as u8,
        Err(_) => 99,
    };
    Ran {
        exit,
        out: pc.events("out ").concat(),
        err: pc.events("err ").concat(),
    }
}

const WHICH: &str = "ask Which copy stays?";

/// Two pairs, the one that gives back more shown first, and a file with no copy.
pub(super) fn pairs(disk: &mut Disk) {
    disk.file(r"C:\dl\big.iso", 3 << 20);
    disk.file(r"C:\dl\big copy.iso", 3 << 20);
    disk.file(r"C:\dl\song.mp3", 1 << 20);
    disk.file(r"C:\dl\song2.mp3", 1 << 20);
    disk.file(r"C:\dl\alone.txt", 5);
}

const BIG: &str = r"C:\dl\big.iso";
const BIG_COPY: &str = r"C:\dl\big copy.iso";
const SONG: &str = r"C:\dl\song.mp3";
const SONG2: &str = r"C:\dl\song2.mp3";

#[test]
fn a_run_reads_like_this() {
    let pc = Pc::new(pairs);

    let ran = duplicates(&pc, &[], &["", "2", "yes"]);

    assert_eq!(ran.exit, 0, "{}", ran.err);
    assert_eq!(
        ran.out,
        r"1. 2 files of 3.0 MiB each, at most 3.0 MiB recoverable
  1  C:\dl\big.iso  (proposed to stay: it lies in the fewest folders, or has the shortest name, or comes first by name)
  2  C:\dl\big copy.iso

2. 2 files of 1.0 MiB each, at most 1.0 MiB recoverable
  1  C:\dl\song.mp3  (proposed to stay: it lies in the fewest folders, or has the shortest name, or comes first by name)
  2  C:\dl\song2.mp3

To the Recycle Bin:
     1.0 MiB        1 file  C:\dl\song.mp3

1 item, 1.0 MiB to the Recycle Bin. This frees no space until the Recycle Bin is emptied.

In the Recycle Bin now:
     1.0 MiB        1 file  C:\dl\song.mp3

In the Recycle Bin: 1.0 MiB, not free until it is emptied
Freed: nothing
"
    );
    assert_eq!(pc.events(WHICH).len(), 2);
    assert!(is_in_bin(&pc, SONG) && is_there(&pc, SONG2));
    assert!(is_there(&pc, BIG) && is_there(&pc, BIG_COPY));
    // The one that was skipped is passed on too.
    assert_eq!(pc.events("groups "), ["2"]);
    assert_eq!(pc.events("scan ").len(), 1);
}

#[test]
fn the_number_decides_and_not_what_was_proposed() {
    let pc = Pc::new(pairs);

    let ran = duplicates(&pc, &[], &["1", "", "yes"]);

    assert_eq!(ran.exit, 0);
    assert!(is_there(&pc, BIG) && is_in_bin(&pc, BIG_COPY));
}

#[test]
fn a_number_that_is_not_listed_asks_again() {
    let pc = Pc::new(pairs);

    let ran = duplicates(&pc, &[], &["0", "3", "yes", "2", "q", "yes"]);

    assert_eq!(ran.exit, 0);
    assert_eq!(pc.events(WHICH).len(), 5);
    assert!(is_in_bin(&pc, BIG) && is_there(&pc, BIG_COPY));
    // `q` ended the choice: what was chosen before it went on to the list.
    assert!(is_there(&pc, SONG) && is_there(&pc, SONG2));
}

#[test]
fn nothing_chosen_is_told_and_nothing_is_begun() {
    for answers in [&["", ""][..], &["q"]] {
        let pc = Pc::new(pairs);

        let ran = duplicates(&pc, &[], answers);

        assert_eq!(ran.exit, 0);
        assert!(ran.err.contains("Nothing was chosen"), "{}", ran.err);
        untouched(&pc);
        assert_eq!(pc.events("ask Move"), [""; 0]);
    }
}

/// Two folders alike, and one more copy of a file of theirs.
fn nested(one: u64, two: u64) -> impl FnOnce(&mut Disk) {
    move |disk| {
        disk.file(r"C:\dl\x\one.bin", one);
        disk.file(r"C:\dl\x\two.bin", two);
        disk.file(r"C:\dl\y\one.bin", one);
        disk.file(r"C:\dl\y\two.bin", two);
        disk.file(r"C:\dl\extra.bin", one);
    }
}

#[test]
fn a_group_inside_a_chosen_folder_is_left_for_later() {
    let pc = Pc::new(nested(1 << 20, 3 << 20));

    let ran = duplicates(&pc, &[], &["1", "yes"]);

    assert_eq!(ran.exit, 0, "{}", ran.err);
    assert_eq!(pc.events(WHICH).len(), 1);
    assert!(ran.err.contains("1 group "), "{}", ran.err);
    assert!(ran.err.contains("further run"), "{}", ran.err);
    assert!(is_in_bin(&pc, r"C:\dl\y") && is_there(&pc, r"C:\dl\extra.bin"));
}

/// The files can give back more than the folders that hold two of them, and come first.
#[test]
fn a_folder_around_a_chosen_file_is_left_for_later() {
    let pc = Pc::new(|disk| {
        nested(2 << 20, 1 << 20)(disk);
        disk.file(r"C:\dl\more.bin", 2 << 20);
        disk.file(r"C:\dl\most.bin", 2 << 20);
    });

    let ran = duplicates(&pc, &[], &["2", "yes"]);

    assert_eq!(ran.exit, 0, "{}", ran.err);
    assert_eq!(pc.events(WHICH).len(), 1);
    assert!(ran.err.contains("further run"), "{}", ran.err);
    assert!(is_in_bin(&pc, r"C:\dl\x\one.bin") && is_in_bin(&pc, r"C:\dl\more.bin"));
    assert!(is_there(&pc, r"C:\dl\extra.bin") && is_there(&pc, r"C:\dl\y\one.bin"));
}

#[test]
fn what_lies_in_a_skipped_folder_is_asked_about() {
    let pc = Pc::new(nested(1 << 20, 3 << 20));

    let ran = duplicates(&pc, &[], &["", "1", "yes"]);

    assert_eq!(ran.exit, 0, "{}", ran.err);
    assert_eq!(pc.events(WHICH).len(), 2);
    assert!(!ran.err.contains("further run"), "{}", ran.err);
}

#[test]
fn what_stays_if_the_kept_copy_changed_is_told() {
    let pc = Pc::new(pairs);
    pc.on(FIRST_QUESTION, |pc| {
        let mut disk = pc.disk.borrow_mut();
        disk.entries.get_mut(SONG2).unwrap().modified = 9;
    });

    let ran = duplicates(&pc, &[], &["", "2", "yes"]);

    assert_eq!(ran.exit, 1);
    assert!(is_there(&pc, SONG) && is_there(&pc, SONG2));
    let why = "the copy that was to stay is gone or changed";
    assert!(ran.out.contains(why), "{}", ran.out);
}

#[test]
fn a_group_that_would_lose_its_last_copy_is_left_out() {
    let mut pc = Pc::new(pairs);
    pc.loses = Some(SONG);

    let ran = duplicates(&pc, &[], &["1", "1", "yes"]);

    assert_eq!(ran.exit, 3, "{}", ran.err);
    assert!(is_in_bin(&pc, BIG_COPY));
    assert!(is_there(&pc, SONG) && is_there(&pc, SONG2));
    assert!(ran.out.contains("the last copy"), "{}", ran.out);
}

#[test]
fn a_protected_copy_is_not_on_offer() {
    let pc = Pc::new(|disk| {
        disk.file(r"C:\dl\big.iso", 3 << 20);
        disk.file(r"C:\dl\app\big.iso", 3 << 20);
    });
    let app = (r"C:\dl\app".to_owned(), PlaceKind::Program);
    pc.places.borrow_mut().push(app.clone());

    // It stays also if another one is to.
    let ran = duplicates(&pc, &[], &["1"]);

    assert_eq!(ran.exit, 0);
    let row = r"  2  C:\dl\app\big.iso  (stays: ";
    assert!(ran.out.contains(row), "{}", ran.out);
    untouched(&pc);

    let pc = Pc::new(|disk| {
        disk.file(r"C:\dl\big.iso", 3 << 20);
        disk.file(r"C:\dl\app\big.iso", 3 << 20);
    });
    pc.places.borrow_mut().push(app);

    let ran = duplicates(&pc, &[], &["2", "yes"]);

    assert_eq!(ran.exit, 0, "{}", ran.err);
    assert!(is_in_bin(&pc, BIG) && is_there(&pc, r"C:\dl\app\big.iso"));
}

#[test]
fn a_group_with_other_names_says_that_one_frees_nothing() {
    let pc = Pc::new(|disk| {
        disk.file(r"C:\dl\big.iso", 3 << 20);
        disk.file(r"C:\dl\other.iso", 3 << 20);
        disk.name(r"C:\dl\big.iso", r"C:\dl\link of big.iso");
    });

    duplicates(&pc, &[], &["q"]);

    let note = pc
        .log
        .borrow()
        .iter()
        .position(|e| e.contains("frees nothing"));
    assert!(note.expect("a note") < pc.place_of(WHICH).unwrap());

    let pc = Pc::new(pairs);
    let ran = duplicates(&pc, &[], &["q"]);
    assert!(!ran.out.contains("frees nothing"), "{}", ran.out);
}

#[test]
fn the_object_is_that_of_a_removal() {
    let pc = Pc::new(pairs);

    let ran = duplicates(&pc, &["--json"], &["1", "", "yes"]);

    assert_eq!(ran.exit, 0);
    let value = ran.json();
    assert_eq!(value["command"], "duplicates");
    assert_eq!(value["items"][0]["path"], BIG_COPY);
    assert_eq!(value["items"][0]["outcome"], "in_bin");
    assert_eq!(value["items"].as_array().unwrap().len(), 1);
    // The groups that are asked about are for the person.
    assert!(ran.err.contains("2  C:\\dl\\big copy.iso"), "{}", ran.err);

    let pc = Pc::new(pairs);
    let ran = duplicates(&pc, &["--json"], &["q"]);
    assert_eq!(ran.exit, 0);
    assert_eq!(ran.json()["items"], json!([]));
    assert_eq!(ran.json()["command"], "duplicates");
}

#[test]
fn a_dry_run_asks_for_the_choice_and_moves_nothing() {
    let pc = Pc::new(pairs);

    let ran = duplicates(&pc, &["--dry-run"], &["1", ""]);

    assert_eq!(ran.exit, 0);
    assert!(
        ran.out.contains("Dry run: nothing was done."),
        "{}",
        ran.out
    );
    untouched(&pc);
}

#[test]
fn ctrl_c_at_the_choice_ends_with_nothing_done() {
    let pc = Pc::new(pairs);
    pc.on("answer 1", Pc::press);

    let ran = duplicates(&pc, &[], &["1"]);

    assert_eq!(ran.exit, 4);
    assert!(
        ran.err.contains("Cancelled, nothing was done."),
        "{}",
        ran.err
    );
    untouched(&pc);
}

#[test]
fn a_question_that_reaches_nobody_ends_with_nothing_done() {
    let pc = Pc::new(pairs);
    pc.question_fails.set(true);

    let ran = duplicates(&pc, &[], &[]);

    assert_eq!(ran.exit, 4);
    untouched(&pc);
}

#[test]
fn only_the_shown_groups_are_asked_about() {
    let pc = Pc::new(pairs);

    let ran = duplicates(&pc, &["--top", "1"], &["1", "yes"]);

    assert_eq!(ran.exit, 0);
    assert_eq!(pc.events(WHICH).len(), 1);
    assert!(!ran.out.contains("song"), "{}", ran.out);
}

#[test]
fn without_duplicates_there_is_no_question() {
    let pc = Pc::new(|disk| disk.file(r"C:\dl\alone.txt", 5));

    let ran = duplicates(&pc, &[], &[]);

    assert_eq!(ran.exit, 0);
    assert!(ran.err.contains("no duplicates found"), "{}", ran.err);
    untouched(&pc);
}

#[test]
fn for_good_is_asked_after_the_move() {
    let pc = Pc::new(pairs);

    let ran = duplicates(&pc, &["--permanently"], &["1", "", "yes", "delete forever"]);

    assert_eq!(ran.exit, 0, "{}", ran.err);
    assert_eq!(pc.events("empty "), [BIG_COPY]);
}

/// Two copies that the Bin does not take.
fn twins() -> Pc {
    let mut pc = Pc::new(|disk| {
        disk.file(r"C:\dl\big.iso", 3 << 20);
        disk.file(r"C:\dl\big copy.iso", 3 << 20);
    });
    pc.no_bin.insert(BIG_COPY.to_owned(), NoBin::TooLarge);
    pc
}

#[test]
fn the_last_copy_is_not_offered_for_deletion_for_good() {
    let pc = twins();
    // Once the move is told, before anything is looked at again.
    pc.on("out \n", |pc| {
        let mut disk = pc.disk.borrow_mut();
        disk.entries.get_mut(BIG).unwrap().modified = 9;
    });

    let ran = duplicates(&pc, &["--permanently"], &["1", "yes"]);

    assert_eq!(ran.exit, 1, "{}{}", ran.out, ran.err);
    assert!(is_there(&pc, BIG_COPY) && pc.disk.borrow().gone.is_empty());
    let why = "the copy that was to stay changed, so this would be its last copy";
    assert!(ran.out.contains(why), "{}", ran.out);
    assert!(!ran.out.contains("deletes the last copy"), "{}", ran.out);
}

#[test]
fn a_copy_that_the_bin_did_not_take_is_offered_while_the_other_stays() {
    let pc = twins();

    let ran = duplicates(&pc, &["--permanently"], &["1", "yes", "delete forever"]);

    assert_eq!(ran.exit, 0, "{}{}", ran.out, ran.err);
    assert_eq!(pc.events("delete "), [BIG_COPY]);
    assert!(is_there(&pc, BIG));
}

/// Three pairs of folders that all hold one large file, each pair with a file of its own.
fn three_pairs(disk: &mut Disk) {
    for (pair, own) in [("a", 1 << 10), ("b", 2 << 10), ("c", 3 << 10)] {
        for copy in ["1", "2"] {
            disk.file(&format!(r"C:\dl\{pair}{copy}\data.bin"), 3 << 20);
            disk.file(&format!(r"C:\dl\{pair}{copy}\own.bin"), own);
        }
    }
}

/// The skipped group of the large file loses all the members it was shown with, as they go with
/// the folders chosen around them.
#[test]
fn a_skipped_group_that_goes_with_chosen_folders_leaves_every_content() {
    let pc = Pc::new(three_pairs);

    let ran = duplicates(&pc, &[], &["", "2", "2", "2", "yes"]);

    assert_eq!(ran.exit, 0, "{}{}", ran.out, ran.err);
    assert!(ran.out.starts_with("1. 3 files of"), "{}", ran.out);
    for folder in ["a1", "b1", "c1"] {
        assert!(is_in_bin(&pc, &format!(r"C:\dl\{folder}")), "{folder}");
    }
    for folder in ["a2", "b2", "c2"] {
        for file in ["data.bin", "own.bin"] {
            assert!(
                is_there(&pc, &format!(r"C:\dl\{folder}\{file}")),
                "{folder}"
            );
        }
    }
}

#[test]
fn the_space_is_said_to_be_at_most_unless_every_name_is_known() {
    let pc = Pc::new(pairs);
    let ran = duplicates(&pc, &[], &["q"]);
    assert!(
        ran.out.contains(", at most 3.0 MiB recoverable"),
        "{}",
        ran.out
    );

    let mut pc = Pc::new(pairs);
    pc.elevated = true;
    let volume = Engine::volume_of(&&pc, Path::new(r"C:\dl")).unwrap();

    let ran = duplicates_of(&pc, Target::Volume(volume), &[], &["q"]);
    assert!(ran.out.contains(", 3.0 MiB recoverable"), "{}", ran.out);
}

#[test]
fn a_copy_with_other_names_says_so_on_its_line() {
    let pc = Pc::new(|disk| {
        disk.file(r"C:\dl\big.iso", 3 << 20);
        disk.file(r"C:\dl\other.iso", 3 << 20);
        disk.name(r"C:\dl\big.iso", r"C:\dl\link of big.iso");
    });

    let ran = duplicates(&pc, &[], &["q"]);

    let mut rows = ran.out.lines().filter(|row| row.contains("frees nothing"));
    let row = rows.next().expect("a row");
    assert!(row.starts_with("  ") && row.contains("big"), "{row}");
    assert!(
        rows.next().is_none() && !row.contains("other.iso"),
        "{}",
        ran.out
    );
}

#[test]
fn copies_that_cannot_be_found_in_the_bin_again_are_not_asked_about() {
    let mut pc = Pc::new(|disk| {
        disk.file(r"C:\dl\a\one.bin", 1 << 20);
        disk.file(r"C:\dl\b\one.bin", 1 << 20);
    });
    pc.no_finding.insert(r"C:\".to_owned());

    let ran = duplicates(&pc, &["--permanently"], &["1", "yes"]);

    assert_eq!(ran.exit, 3, "{}{}", ran.out, ran.err);
    assert!(ran.out.contains("Stays in the Recycle Bin"), "{}", ran.out);
}

#[test]
fn with_no_group_listed_it_is_not_said_that_there_is_none() {
    let pc = Pc::new(pairs);

    let ran = duplicates(&pc, &["--top", "0"], &[]);

    assert_eq!(ran.exit, 0, "{}", ran.err);
    assert!(ran.err.contains("2 groups,"), "{}", ran.err);
    assert!(ran.err.contains("0 shown"), "{}", ran.err);
}

#[test]
fn a_group_from_which_nothing_can_go_puts_no_other_off() {
    let pc = Pc::new(|disk| {
        for folder in [r"C:\dl\set", r"C:\dl\app\set"] {
            disk.file(&format!(r"{folder}\a.bin"), 3 << 20);
            disk.file(&format!(r"{folder}\b.bin"), 2 << 20);
        }
        disk.file(r"C:\dl\other.bin", 3 << 20);
    });
    let app = (r"C:\dl\app".to_owned(), PlaceKind::Program);
    pc.places.borrow_mut().push(app);

    let ran = duplicates(&pc, &[], &["1", ""]);

    assert_eq!(pc.events(WHICH).len(), 2, "{}{}", ran.out, ran.err);
    assert!(!ran.err.contains("further run"), "{}", ran.err);
}

#[test]
fn a_choice_that_could_not_be_asked_says_so() {
    let pc = Pc::new(pairs);
    pc.question_fails.set(true);

    let ran = duplicates(&pc, &["--json"], &[]);

    assert_eq!(ran.exit, 4, "{}{}", ran.out, ran.err);
    assert_eq!(ran.json()["stopped"], "not_asked");
    untouched(&pc);
}

/// Three copies, of which the one by the shortest name cannot be opened by it.
fn a_copy_by_a_name_that_cannot_be_opened(disk: &mut Disk) {
    for name in ["a.", "bb.bin", "ccc.bin"] {
        disk.file(&format!(r"C:\dl\{name}"), 3 << 20);
    }
}

#[test]
fn a_copy_that_cannot_be_opened_by_its_name_is_shown_to_stay_before_the_choice() {
    let pc = Pc::new(a_copy_by_a_name_that_cannot_be_opened);

    let ran = duplicates(&pc, &[], &[""]);

    let row = ran.out.lines().chain(ran.err.lines());
    let row: Vec<_> = row.filter(|line| line.contains(r"\dl\a.")).collect();
    assert_eq!(row.len(), 1, "{}{}", ran.out, ran.err);
    assert!(row[0].contains("(stays: "), "{}", row[0]);
    assert!(row[0].contains("ends in a dot or a space"), "{}", row[0]);
    assert!(!row[0].contains("proposed to stay"), "{}", row[0]);
}

/// Nothing could be compared with it, so what was chosen beside it would all be refused.
#[test]
fn a_copy_that_cannot_be_opened_by_its_name_cannot_be_the_one_that_stays() {
    let pc = Pc::new(a_copy_by_a_name_that_cannot_be_opened);

    let ran = duplicates(&pc, &[], &["1", "2", "yes"]);

    assert_eq!(pc.events(WHICH).len(), 2, "{}{}", ran.out, ran.err);
    assert!(
        ran.err.contains("cannot be the copy that stays"),
        "{}",
        ran.err
    );
    assert_eq!(ran.exit, 0, "{}{}", ran.out, ran.err);
    assert!(is_there(&pc, r"C:\dl\a."));
    assert!(is_there(&pc, r"C:\dl\bb.bin"));
    assert!(!is_there(&pc, r"C:\dl\ccc.bin"));
}
