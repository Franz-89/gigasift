//! What a disk cannot do is told before it is asked about: exFAT keeps no time of the last
//! change and gives no lasting ids, and a network volume takes no zip.

use super::*;
use gigasift_win::act::NoArchive;

/// The same on two drives, and a file.
fn two_drives(disk: &mut Disk) {
    disk.file(r"C:\dl\old\a.bin", 4 << 20);
    disk.file(r"C:\dl\setup.exe", 2 << 20);
    disk.file(r"D:\dl\old\a.bin", 2 << 20);
}

const C_OLD: &str = r"C:\dl\old";
const D_OLD: &str = r"D:\dl\old";
const C: &str = r"C:\";

fn zip(pc: &Pc, line: &[&str], answers: Option<&[&'static str]>) -> Ran {
    run_command(pc, "zip", line, answers, true)
}

/// A PC of which drive C: finds nothing again in its Bin.
fn without_finding() -> Pc {
    let mut pc = Pc::new(two_drives);
    pc.no_finding.insert(C.to_owned());
    pc
}

#[test]
fn a_disk_that_takes_no_zip_is_refused_in_the_list_before_anything_is_read() {
    for (why, name, text) in [
        (
            NoArchive::NoChangeTime,
            "zip_no_change_time",
            "this disk keeps no time of the last change",
        ),
        (NoArchive::Network, "zip_network_volume", "network volume"),
    ] {
        let mut pc = Pc::new(two_drives);
        pc.no_zips.insert(C.to_owned(), why);

        let ran = zip(&pc, &[C_OLD], Some(&[]));

        assert_eq!(ran.exit, 1, "{}{}", ran.out, ran.err);
        assert!(ran.out.contains("  C:\\dl\\old\n      "), "{}", ran.out);
        assert!(ran.out.contains(text), "{}", ran.out);
        assert_eq!(pc.events("estimate "), [""; 0]);
        untouched(&pc);

        // The screen of a PC keeps what was on it.
        let mut pc = Pc::new(two_drives);
        pc.no_zips.insert(C.to_owned(), why);
        let json = zip(&pc, &[C_OLD, "--yes", "--json"], None).json();
        assert_eq!(json["refused"][0]["reason"], name);
    }
}

#[test]
fn what_is_on_another_drive_is_zipped_all_the_same() {
    let mut pc = Pc::new(two_drives);
    pc.no_zips.insert(C.to_owned(), NoArchive::NoChangeTime);

    let ran = zip(&pc, &[C_OLD, D_OLD], Some(&["yes"]));

    assert_eq!(ran.exit, 3, "{}{}", ran.out, ran.err);
    assert!(is_there(&pc, C_OLD) && is_in_bin(&pc, D_OLD));
    assert_eq!(pc.events("estimate "), [D_OLD]);
}

#[test]
fn what_cannot_be_found_in_the_bin_again_is_not_asked_about() {
    let pc = without_finding();

    let ran = delete(&pc, &[C_OLD, "--permanently"], Some(&["yes"]));

    assert_eq!(ran.exit, 3, "{}{}", ran.out, ran.err);
    assert_eq!(pc.events("ask ").len(), 1);
    assert!(is_in_bin(&pc, C_OLD));
    let parts: Vec<&str> = ran.out.split("In the Recycle Bin now:").collect();
    // Told with the list already, and again with the results.
    assert!(
        parts[0].contains("cannot be found there again"),
        "{}",
        ran.out
    );
    let kept = "Stays in the Recycle Bin, as nothing of this disk can be found there again to \
                delete it. Emptying the Recycle Bin frees it:\n  C:\\dl\\old\n";
    assert!(parts[1].contains(kept), "{}", ran.out);
    assert!(ran.out.contains("Freed: nothing"), "{}", ran.out);
}

#[test]
fn json_tells_of_what_stays_in_the_bin_and_why() {
    let pc = without_finding();

    let ran = delete(&pc, &[C_OLD, "--permanently", "--json"], Some(&["yes"]));

    let item = &ran.json()["items"][0];
    assert_eq!(item["outcome"], "in_bin");
    assert_eq!(item["reason"], "not_found_in_bin");
    assert_eq!(item["action"], "delete_from_bin");
}

#[test]
fn what_the_bin_did_not_take_is_still_offered() {
    let mut pc = without_finding();
    pc.no_bin
        .insert(r"C:\dl\setup.exe".to_owned(), NoBin::TooLarge);

    let line = [C_OLD, r"C:\dl\setup.exe", "--permanently"];
    let ran = delete(&pc, &line, Some(&["yes", "delete forever"]));

    assert!(ran.out.contains("Stays in the Recycle Bin"), "{}", ran.out);
    assert!(!is_there(&pc, r"C:\dl\setup.exe"), "{}", ran.out);
    assert!(is_in_bin(&pc, C_OLD));
    assert!(pc.events("ask ")[1].starts_with("Delete for good"));
}

#[test]
fn only_what_can_be_found_again_is_asked_about() {
    let pc = without_finding();

    let line = [C_OLD, D_OLD, "--permanently"];
    let ran = delete(&pc, &line, Some(&["yes", "delete forever"]));

    assert_eq!(ran.exit, 3, "{}{}", ran.out, ran.err);
    let question = pc.events("ask ").pop().unwrap();
    assert!(question.contains("2.0 MiB"), "{question}");
    assert!(is_in_bin(&pc, C_OLD) && !is_in_bin(&pc, D_OLD));
}

#[test]
fn a_run_without_permanently_says_nothing_of_it() {
    let pc = without_finding();

    let ran = delete(&pc, &[C_OLD], Some(&["yes"]));

    assert_eq!(ran.exit, 0, "{}{}", ran.out, ran.err);
    assert!(!ran.out.contains("found there again"), "{}", ran.out);
}

#[test]
fn a_dry_run_exits_as_the_run_that_leaves_it_in_the_bin() {
    let pc = without_finding();

    let ran = delete(&pc, &[C_OLD, "--permanently", "--dry-run"], None);

    assert_eq!(ran.exit, 3, "{}{}", ran.out, ran.err);
    assert!(
        ran.out.contains("cannot be found there again"),
        "{}",
        ran.out
    );
    untouched(&pc);
}
