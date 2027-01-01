//! Folders worth compressing, looked for after the other suggestions.

use std::sync::mpsc::Sender;

use super::support::{Call, Harness, Shrinking, opened, target, tree};
use gigasift_actions::Way;
use gigasift_app::shrink::{Stage, ToShrink};
use gigasift_app::suggest::{
    SHRINKS, ShrinkSums, SuggestId, SuggestionPage, SuggestionRow, Suggestions, ToCompress,
};
use gigasift_app::{Command, Event, Submit, ToIgnore, Viewport};
use gigasift_core::tree::Tree;

const GIB: u64 = 1 << 30;
const ALL: Viewport = Viewport { first: 0, limit: 9 };

/// Three games of a store, none of which is suggested for anything else.
fn games() -> Tree {
    tree(&[
        (2, 1, b"Epic Games", true, 0),
        (3, 2, b"Kites", true, 0),
        (4, 3, b"data", false, 3 * GIB),
        (5, 2, b"Boats", true, 0),
        (6, 5, b"data", false, 2 * GIB),
        (7, 2, b"Trains", true, 0),
        (8, 7, b"data", false, GIB),
    ])
}

fn begun() -> Harness {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), games(), false))).unwrap();
    h.ready();
    h.submit(Command::Suggest { limit: 9 });
    h
}

fn expecting(h: &Harness) -> Sender<u64> {
    match h.calls.recv().unwrap() {
        Call::Expecting(send) => send,
        _ => panic!("expected an estimate"),
    }
}

fn sums(page: &SuggestionPage) -> Option<ShrinkSums> {
    page.rows.iter().find_map(|row| match row {
        SuggestionRow::Shrinks(sums) => Some(*sums),
        _ => None,
    })
}

fn folders(page: &SuggestionPage) -> Vec<ToCompress> {
    let rows = page.rows.iter();
    rows.filter_map(|row| match row {
        SuggestionRow::Shrink(folder) => Some(folder.clone()),
        _ => None,
    })
    .collect()
}

/// The first page of which this is so.
fn until(h: &mut Harness, test: impl Fn(&SuggestionPage) -> bool) -> SuggestionPage {
    let view = h.until(|event| {
        matches!(event, Event::Suggestions { state: Suggestions::Found(page), .. } if test(page))
    });
    match view.suggestions {
        Suggestions::Found(page) => page,
        other => panic!("{other:?}"),
    }
}

fn ended(page: &SuggestionPage) -> bool {
    sums(page).is_none_or(|sums| sums.estimating.is_none())
}

/// All three were estimated, and the smallest would save too little.
fn found(h: &mut Harness) -> SuggestionPage {
    for expected in [GIB, GIB, GIB] {
        expecting(h).send(expected).unwrap();
    }
    let id = until(h, |page| ended(page) && sums(page).is_some()).id;
    open(h, id)
}

fn open(h: &mut Harness, id: SuggestId) -> SuggestionPage {
    h.submit(Command::SetSuggestionOpen {
        id,
        index: SHRINKS,
        open: true,
        viewport: ALL,
    });
    until(h, |page| sums(page).is_none_or(|sums| sums.open))
}

fn ask(h: &mut Harness, id: SuggestId, number: Option<u32>) {
    h.submit(Command::Estimate {
        way: Way::Compress,
        what: ToShrink::Advised { id, number },
        name: "games".into(),
    });
}

#[test]
fn they_appear_one_by_one_after_the_rest_and_are_in_no_sum() {
    let mut h = begun();
    let first = expecting(&h);
    let page = until(&mut h, |page| {
        sums(page).is_some_and(|sums| sums.estimating == Some((1, 3)))
    });
    assert_eq!(sums(&page).unwrap().folders, 0);
    first.send(GIB).unwrap();
    let page = until(&mut h, |page| {
        sums(page).is_some_and(|sums| sums.estimating == Some((2, 3)))
    });
    assert_eq!(sums(&page).unwrap().saving, 2 * GIB);
    for _ in 0..2 {
        expecting(&h).send(GIB).unwrap();
    }
    let page = until(&mut h, ended);
    let page = open(&mut h, page.id);
    let told = sums(&page).unwrap();
    assert_eq!((told.folders, told.saving), (2, 3 * GIB));
    assert_eq!((page.summary.safe, page.summary.review), (0, 0));
    let names = folders(&page).into_iter();
    let names: Vec<_> = names.map(|folder| (folder.path, folder.place)).collect();
    let path = |name| format!("root/Epic Games/{name}");
    assert_eq!(names, [(path("Kites"), 0), (path("Boats"), 1)]);
}

#[test]
fn what_was_estimated_is_asked_about_at_once() {
    let mut h = begun();
    let page = found(&mut h);
    for (number, count) in [(None, 2), (Some(1), 1)] {
        ask(&mut h, page.id, number);
        let view = h.until(|event| matches!(event, Event::Shrink { .. }));
        let Stage::Asking(offer) = view.shrinking.unwrap().stage else {
            panic!("expected a question");
        };
        assert_eq!(offer.folders.len(), count);
        let last = offer.folders.last().unwrap();
        assert_eq!(last.path, "root/Epic Games/Boats");
        assert_eq!((last.before, last.expected), (2 * GIB, GIB));
    }
}

#[test]
fn what_was_compressed_is_no_longer_proposed() {
    let mut h = begun();
    let page = found(&mut h);
    ask(&mut h, page.id, Some(0));
    let view = h.until(|event| matches!(event, Event::Shrink { .. }));
    h.submit(Command::Shrink(view.shrinking.unwrap().id));
    let Call::Shrinking(_, 1, work) = h.calls.recv().unwrap() else {
        panic!("expected the work on one file");
    };
    work.send(Shrinking::Done).unwrap();
    let page = until(&mut h, |page| folders(page).len() == 1);
    let left = &folders(&page)[0];
    assert_eq!(
        (left.name.as_str(), left.number, left.place),
        ("Boats", 1, 0)
    );
    assert_eq!(sums(&page).unwrap().saving, GIB);
}

#[test]
fn what_is_ignored_meanwhile_does_not_come_up() {
    let mut h = begun();
    expecting(&h).send(GIB).unwrap();
    let second = expecting(&h);
    let page = until(&mut h, |page| {
        sums(page).is_some_and(|sums| sums.folders == 1)
    });
    h.submit(Command::Ignore(ToIgnore::Suggested {
        id: page.id,
        index: SHRINKS,
        item: 0,
    }));
    let view = h.until(|event| matches!(event, Event::Ignored { .. }));
    assert_eq!(view.settings.ignored().len(), 1);
    second.send(GIB).unwrap();
    expecting(&h).send(GIB).unwrap();
    let page = until(&mut h, |page| ended(page) && sums(page).is_some());
    let page = open(&mut h, page.id);
    assert_eq!(folders(&page)[0].name, "Boats");
    assert_eq!(folders(&page).len(), 1);
}

#[test]
fn stopped_or_passed_by_something_else_it_keeps_what_it_has() {
    for stop in [
        Command::CancelSuggest,
        Command::FindDuplicates {
            within: None,
            limit: 9,
        },
    ] {
        let mut h = begun();
        expecting(&h).send(GIB).unwrap();
        let _second = expecting(&h);
        until(&mut h, |page| {
            sums(page).is_some_and(|sums| sums.folders == 1)
        });
        assert_eq!(h.app.submit(stop), Submit::Accepted);
        let page = until(&mut h, ended);
        let told = sums(&page).unwrap();
        assert_eq!((told.folders, told.not_estimated), (1, 2));
    }
}

#[test]
fn a_refresh_does_not_wait_for_the_estimates() {
    let mut h = begun();
    let _first = expecting(&h);
    until(&mut h, |page| sums(page).is_some());
    let (_, release) = h.refresh();
    release
        .send(super::support::Refresh::Replace(games()))
        .unwrap();
    assert_eq!(h.ready().suggestions, Suggestions::None);
}
