//! How a run ends: the exit code and `stopped` say the same, and nothing is said of a Bin or of a
//! name that could not be so.

use super::*;

const C: &str = r"C:\";

fn without_a_bin() -> Pc {
    let mut pc = Pc::new(downloads);
    pc.no_bins.insert(C.to_owned());
    pc.no_finding.insert(C.to_owned());
    pc
}

#[test]
fn a_drive_without_a_bin_is_not_told_to_keep_anything_in_it() {
    let pc = without_a_bin();

    let ran = delete(&pc, &[OLD, "--permanently", "--dry-run"], None);

    assert_eq!(ran.exit, 0, "{}{}", ran.out, ran.err);
    assert!(
        !ran.out.contains("cannot be found there again"),
        "{}",
        ran.out
    );
    untouched(&pc);

    let pc = without_a_bin();
    let ran = delete(
        &pc,
        &[OLD, "--permanently"],
        Some(&["yes", "delete forever"]),
    );
    assert_eq!(ran.exit, 0, "{}{}", ran.out, ran.err);
    assert!(
        !ran.out.contains("cannot be found there again"),
        "{}",
        ran.out
    );
}

#[test]
fn nothing_done_at_the_last_question_is_not_confirmed() {
    let pc = without_a_bin();

    let ran = delete(&pc, &[OLD, "--permanently", "--json"], Some(&["yes", "no"]));

    assert_eq!(ran.exit, 4, "{}{}", ran.out, ran.err);
    assert_eq!(ran.json()["stopped"], "not_confirmed");
}

#[test]
fn a_run_that_could_not_ask_says_so() {
    let pc = Pc::new(downloads);
    let ran = delete(&pc, &[OLD, "--json"], None);
    assert_eq!(ran.exit, 4);
    assert_eq!(ran.json()["stopped"], "not_asked");

    let pc = Pc::new(downloads);
    pc.question_fails.set(true);
    let ran = delete(&pc, &[OLD, "--json"], Some(&[]));
    assert_eq!(ran.exit, 4);
    assert_eq!(ran.json()["stopped"], "not_asked");
}

#[test]
fn a_dry_run_that_yes_would_stop_is_not_confirmed() {
    let pc = Pc::new(downloads);
    pc.places
        .borrow_mut()
        .push((OLD.to_owned(), PlaceKind::Synced));

    let ran = delete(&pc, &[OLD, "--yes", "--dry-run", "--json"], None);

    assert_eq!(ran.exit, 4, "{}{}", ran.out, ran.err);
    assert_eq!(ran.json()["stopped"], "not_confirmed");
}

#[test]
fn what_nobody_could_be_asked_about_is_told_in_stopped() {
    // The question about what is in the Bin.
    let pc = Pc::new(downloads);
    pc.on("recycle ", |pc| pc.question_fails.set(true));
    let ran = delete(&pc, &[OLD, "--permanently", "--json"], Some(&["yes"]));
    assert_eq!(ran.exit, 3, "{}{}", ran.out, ran.err);
    assert_eq!(ran.json()["stopped"], "not_asked");
    assert!(ran.err.contains("could not ask"), "{}", ran.err);

    // The list before it.
    let pc = Pc::new(downloads);
    pc.on("recycle ", |pc| pc.err_closed.set(true));
    let ran = delete(&pc, &[OLD, "--permanently", "--json"], Some(&["yes"]));
    assert_eq!(ran.exit, 3, "{}{}", ran.out, ran.err);
    assert_eq!(ran.json()["stopped"], "list_not_shown");

    // That about what the Bin did not take, with nothing moved.
    let pc = without_a_bin();
    pc.on("scan ", |pc| {
        pc.on("scan ", |pc| pc.question_fails.set(true));
    });
    let ran = delete(&pc, &[OLD, "--permanently", "--json"], Some(&["yes"]));
    assert_eq!(ran.exit, 1, "{}{}", ran.out, ran.err);
    assert_eq!(ran.json()["stopped"], "not_asked");
}

#[test]
fn a_name_that_cannot_be_opened_is_refused_in_the_list() {
    let pc = Pc::new(|disk| {
        downloads(disk);
        disk.file(r"C:\dl\notes.", 9);
    });

    let ran = delete(&pc, &[OLD, r"C:\dl\notes.", "--dry-run"], None);

    assert_eq!(ran.exit, 3, "{}{}", ran.out, ran.err);
    let told = "  \\\\?\\C:\\dl\\notes.\n      Gigasift does not remove or zip it: a name in its path ends in a dot or a space, which most of Windows drops and so finds another file\n";
    assert!(ran.out.contains(told), "{}", ran.out);
    assert!(ran.out.contains("1 item, 4.0 MiB"), "{}", ran.out);
}

#[test]
fn an_output_that_is_closed_does_not_change_how_a_dry_run_ends() {
    for line in [&["--dry-run"][..], &["--dry-run", "--json"]] {
        let pc = Pc::new(downloads);
        pc.out_closed.set(true);
        let mut all = vec![r"C:\dl\missing"];
        all.extend(line);

        let ran = delete(&pc, &all, None);

        assert_eq!(ran.exit, 1, "{}{}", ran.out, ran.err);
    }
}

#[test]
fn what_cannot_be_freed_does_not_make_the_rest_uncertain() {
    let mut pc = Pc::new(|disk| {
        disk.file(r"C:\a.bin", 1 << 20);
        disk.file(r"D:\b.bin", 1 << 20);
    });
    // Only what the index of the volume scanned is known to have no further names.
    pc.elevated = true;
    pc.no_index_of = Some(r"D:\");
    pc.no_finding.insert(r"D:\".to_owned());

    let ran = delete(
        &pc,
        &[r"C:\a.bin", r"D:\b.bin", "--permanently"],
        Some(&["yes", "delete forever"]),
    );

    let asked = pc.events(FREE_QUESTION);
    assert!(
        asked[0].contains("It frees about 1.0 MiB"),
        "{asked:?}{}",
        ran.out
    );
}

#[test]
fn a_run_without_a_terminal_advises_yes_only_where_it_would_help() {
    let pc = Pc::new(downloads);
    let ran = delete(&pc, &[OLD, r"C:\dl\missing"], None);

    assert!(ran.err.contains("no terminal"), "{}", ran.err);
    assert!(!ran.err.contains("--yes"), "{}", ran.err);
}

/// A scan of the whole volume and one of the folder around the item must not answer differently.
#[test]
fn nothing_in_a_folder_that_cannot_be_opened_by_its_name_is_acted_on() {
    for elevated in [false, true] {
        let mut pc = Pc::new(|disk| disk.file(r"C:\dl\old.\a.bin", 1 << 20));
        pc.elevated = elevated;

        let ran = delete(&pc, &[r"C:\dl\old.\a.bin", "--dry-run", "--json"], None);

        let refused = &ran.json()["refused"][0];
        assert_eq!(
            refused["reason"], "unopenable_name",
            "{}{}",
            ran.out, ran.err
        );
        untouched(&pc);
    }
}
