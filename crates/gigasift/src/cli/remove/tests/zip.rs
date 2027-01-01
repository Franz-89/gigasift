//! `gigasift zip`: the sequence of a removal, with the zip of each folder.

use super::*;

/// Runs `zip`, as [`delete`] does `delete`.
fn zip(pc: &Pc, line: &[&str], answers: Option<&[&'static str]>) -> Ran {
    run_command(pc, "zip", line, answers, true)
}

/// Two folders to zip, and a file that is none.
fn folders(disk: &mut Disk) {
    disk.file(r"C:\dl\old\a.bin", 3 << 20);
    disk.file(r"C:\dl\old\b.bin", 1 << 20);
    disk.file(r"C:\dl\photos\one.raw", 2 << 20);
    disk.file(r"C:\dl\setup.exe", 2 << 20);
}

const OLD: &str = r"C:\dl\old";
const PHOTOS: &str = r"C:\dl\photos";
const OLD_ZIP: &str = r"C:\dl\old.zip";
const PHOTOS_ZIP: &str = r"C:\dl\photos.zip";

#[test]
fn a_plain_zip_reads_like_this() {
    let pc = Pc::new(folders);

    let ran = zip(&pc, &[OLD, PHOTOS], Some(&["yes"]));

    assert_eq!(ran.exit, 0, "{}{}", ran.out, ran.err);
    assert_eq!(
        ran.out,
        r"To zip. Each folder goes to the Recycle Bin after its zip has been checked:
     4.0 MiB       2 files  C:\dl\old
                            zip: C:\dl\old.zip, about 2.0 MiB, saves about 2.0 MiB
     2.0 MiB        1 file  C:\dl\photos
                            zip: C:\dl\photos.zip, about 1.0 MiB, saves about 1.0 MiB

2 items, 6.0 MiB. About 3.0 MiB of zips will be written. The folders go to the Recycle Bin, so their space is free only once it is emptied.
A zip does not keep owners, permissions, or whether a file is read-only or hidden.

Zips written:
     2.0 MiB  C:\dl\old.zip
     1.0 MiB  C:\dl\photos.zip

In the Recycle Bin now:
     4.0 MiB       2 files  C:\dl\old
     2.0 MiB        1 file  C:\dl\photos

In the Recycle Bin: 6.0 MiB, not free until it is emptied
Freed: nothing
"
    );
    assert!(is_in_bin(&pc, OLD) && is_in_bin(&pc, PHOTOS));
    assert!(is_there(&pc, OLD_ZIP) && is_there(&pc, PHOTOS_ZIP));
    let steps = [
        "estimate ",
        "out To zip",
        "ask Zip these",
        "answer yes",
        "operate ",
    ];
    let places = steps.map(|step| pc.place_of(step).unwrap());
    assert!(places.is_sorted(), "{places:?}");
}

#[test]
fn what_is_not_fit_for_a_zip_is_refused_in_the_list_with_the_reason() {
    let file = r"C:\dl\setup.exe";
    let build = || {
        let mut pc = Pc::new(folders);
        pc.unfit.insert(PHOTOS.to_owned());
        pc
    };
    let pc = build();

    let ran = zip(&pc, &[OLD, PHOTOS, file], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    let list = ran.out.split("Zips written").next().unwrap();
    let file_refused = "  C:\\dl\\setup.exe\n      only a folder can be zipped\n";
    assert!(list.contains(file_refused), "{list}");
    let folder_refused = "  C:\\dl\\photos\n      a zip cannot keep";
    assert!(list.contains(folder_refused), "{list}");
    assert!(list.contains("1 item, 4.0 MiB."), "{list}");
    assert!(is_in_bin(&pc, OLD) && is_there(&pc, PHOTOS) && is_there(&pc, file));
    assert!(!is_there(&pc, PHOTOS_ZIP));

    let pc = build();
    let ran = zip(&pc, &[OLD, PHOTOS, "--yes"], Some(&[]));
    assert_eq!(ran.exit, 1);
    untouched(&pc);
}

#[test]
fn a_folder_whose_zip_cannot_be_estimated_is_still_offered() {
    let mut pc = Pc::new(folders);
    pc.untold.insert(PHOTOS.to_owned());

    let ran = zip(&pc, &[OLD, PHOTOS, "--yes"], None);

    assert_eq!(ran.exit, 0, "{}{}", ran.out, ran.err);
    let told = "zip: C:\\dl\\photos.zip, its size cannot be told beforehand: another program";
    assert!(ran.out.contains(told), "{}", ran.out);
    let sum =
        "About 2.0 MiB of zips will be written, not counting those whose size cannot be told.";
    assert!(ran.out.contains(sum), "{}", ran.out);
    assert!(is_in_bin(&pc, PHOTOS) && is_there(&pc, PHOTOS_ZIP));
}

#[test]
fn a_zip_that_is_there_already_is_told_before_the_question() {
    let pc = Pc::new(|disk| {
        folders(disk);
        disk.file(r"C:\dl\OLD.ZIP", 9);
    });

    let ran = zip(&pc, &[OLD, PHOTOS], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    let list = ran.out.split("Zips written").next().unwrap();
    let refused = "  C:\\dl\\old\n      a file is already there with the name of the zip, move it \
                   first: C:\\dl\\old.zip\n";
    assert!(list.contains(refused), "{list}");
    assert_eq!(pc.events("estimate "), [PHOTOS]);
    assert!(is_there(&pc, OLD) && is_in_bin(&pc, PHOTOS));
}

#[test]
fn a_zip_cannot_take_the_name_of_another_requested_folder() {
    let other = r"C:\dl\OLD.ZIP";
    let pc = Pc::new(|disk| {
        folders(disk);
        disk.file(r"C:\dl\OLD.ZIP\one.raw", 2 << 20);
    });

    let ran = zip(&pc, &[OLD, other, "--dry-run", "--json"], None);

    assert_eq!(ran.exit, 3);
    assert_eq!(pc.events("estimate "), [other]);
    let json = ran.json();
    assert_eq!(json["refused"].as_array().unwrap().len(), 1);
    assert_eq!(json["refused"][0]["reason"], "zip_exists");
    assert_eq!(json["items"][0]["zip_to"], format!("{other}.zip"));
    untouched(&pc);
}

/// The zips are written while the folders still lie in the Bin, and Gigasift keeps some room free.
#[test]
fn too_little_space_is_told_before_the_question() {
    let build = || {
        let mut pc = Pc::new(folders);
        pc.free_space = Some(1 << 20);
        pc
    };
    let pc = build();

    let ran = zip(&pc, &[OLD, PHOTOS], Some(&["no"]));

    assert_eq!(ran.exit, 4);
    let warning = "warning: C:\\ has 1.0 MiB free, and zipping needs about 515.1 MiB while the \
                   folders are still in the Recycle Bin\n";
    assert!(ran.out.contains(warning), "{}", ran.out);
    untouched(&pc);

    let pc = build();
    let ran = zip(&pc, &[OLD, "--yes"], Some(&[]));
    assert_eq!(ran.exit, 4);
    assert!(ran.err.contains("has 1.0 MiB free"), "{}", ran.err);
    untouched(&pc);
}

#[test]
fn ctrl_c_while_estimating_does_nothing() {
    let pc = Pc::new(folders);
    pc.on("estimate ", Pc::press);

    let ran = zip(&pc, &[OLD, PHOTOS], Some(&[]));

    assert_eq!(ran.exit, 4);
    assert_eq!(ran.err, "Cancelled, nothing was done.\n");
    assert_eq!(pc.events("estimate "), [OLD]);
    assert_eq!(pc.events("ask "), [""; 0]);
    untouched(&pc);
}

#[test]
fn a_zip_is_named_also_when_the_folder_did_not_go() {
    let mut pc = Pc::new(folders);
    pc.late_no_bin.insert(OLD.to_owned(), NoBin::TooLarge);

    let ran = zip(&pc, &[OLD, PHOTOS], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    let zips = r#"Zips written:
     2.0 MiB  C:\dl\old.zip
                            the folder stays where it is: both are there now
                            to remove the folder: gigasift delete "C:\dl\old"
     1.0 MiB  C:\dl\photos.zip
"#;
    assert!(ran.out.contains(zips), "{}", ran.out);
    assert!(is_there(&pc, OLD) && is_there(&pc, OLD_ZIP));
}

#[test]
fn nothing_is_said_of_a_folder_that_may_not_be_where_it_was() {
    let pc = Pc::new(folders);
    let failed = Wrong::Other("the Bin would not have it".to_owned());
    pc.fails.borrow_mut().insert(OLD.to_owned(), failed);

    let ran = zip(&pc, &[OLD], Some(&["yes"]));

    assert!(
        ran.out.contains("2.0 MiB  C:\\dl\\old.zip\n"),
        "{}",
        ran.out
    );
    assert!(!ran.out.contains("both are there"), "{}", ran.out);
    assert!(!ran.out.contains("gigasift delete"), "{}", ran.out);
}

/// The zip is something done, though the folder did not go.
#[test]
fn a_zip_written_of_a_folder_that_stayed_is_partly_done() {
    let pc = Pc::new(folders);
    let failed = Wrong::Other("no".to_owned());
    pc.fails.borrow_mut().insert(OLD.to_owned(), failed);
    assert_eq!(zip(&pc, &[OLD], Some(&["yes"])).exit, 3);

    let mut pc = Pc::new(folders);
    pc.late_no_bin.insert(OLD.to_owned(), NoBin::TooLarge);
    assert_eq!(zip(&pc, &[OLD], Some(&["yes"])).exit, 3);
}

#[test]
fn ctrl_c_is_told_when_it_leaves_an_unfinished_zip() {
    let mut pc = Pc::new(folders);
    pc.unfinished.insert(OLD.to_owned());
    pc.on("unfinished ", Pc::press);

    let ran = zip(&pc, &[OLD, "--permanently"], Some(&["yes"]));

    assert_eq!(ran.exit, 4, "{}{}", ran.out, ran.err);
    assert!(ran.err.contains("Cancelled."), "{}", ran.err);
    assert!(ran.out.contains("an unfinished zip is left"), "{}", ran.out);
}

#[test]
fn ctrl_c_after_one_folder_went_asks_nothing_more() {
    let mut pc = Pc::new(folders);
    pc.unfinished.insert(PHOTOS.to_owned());
    pc.on("unfinished ", Pc::press);

    let ran = zip(&pc, &[OLD, PHOTOS, "--permanently"], Some(&["yes"]));

    assert_eq!(ran.exit, 4, "{}{}", ran.out, ran.err);
    assert_eq!(pc.events("ask ").len(), 1);
    assert!(is_in_bin(&pc, OLD));
}

/// What a zip saves is told against what the folder takes on the disk, not against what it holds.
#[test]
fn savings_are_told_against_the_space_the_folder_takes() {
    let pc = Pc::new(|disk| {
        disk.file(r"C:\dl\sparse\a.bin", 4 << 20);
        disk.allocated
            .insert(r"C:\dl\sparse\a.bin".to_owned(), 1 << 20);
        disk.file(r"C:\dl\same\a.bin", 4 << 20);
        disk.allocated
            .insert(r"C:\dl\same\a.bin".to_owned(), 2 << 20);
    });

    let ran = zip(&pc, &[r"C:\dl\sparse", r"C:\dl\same", "--dry-run"], None);

    let larger = "about 2.0 MiB, about 1.0 MiB larger than what the folder takes";
    assert!(ran.out.contains(larger), "{}", ran.out);
    let same = "same.zip, about 2.0 MiB, about as much as the folder takes";
    assert!(ran.out.contains(same), "{}", ran.out);
}

#[test]
fn without_any_estimate_the_room_is_that_of_the_content() {
    let mut pc = Pc::new(folders);
    pc.untold.insert(OLD.to_owned());
    pc.free_space = Some(1 << 20);

    let ran = zip(&pc, &[OLD], Some(&["no"]));

    assert!(!ran.out.contains("About 0 B"), "{}", ran.out);
    let sum = "1 item, 4.0 MiB. The size of the zips cannot be told beforehand.";
    assert!(ran.out.contains(sum), "{}", ran.out);
    let warning = "warning: C:\\ has 1.0 MiB free, and zipping needs about 516.2 MiB";
    assert!(ran.out.contains(warning), "{}", ran.out);
}

/// Drives can have the same number, as all shares have none.
#[test]
fn the_room_is_that_of_each_drive() {
    let mut pc = Pc::new(|disk| {
        disk.file(r"C:\dl\old\a.bin", 4 << 20);
        disk.file(r"D:\dl\old\a.bin", 4 << 20);
    });
    pc.free_on.insert(r"D:\".to_owned(), 1 << 20);

    let ran = zip(&pc, &[r"C:\dl\old", r"D:\dl\old", "--dry-run"], None);

    assert!(
        ran.out.contains("warning: D:\\ has 1.0 MiB free"),
        "{}",
        ran.out
    );
    assert!(!ran.out.contains("warning: C:\\"), "{}", ran.out);
}

#[test]
fn a_zip_is_spelled_as_it_was_announced() {
    let mut pc = Pc::new(folders);
    pc.verbatim_archive = true;

    let json = zip(&pc, &[OLD, "--yes", "--json"], None).json();

    assert_eq!(json["items"][0]["zip_to"], OLD_ZIP);
    assert_eq!(json["items"][0]["archive"], OLD_ZIP);
}

#[test]
fn a_zip_made_while_others_were_estimated_is_told_before_the_question() {
    let pc = Pc::new(folders);
    pc.on(r"estimate C:\dl\photos", |pc| {
        pc.disk.borrow_mut().file(OLD_ZIP, 9);
    });

    let ran = zip(&pc, &[OLD, PHOTOS], Some(&["yes"]));

    assert_eq!(ran.exit, 3);
    let list = ran.out.split("Zips written").next().unwrap();
    let refused = "  C:\\dl\\old\n      a file is already there with the name of the zip";
    assert!(list.contains(refused), "{list}");
    assert!(list.contains("1 item, 2.0 MiB."), "{list}");
    assert_eq!(pc.events("estimate "), [OLD, PHOTOS]);
    assert!(is_there(&pc, OLD) && is_in_bin(&pc, PHOTOS));
}

/// What was inside a folder that cannot be zipped is zipped on its own if it was named too.
#[test]
fn a_named_folder_inside_a_refused_one_is_zipped() {
    let inner = r"C:\dl\old\inner";
    let build = || {
        Pc::new(|disk| {
            disk.file(r"C:\dl\old\inner\a.bin", 2 << 20);
            disk.file(r"C:\dl\old\b.bin", 2 << 20);
        })
    };
    let taken = build();
    taken.disk.borrow_mut().file(OLD_ZIP, 9);
    let mut unfit = build();
    unfit.unfit.insert(OLD.to_owned());

    for pc in [taken, unfit] {
        let ran = zip(&pc, &[OLD, inner], Some(&["yes"]));

        assert_eq!(ran.exit, 3, "{}{}", ran.out, ran.err);
        let list = ran.out.split("Zips written").next().unwrap();
        assert!(list.contains(r"C:\dl\old\inner.zip"), "{list}");
        assert!(list.contains("1 item, 2.0 MiB."), "{list}");
        assert!(is_in_bin(&pc, inner) && is_there(&pc, OLD));
        assert!(is_there(&pc, r"C:\dl\old\b.bin"));
    }
}

#[test]
fn a_late_ctrl_c_names_the_zip_that_is_whole() {
    let pc = Pc::new(folders);
    pc.on("zipped ", Pc::press);

    let ran = zip(&pc, &[OLD, PHOTOS], Some(&["yes"]));

    assert_eq!(ran.exit, 4);
    let zips = "Zips written:\n     2.0 MiB  C:\\dl\\old.zip\n                            the folder stays";
    assert!(ran.out.contains(zips), "{}", ran.out);
    assert!(
        !ran.out.contains("photos.zip\n                            "),
        "{}",
        ran.out
    );
    assert!(ran.err.contains("Cancelled."), "{}", ran.err);
    assert!(is_there(&pc, OLD) && is_there(&pc, PHOTOS) && !is_there(&pc, PHOTOS_ZIP));
}

#[test]
fn an_unfinished_zip_that_is_left_is_named() {
    let mut pc = Pc::new(folders);
    pc.unfinished.insert(OLD.to_owned());

    let ran = zip(&pc, &[OLD], Some(&["yes"]));

    assert_eq!(ran.exit, 1);
    let left = r"an unfinished zip is left, delete it: C:\dl\old.zip.part";
    assert!(ran.out.contains(left), "{}", ran.out);
    assert!(!ran.out.contains("Zips written"), "{}", ran.out);
    assert!(is_there(&pc, OLD));
}

#[test]
fn permanently_frees_a_folder_whose_zip_is_then_the_only_copy() {
    let pc = Pc::new(folders);

    let ran = zip(
        &pc,
        &[OLD, "--permanently"],
        Some(&["yes", "delete forever"]),
    );

    assert_eq!(ran.exit, 0, "{}{}", ran.out, ran.err);
    let question = pc.events("ask ").pop().unwrap();
    assert!(
        question.contains("Each zip is then the only copy of its folder."),
        "{question}"
    );
    assert!(
        ran.out.contains("Deleted for good:\n     4.0 MiB"),
        "{}",
        ran.out
    );
    assert_eq!(ran.out.matches("Zips written:").count(), 1, "{}", ran.out);
    assert!(!is_there(&pc, OLD) && !is_in_bin(&pc, OLD) && is_there(&pc, OLD_ZIP));
}

#[test]
fn a_folder_stays_in_the_bin_if_its_zip_is_gone() {
    let pc = Pc::new(folders);
    pc.on(FREE_QUESTION, |pc| {
        pc.disk.borrow_mut().entries.remove(OLD_ZIP);
    });

    let ran = zip(
        &pc,
        &[OLD, "--permanently"],
        Some(&["yes", "delete forever"]),
    );

    assert_eq!(ran.exit, 3);
    let why = r"it stays in the Recycle Bin, as its zip C:\dl\old.zip is missing";
    assert!(ran.out.contains(why), "{}", ran.out);
    assert!(is_in_bin(&pc, OLD));
}

#[test]
fn what_the_zip_does_not_have_is_told_when_it_is_why_something_stays() {
    let mut pc = Pc::new(folders);
    pc.lacking.insert(OLD.to_owned());
    pc.partial.insert(OLD.to_owned(), 1);

    let ran = zip(
        &pc,
        &[OLD, "--permanently"],
        Some(&["yes", "delete forever"]),
    );

    assert_eq!(ran.exit, 3);
    let why = r"C:\dl\old got a link, which its zip does not have";
    assert!(ran.out.contains(why), "{}", ran.out);
}

/// A folder is zipped only to be kept, so what the Bin does not take is never offered for
/// deletion.
#[test]
fn a_folder_the_bin_does_not_take_is_not_asked_about_again() {
    let mut pc = Pc::new(folders);
    pc.no_bin.insert(OLD.to_owned(), NoBin::TooLarge);

    let ran = zip(&pc, &[OLD, "--permanently"], Some(&["yes"]));

    assert_eq!(ran.exit, 1);
    assert!(
        ran.out.contains("too large for the Recycle Bin"),
        "{}",
        ran.out
    );
    assert!(!ran.out.contains("--permanently"), "{}", ran.out);
    assert!(is_there(&pc, OLD) && !is_there(&pc, OLD_ZIP));
}

#[test]
fn a_dry_run_of_a_zip_only_lists() {
    let pc = Pc::new(folders);

    let ran = zip(&pc, &[OLD, "--dry-run", "--permanently"], Some(&[]));

    assert_eq!(ran.exit, 0);
    assert!(
        ran.out.contains("zip: C:\\dl\\old.zip, about 2.0 MiB"),
        "{}",
        ran.out
    );
    let later = "After the move Gigasift would ask whether to delete for good the folders";
    assert!(ran.out.contains(later), "{}", ran.out);
    untouched(&pc);
}

#[test]
fn json_of_a_zip_has_each_zip_and_its_size() {
    let pc = Pc::new(folders);
    let failed = Wrong::Other("no".to_owned());
    pc.fails.borrow_mut().insert(PHOTOS.to_owned(), failed);

    let ran = zip(&pc, &[OLD, PHOTOS, "--yes", "--json"], None);

    let json = ran.json();
    assert_eq!(json["command"], "zip");
    assert_eq!(json["short_of_space"], json!([]));
    let items = json["items"].as_array().unwrap();
    assert_eq!(items[0]["action"], "zip");
    assert_eq!(items[0]["zip_to"], OLD_ZIP);
    assert_eq!(items[0]["expected_size"], 2 << 20);
    assert_eq!(items[0]["archive"], OLD_ZIP);
    assert_eq!(items[0]["archive_size"], 2 << 20);
    assert_eq!(items[1]["outcome"], "failed");
    assert_eq!(items[1]["archive"], PHOTOS_ZIP);
    assert_eq!(json["sums"]["to_bin"], 6 << 20);
    assert_eq!(json["sums"]["in_bin"], 4 << 20);

    let pc = Pc::new(folders);
    let json = zip(&pc, &[OLD, "--dry-run", "--json"], None).json();
    assert_eq!(json["items"][0]["expected_size"], 2 << 20);
    assert_eq!(json["items"][0]["archive"], Value::Null);
    assert_eq!(json["items"][0]["archive_size"], Value::Null);
}

#[test]
fn json_of_a_delete_says_nothing_of_zips() {
    let pc = Pc::new(folders);

    let json = delete(&pc, &[OLD, "--yes", "--json"], None).json();

    assert!(json.get("short_of_space").is_none(), "{json}");
    assert!(json["items"][0].get("archive").is_none(), "{json}");
}

#[test]
fn zip_takes_the_options_of_delete() {
    let parsed = |line: &[&str]| parse(line.iter().map(OsString::from));

    let Ok(Command::Zip(args)) = parsed(&["zip", "a", "--dry-run", "--permanently", "--json"])
    else {
        panic!("not a zip");
    };
    assert!(args.dry_run && args.permanently && args.json && !args.yes);
    assert!(parsed(&["zip", "a", "--yes", "--permanently"]).is_err());
    assert_eq!(parsed(&["zip"]).err().unwrap(), "nothing to zip");
}

/// Runs `zip` of the folder `OLD`, which is left beside its zip, and gives what is said of that.
fn left_beside(pc: &Pc) -> Ran {
    let ran = zip(pc, &[OLD], Some(&["yes"]));
    assert!(is_there(pc, OLD) && is_there(pc, OLD_ZIP));
    assert!(!ran.out.contains("gigasift delete"), "{}", ran.out);
    assert!(!ran.out.contains("both are there"), "{}", ran.out);
    ran
}

#[test]
fn no_command_removes_a_folder_that_changed_after_its_zip() {
    let pc = Pc::new(folders);
    pc.on("zipped ", |pc| {
        pc.disk.borrow_mut().file(r"C:\dl\old\new.txt", 9)
    });

    let ran = left_beside(&pc);

    let note = "it changed after the zip was made, do not rely on the zip";
    assert!(ran.out.contains(note), "{}", ran.out);
}

#[test]
fn no_command_removes_a_folder_whose_zip_failed_its_check() {
    let mut pc = Pc::new(folders);
    pc.zip_fails.insert(OLD.to_owned(), false);

    let ran = left_beside(&pc);

    let note = "do not rely on the zip, its check failed";
    assert!(ran.out.contains(note), "{}", ran.out);
}

#[test]
fn a_check_cut_short_by_ctrl_c_is_told_as_that() {
    let mut pc = Pc::new(folders);
    pc.zip_fails.insert(OLD.to_owned(), true);
    pc.on("zipped ", Pc::press);

    let ran = left_beside(&pc);

    assert_eq!(ran.exit, 4);
    let note = "the zip was not checked to the end, do not rely on it";
    assert!(ran.out.contains(note), "{}", ran.out);
    assert!(!ran.out.contains("no zip was made"), "{}", ran.out);
}

#[test]
fn a_ctrl_c_after_the_check_gives_no_command_either() {
    let pc = Pc::new(folders);
    pc.on("zipped ", Pc::press);

    let ran = left_beside(&pc);

    let note = "the zip was checked before Ctrl+C";
    assert!(ran.out.contains(note), "{}", ran.out);
}

/// What a program can go by: only a reason of the Bin beside an archive says that the zip was checked and
/// the folder stayed for the Bin alone.
#[test]
fn json_tells_a_checked_zip_from_one_not_to_be_relied_on() {
    let item = |pc: &Pc| zip(pc, &[OLD, "--yes", "--json"], None).json()["items"][0].clone();

    let mut checked = Pc::new(folders);
    checked.late_no_bin.insert(OLD.to_owned(), NoBin::TooLarge);
    let checked = item(&checked);
    let changed = Pc::new(folders);
    changed.on("zipped ", |pc| {
        pc.disk.borrow_mut().file(r"C:\dl\old\new.txt", 9)
    });
    let changed = item(&changed);
    let mut failed = Pc::new(folders);
    failed.zip_fails.insert(OLD.to_owned(), false);
    let failed = item(&failed);

    assert_eq!(checked["reason"], "too_large");
    assert_eq!(changed["reason"], "new_content");
    assert_eq!(failed["reason"], "zip_left");
    for item in [checked, changed, failed] {
        assert_eq!(item["archive"], OLD_ZIP);
    }
}
