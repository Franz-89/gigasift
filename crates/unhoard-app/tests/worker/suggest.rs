//! Suggestions looked for beside the view.

use super::support::{CLOUD, Call, Harness, InUse, Refresh, opened, target, tree};
use unhoard_app::suggest::{SeekStep, SuggestId, SuggestionPage, SuggestionRow, Suggestions};
use unhoard_app::{Command, Event, Problem, SortColumn, SortOrder, Submit, Viewport};
use unhoard_core::tree::Tree;
use unhoard_rules::Level;

const MIB: u64 = 1 << 20;

fn sample() -> Tree {
    tree(&[
        (2, 1, b"Temp", true, 0),
        (3, 2, b"small", false, MIB),
        (4, 2, b"large", false, 3 * MIB),
        (5, 1, b"other", false, 2 * MIB),
    ])
}

fn ready(drive: u64) -> Harness {
    let mut h = Harness::new();
    let target = target(drive);
    let (_, release) = h.open(&target);
    release.send(Ok(opened(target, sample(), false))).unwrap();
    h.ready();
    h
}

fn asked(h: &Harness) -> std::sync::mpsc::Sender<InUse> {
    let Call::InUse(_, answer) = h.calls.recv().unwrap() else {
        panic!("expected a question about use");
    };
    answer
}

fn end(h: &mut Harness) -> Suggestions {
    h.until(|event| {
        matches!(event, Event::Suggestions { state, .. }
            if !matches!(state, Suggestions::Seeking(_)))
    })
    .suggestions
}

fn found(h: &mut Harness) -> SuggestionPage {
    match end(h) {
        Suggestions::Found(page) => page,
        other => panic!("{other:?}"),
    }
}

fn open(id: SuggestId, open: bool) -> Command {
    Command::SetSuggestionOpen {
        id,
        index: 0,
        open,
        viewport: Viewport { first: 0, limit: 9 },
    }
}

#[test]
fn pages_and_sorting_answer_while_suggestions_are_sought() {
    let mut h = ready(1);
    h.submit(Command::Suggest { limit: 9 });
    let answer = asked(&h);
    assert_eq!(h.app.submit(Command::Suggest { limit: 9 }), Submit::Ignored);

    let sort = SortOrder {
        column: SortColumn::Name,
        descending: false,
    };
    h.submit(Command::SetSort(sort));
    let view = h.until(|event| matches!(event, Event::Page { page, .. } if page.sort == sort));
    assert!(matches!(view.suggestions, Suggestions::Seeking(_)));

    answer.send(InUse::No).unwrap();
    let page = found(&mut h);
    assert_eq!((page.first, page.total), (0, 2));
    assert_eq!((page.summary.safe, page.summary.review), (4 * MIB, 0));
    assert!(matches!(
        page.rows[..],
        [
            SuggestionRow::Level { level: Level::Safe, bytes, suggestions: 1 },
            SuggestionRow::Suggestion(suggested),
        ] if bytes == 4 * MIB && suggested.items == 2 && !suggested.open
    ));

    // Its items appear only on request, the largest first.
    h.submit(open(page.id, true));
    let page = found(&mut h);
    assert_eq!(page.total, 4);
    let names: Vec<_> = page
        .rows
        .iter()
        .filter_map(|row| match row {
            SuggestionRow::Item { name, path, .. } => Some((name.as_str(), path.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        names,
        [("large", "root/Temp/large"), ("small", "root/Temp/small")]
    );
    h.submit(Command::SuggestPage {
        id: page.id,
        viewport: Viewport { first: 3, limit: 1 },
    });
    let last = found(&mut h);
    assert_eq!((last.first, last.rows.len()), (3, 1));
    h.submit(open(page.id, false));
    assert_eq!(found(&mut h).total, 2);
}

#[test]
fn a_refresh_or_a_new_drive_stops_the_search_and_drops_its_answers() {
    let mut h = ready(1);
    h.submit(Command::Suggest { limit: 9 });
    let Call::InUse(stop, answer) = h.calls.recv().unwrap() else {
        panic!("expected a question about use");
    };
    h.submit(Command::Refresh);
    assert!(stop.is_cancelled());
    assert_eq!(h.app.view().suggestions, Suggestions::None);
    // The tree cannot change before the search lets go of it.
    answer.send(InUse::No).unwrap();
    let Call::Refresh(_, release) = h.calls.recv().unwrap() else {
        panic!("expected a refresh");
    };
    release.send(Refresh::Replace(sample())).unwrap();
    assert_eq!(h.ready().suggestions, Suggestions::None);

    // Another drive does not even wait for the answer.
    h.submit(Command::Suggest { limit: 9 });
    let late = asked(&h);
    let other = target(2);
    let (_, release) = h.open(&other);
    release.send(Ok(opened(other, sample(), false))).unwrap();
    assert_eq!(h.ready().suggestions, Suggestions::None);
    late.send(InUse::No).unwrap();

    h.submit(Command::Suggest { limit: 9 });
    asked(&h).send(InUse::No).unwrap();
    let old = found(&mut h).id;

    // What was found goes with the tree it was found in.
    let (_, release) = h.refresh();
    release.send(Refresh::Keep).unwrap();
    assert_eq!(h.ready().suggestions, Suggestions::None);
    assert_eq!(h.app.submit(open(old, true)), Submit::Ignored);
}

#[test]
fn a_stopped_search_can_begin_again() {
    let mut h = ready(1);
    h.submit(Command::Suggest { limit: 9 });
    let answer = asked(&h);
    h.submit(Command::CancelSuggest);
    assert_eq!(h.app.view().suggestions, Suggestions::Stopped);
    h.submit(Command::Suggest { limit: 9 });
    answer.send(InUse::No).unwrap();
    asked(&h).send(InUse::No).unwrap();
    assert_eq!(found(&mut h).summary.safe, 4 * MIB);
}

#[test]
fn time_that_runs_out_leaves_review_and_never_safe() {
    let mut h = ready(1);
    h.submit(Command::Suggest { limit: 9 });
    h.until(|event| {
        matches!(event, Event::Suggestions { state, .. }
            if *state == Suggestions::Seeking(SeekStep::CheckingUse { items: 2 }))
    });
    asked(&h).send(InUse::Unknown).unwrap();
    let page = found(&mut h);
    assert_eq!((page.summary.safe, page.summary.review), (0, 4 * MIB));
    assert!(page.rows.iter().all(|row| match row {
        SuggestionRow::Suggestion(suggested) => suggested.evidence.use_unchecked,
        SuggestionRow::Level { level, .. } => *level == Level::Review,
        SuggestionRow::Item { .. } => false,
    }));
}

#[test]
fn a_cloud_drive_gets_no_suggestions() {
    let mut h = ready(CLOUD);
    h.submit(Command::Suggest { limit: 9 });
    let page = found(&mut h);
    assert!(page.summary.cloud_drive);
    assert_eq!((page.total, page.summary.safe), (0, 0));
}

#[test]
fn a_search_that_panics_is_an_error_and_leaves_the_tree() {
    let mut h = ready(1);
    h.submit(Command::Suggest { limit: 9 });
    asked(&h).send(InUse::Panic).unwrap();
    assert_eq!(end(&mut h), Suggestions::Failed(Problem::ReadFailed));

    let (_, release) = h.refresh();
    release.send(Refresh::Keep).unwrap();
    h.ready();
    h.submit(Command::Suggest { limit: 9 });
    asked(&h).send(InUse::No).unwrap();
    assert_eq!(found(&mut h).summary.safe, 4 * MIB);
}
