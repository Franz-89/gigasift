//! Files compressed where they are, beside the scan.

use std::sync::mpsc::Sender;

use super::support::{CLOUD, Call, Harness, Shrinking, opened, target, tree};
use gigasift_actions::{Left, Way};
use gigasift_app::removal::RemovalMode;
use gigasift_app::shrink::{Halt, Offer, ShrinkError, ShrinkId, Shrunk, Stage, ToShrink};
use gigasift_app::text::{Locale, shrink_text, shrink_title};
use gigasift_app::{Command, Event, Phase, Submit, ViewState};
use gigasift_core::tree::Tree;

/// A folder with two files that can shrink and a small one, and a file beside it.
fn things() -> Tree {
    tree(&[
        (2, 1, b"game", true, 0),
        (3, 2, b"big", false, 1 << 20),
        (4, 2, b"more", false, 1 << 20),
        (5, 2, b"small", false, 100),
        (6, 1, b"tiny", false, 100),
    ])
}

fn scanned(id: u64) -> Harness {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(id));
    release
        .send(Ok(opened(target(id), things(), false)))
        .unwrap();
    h.ready();
    h
}

fn estimate(h: &Harness, name: &str, way: Way) -> Command {
    Command::Estimate {
        way,
        what: ToShrink::Row(h.row(name).key),
        name: name.into(),
    }
}

fn expecting(h: &Harness) -> Sender<u64> {
    let Call::Expecting(send) = h.calls.recv().unwrap() else {
        panic!("expected an estimate");
    };
    send
}

fn stage(view: &ViewState) -> &Stage {
    &view.shrinking.as_ref().unwrap().stage
}

/// The question about the folder, with its id.
fn asked(h: &mut Harness) -> (ShrinkId, Offer) {
    h.submit(estimate(h, "game", Way::Compress));
    assert_eq!(stage(&h.app.view()), &Stage::Estimating);
    expecting(h).send(1 << 20).unwrap();
    let view = h.until(|event| matches!(event, Event::Shrink { .. }));
    let Stage::Asking(offer) = stage(&view) else {
        panic!("expected a question");
    };
    (view.shrinking.as_ref().unwrap().id, offer.clone())
}

fn working(h: &mut Harness) -> Sender<Shrinking> {
    let (id, _) = asked(h);
    h.submit(Command::Shrink(id));
    assert!(h.app.view().is_shrinking());
    let Call::Shrinking(way, files, send) = h.calls.recv().unwrap() else {
        panic!("expected the work");
    };
    assert_eq!((way, files), (Way::Compress, 2));
    send
}

fn ended(h: &mut Harness) -> Result<Shrunk, ShrinkError> {
    let view = h.until(|event| {
        let stage = match event {
            Event::Shrink { stage, .. } => Some(stage),
            _ => None,
        };
        matches!(stage, Some(Stage::Ended(_)))
    });
    match stage(&view) {
        Stage::Ended(ended) => ended.clone(),
        _ => unreachable!(),
    }
}

#[test]
fn a_question_says_what_would_be_saved_and_what_is_left() {
    let mut h = scanned(1);
    let (_, offer) = asked(&mut h);
    assert_eq!(offer.sums(), (2 << 20, 1 << 20));
    let folder = &offer.folders[0];
    assert_eq!((folder.path.as_str(), folder.files), ("root/game", 2));
    assert_eq!(folder.left[&Left::Small], 1);
    let shrinking = h.app.view().shrinking.unwrap();
    assert!(shrinking.can_start());
    assert_eq!(shrink_title(Locale::En, &shrinking), "Compress game?");
    let told = shrink_text(Locale::En, &shrinking);
    assert_eq!(told[0], "root/game");
    assert!(
        told[1].contains("2.00 MiB") || told[1].contains("2.0 MiB"),
        "{told:?}"
    );
    assert_eq!(told[2], "Files left as they are: 1 too small.");

    h.submit(Command::LeaveShrink);
    assert_eq!(h.app.view().shrinking, None);
    assert_eq!(h.app.submit(Command::LeaveShrink), Submit::Ignored);
}

#[test]
fn nothing_can_start_where_nothing_is_saved() {
    let mut h = scanned(1);
    h.submit(estimate(&h, "game", Way::Compress));
    expecting(&h).send(4 << 20).unwrap();
    let view = h.until(|event| matches!(event, Event::Shrink { .. }));
    let shrinking = view.shrinking.unwrap();
    assert!(!shrinking.can_start());
    assert_eq!(h.app.submit(Command::Shrink(shrinking.id)), Submit::Ignored);

    // None of these files is compressed.
    h.submit(estimate(&h, "game", Way::Decompress));
    let view = h.until(|event| matches!(event, Event::Shrink { .. }));
    assert!(!view.shrinking.unwrap().can_start());

    h.submit(Command::Estimate {
        way: Way::Compress,
        what: ToShrink::Folders(vec!["elsewhere".into()]),
        name: "Elsewhere".into(),
    });
    assert_eq!(ended(&mut h), Err(ShrinkError::NotFound));
}

#[test]
fn a_disk_that_cannot_hold_compressed_files_is_told_from_the_others() {
    let mut h = scanned(CLOUD);
    assert!(!h.app.view().scan.unwrap().can_shrink);
    let command = estimate(&h, "game", Way::Compress);
    assert_eq!(h.app.submit(command), Submit::Ignored);
    assert!(scanned(1).app.view().scan.unwrap().can_shrink);
    assert!(h.app.view().shrinking.is_none());
}

#[test]
fn the_work_tells_how_far_it_is_and_what_it_did() {
    let mut h = scanned(1);
    let work = working(&mut h);
    work.send(Shrinking::Step(1 << 20, 2 << 20)).unwrap();
    h.until(|event| {
        let half = Stage::Working {
            done: 1 << 20,
            total: 2 << 20,
            stopping: false,
        };
        matches!(event, Event::Shrink { stage, .. } if *stage == half)
    });
    work.send(Shrinking::Done).unwrap();
    let done = ended(&mut h).unwrap();
    assert_eq!((done.sums(), done.files()), ((2 << 20, 1 << 20), 2));
    assert_eq!((done.halt, done.folders[0].0.as_str()), (None, "root/game"));
    // The scan is free for what needs it.
    let (_, release) = h.refresh();
    release.send(super::Refresh::Keep).unwrap();
    h.ready();
    assert!(h.app.view().shrinking.is_some(), "until it is seen");
    h.submit(Command::LeaveShrink);
    assert!(h.app.view().shrinking.is_none());
}

#[test]
fn only_one_thing_at_a_time_changes_the_disk() {
    let mut h = scanned(1);
    let work = working(&mut h);
    let generation = h.app.view().scan.unwrap().generation;
    for command in [
        Command::Refresh,
        Command::Suggest { limit: 9 },
        Command::FindDuplicates {
            within: None,
            limit: 9,
        },
        Command::ReviewFolders {
            generation,
            paths: vec![],
            limit: 9,
        },
        estimate(&h, "game", Way::Compress),
    ] {
        assert_eq!(h.app.submit(command), Submit::Ignored);
    }
    // What only looks goes on.
    let row = h.row("tiny").key;
    h.submit(Command::ToggleChecked {
        row,
        make_current: true,
    });
    h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == 1));
    let review = Command::Review {
        generation,
        mode: RemovalMode::Recycle,
        limit: 9,
        row_if_empty: None,
    };
    assert_eq!(h.app.submit(review), Submit::Ignored);

    h.submit(Command::LeaveShrink);
    let view = h.app.view();
    assert!(matches!(
        stage(&view),
        Stage::Working { stopping: true, .. }
    ));
    assert_eq!(ended(&mut h).unwrap().halt, Some(Halt::Cancelled));
    drop(work);
    super::request_review(&mut h, RemovalMode::Recycle);
    super::review_page(&mut h);
    // And the other way round.
    let command = estimate(&h, "game", Way::Compress);
    assert_eq!(h.app.submit(command), Submit::Ignored);
}

#[test]
fn a_question_goes_with_the_scan_it_is_about() {
    let mut h = scanned(1);
    asked(&mut h);
    let (_, release) = h.refresh();
    assert_eq!(h.app.view().shrinking, None);
    release.send(super::Refresh::Keep).unwrap();
    h.ready();

    // An estimate too, which lets go of the scan at once.
    h.submit(estimate(&h, "game", Way::Compress));
    let estimating = expecting(&h);
    let (_, release) = h.refresh();
    release.send(super::Refresh::Keep).unwrap();
    h.ready();
    assert_eq!(h.app.view().shrinking, None);
    drop(estimating);

    h.submit(estimate(&h, "game", Way::Compress));
    let _estimating = expecting(&h);
    let row = h.row("tiny").key;
    h.submit(Command::ToggleChecked {
        row,
        make_current: true,
    });
    h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == 1));
    super::request_review(&mut h, RemovalMode::Recycle);
    super::review_page(&mut h);
    assert_eq!(h.app.view().shrinking, None);
}

#[test]
fn the_work_goes_on_while_another_disk_is_scanned() {
    let mut h = scanned(1);
    let work = working(&mut h);
    let (_, release) = h.open(&target(2));
    release
        .send(Ok(opened(target(2), things(), false)))
        .unwrap();
    h.ready();
    assert!(h.app.view().is_shrinking());
    assert_eq!(h.app.submit(Command::Refresh), Submit::Ignored);
    work.send(Shrinking::Done).unwrap();
    assert_eq!(ended(&mut h).unwrap().files(), 2);
    let view = h.app.view();
    assert_eq!(view.shrinking.unwrap().target, Some(target(1)));
    assert_eq!(view.phase, Phase::Ready);
}

#[test]
fn a_fault_of_the_system_ends_the_work_and_nothing_else() {
    let mut h = scanned(1);
    working(&mut h).send(Shrinking::Panic).unwrap();
    assert_eq!(ended(&mut h), Err(ShrinkError::Broken));
    let shrinking = h.app.view().shrinking.unwrap();
    assert_eq!(
        shrink_title(Locale::En, &shrinking),
        "The work on game broke off"
    );
    h.submit(estimate(&h, "game", Way::Compress));
    drop(expecting(&h));
    assert_eq!(ended(&mut h), Err(ShrinkError::Broken));
    asked(&mut h);
}

#[test]
fn the_end_of_the_program_stops_the_work() {
    let mut h = scanned(1);
    let _work = working(&mut h);
    let Harness { app, calls, .. } = h;
    drop(app);
    // The worker lets go of the host once the work has ended.
    while !matches!(calls.recv().unwrap(), Call::Dropped) {}
}
