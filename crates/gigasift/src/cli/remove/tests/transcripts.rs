use super::*;

#[test]
fn removal_transcripts_match_before_and_after_extraction() {
    let answers = &["yes", "delete forever", "delete forever"];
    let permanent = delete(
        &one_of_each(),
        &[OLD, SETUP, "--permanently"],
        Some(answers),
    );
    let permanent_json = delete(
        &one_of_each(),
        &[OLD, SETUP, "--permanently", "--json"],
        Some(answers),
    );

    let pc = Pc::new(downloads);
    pc.out_closed.set(true);
    let closed = delete(&pc, &[OLD, "--yes"], Some(&[]));
    let usage = delete(&Pc::new(downloads), &[OLD, r"C:\dl\*.tmp"], Some(&[]));

    let across_volumes = delete(&Pc::new(two_drives), &[OLD, FILM], Some(&["yes"]));
    let pc = Pc::new(two_drives);
    pc.log_room.set(Some(1));
    let two_volumes = delete(&pc, &[OLD, FILM, "--json"], Some(&["yes"]));

    let mut pc = Pc::new(downloads);
    pc.free_on.insert(r"C:\".to_owned(), 1 << 20);
    let zip = run_command(&pc, "zip", &[OLD], Some(&["no"]), true);

    let mut pc = Pc::new(downloads);
    pc.late_no_bin.insert(OLD.to_owned(), NoBin::TooLarge);
    let published_zip = run_command(&pc, "zip", &[OLD, "--json"], Some(&["yes"]), true);

    let pc = Pc::new(downloads);
    pc.on("recycle ", |pc| pc.press());
    let last_item = delete(&pc, &[OLD], Some(&["yes"]));

    let pc = Pc::new(of_copies::pairs);
    let duplicates = of_copies::duplicates(&pc, &[], &["", "2", "yes"]);

    let cases = [
        ("permanent", permanent, 0),
        ("permanent_json", permanent_json, 0),
        ("closed_pipe", closed, 1),
        ("usage", usage, 2),
        ("two_volumes", across_volumes, 0),
        ("two_volumes_journal_error", two_volumes, 3),
        ("zip_space_warning", zip, 4),
        ("published_zip_original_stayed", published_zip, 3),
        ("cancel_during_last_item", last_item, 0),
        ("duplicates_delete", duplicates, 0),
    ];
    // Recorded from the CLI simulator before moving removal execution into gigasift-app.
    let captured: std::collections::BTreeMap<String, (u8, String, String)> =
        serde_json::from_str(include_str!("transcripts.json")).unwrap();
    assert_eq!(cases.len(), captured.len());
    for (name, ran, exit) in cases {
        let (before_exit, before_out, before_err) = &captured[name];
        assert_eq!(ran.exit, exit, "{name}");
        assert_eq!(ran.exit, *before_exit, "{name}");
        assert_eq!(ran.out, *before_out, "{name} stdout");
        assert_eq!(ran.err, *before_err, "{name} stderr");
    }
}
