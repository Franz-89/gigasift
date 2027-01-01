//! Duplicates looked for beside the view.

use std::sync::mpsc::Sender;

use super::support::{Call, Find, Harness, Refresh, opened, target, tree};
use gigasift_app::duplicates::{
    Blocked, CopyId, DuplicateRow, Duplicates, DuplicatesId, DuplicatesPage, FindStep, Picture,
};
use gigasift_app::removal::RemovalMode;
use gigasift_app::settings::{Amount, SettingChange};
use gigasift_app::suggest::Suggestions;
use gigasift_app::{
    CheckState, Command, Event, Problem, RowKey, SortColumn, SortOrder, Submit, ToIgnore, Viewport,
};
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::KeepReason;

const MIB: u64 = 1 << 20;
const FIND: Command = Command::FindDuplicates {
    within: None,
    limit: 9,
};

fn sample() -> Tree {
    tree(&[
        (2, 1, b"folder", true, 0),
        (3, 1, b"first", false, 3 * MIB),
        (4, 2, b"second", false, 3 * MIB),
        (5, 2, b"small", false, MIB),
        (6, 2, b"small too", false, MIB),
        (7, 1, b"alone", false, 2 * MIB),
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

fn finding(h: &Harness) -> (Option<NodeId>, Sender<Find>) {
    let Call::Finding(within, go_on) = h.calls.recv().unwrap() else {
        panic!("expected a search for duplicates");
    };
    (within, go_on)
}

fn end(h: &mut Harness) -> Duplicates {
    h.until(|event| {
        matches!(event, Event::Duplicates { state, .. }
            if !matches!(state, Duplicates::Seeking(_)))
    })
    .duplicates
}

fn found(h: &mut Harness) -> DuplicatesPage {
    match end(h) {
        Duplicates::Found(page) => page,
        other => panic!("{other:?}"),
    }
}

fn find(h: &mut Harness, within: Option<RowKey>) -> DuplicatesPage {
    h.submit(Command::FindDuplicates { within, limit: 9 });
    finding(h).1.send(Find::Done).unwrap();
    found(h)
}

fn open(id: DuplicatesId, index: u32, open: bool) -> Command {
    Command::SetGroupOpen {
        id,
        index,
        open,
        viewport: Viewport { first: 0, limit: 9 },
    }
}

#[test]
fn pages_answer_while_duplicates_are_sought() {
    let mut h = ready(1);
    h.submit(FIND);
    let (within, go_on) = finding(&h);
    assert_eq!(within, None);
    // One search reads the disk at a time.
    assert_eq!(h.app.submit(FIND), Submit::Ignored);
    assert_eq!(h.app.submit(Command::Suggest { limit: 9 }), Submit::Ignored);

    let sort = SortOrder {
        column: SortColumn::Name,
        descending: false,
    };
    h.submit(Command::SetSort(sort));
    let view = h.until(|event| matches!(event, Event::Page { page, .. } if page.sort == sort));
    assert!(matches!(view.duplicates, Duplicates::Seeking(_)));

    go_on.send(Find::Done).unwrap();
    let page = found(&mut h);
    assert_eq!((page.first, page.total), (0, 2));
    assert_eq!(
        (page.summary.groups, page.summary.recoverable),
        (2, 4 * MIB)
    );
    // What gives back the most is first.
    assert!(matches!(
        &page.rows[..],
        [
            DuplicateRow::Group { index: 0, name, copies: 2, recoverable: first, open: false, .. },
            DuplicateRow::Group { index: 1, recoverable: second, .. },
        ] if name == "first" && (*first, *second) == (3 * MIB, MIB)
    ));
}

#[test]
fn a_running_search_tells_how_far_it_is() {
    let mut h = ready(1);
    h.submit(FIND);
    let (_, go_on) = finding(&h);
    let step = FindStep {
        files: 1,
        bytes: 2,
        of: 8,
    };
    h.until(|event| {
        matches!(event, Event::Duplicates { state, .. } if *state == Duplicates::Seeking(step))
    });
    go_on.send(Find::Done).unwrap();
    found(&mut h);
}

#[test]
fn an_opened_group_shows_its_copies_the_one_to_stay_first() {
    let mut h = ready(1);
    let id = find(&mut h, None).id;
    h.submit(open(id, 0, true));
    let page = found(&mut h);
    assert_eq!(page.total, 4);
    let copies: Vec<_> = page
        .rows
        .iter()
        .filter_map(|row| match row {
            DuplicateRow::Copy { path, keep, .. } => Some((path.as_str(), *keep)),
            DuplicateRow::Group { .. } => None,
        })
        .collect();
    assert_eq!(
        copies,
        [
            ("root/first", Some(KeepReason::Oldest)),
            ("root/folder/second", None)
        ]
    );
    h.submit(Command::DuplicatesPage {
        id,
        viewport: Viewport { first: 3, limit: 1 },
    });
    let last = found(&mut h);
    assert_eq!((last.first, last.rows.len()), (3, 1));
    h.submit(open(id, 0, false));
    assert_eq!(found(&mut h).total, 2);
}

#[test]
fn a_search_can_be_limited_to_a_folder() {
    let mut h = ready(1);
    let folder = h.row("folder").key;
    let page = find(&mut h, Some(folder));
    assert_eq!((page.total, page.summary.recoverable), (1, MIB));

    // A file is no place to look in.
    let file = h.row("first").key;
    h.submit(Command::FindDuplicates {
        within: Some(file),
        limit: 9,
    });
    assert_eq!(end(&mut h), Duplicates::Failed(Problem::RescanRequired));
}

#[test]
fn a_stopped_search_keeps_its_fingerprints() {
    let mut h = ready(1);
    h.submit(FIND);
    let (_, go_on) = finding(&h);
    h.submit(Command::CancelDuplicates);
    assert_eq!(h.app.view().duplicates, Duplicates::Stopped { kept: false });
    go_on.send(Find::Done).unwrap();
    assert_eq!(end(&mut h), Duplicates::Stopped { kept: true });
    // The next one starts at once, and so can the suggestions.
    assert_eq!(find(&mut h, None).total, 2);
    h.submit(Command::Suggest { limit: 9 });
    h.until(|event| {
        matches!(event, Event::Suggestions { state, .. } if matches!(state, Suggestions::Found(_)))
    });
}

#[test]
fn a_refresh_or_a_new_drive_stops_the_search_and_drops_its_answers() {
    let mut h = ready(1);
    h.submit(FIND);
    let (_, go_on) = finding(&h);
    h.submit(Command::Refresh);
    assert_eq!(h.app.view().duplicates, Duplicates::None);
    // The tree cannot change before the search lets go of it.
    go_on.send(Find::Done).unwrap();
    let Call::Refresh(_, release) = h.calls.recv().unwrap() else {
        panic!("expected a refresh");
    };
    release.send(Refresh::Replace(sample())).unwrap();
    assert_eq!(h.ready().duplicates, Duplicates::None);

    // Another drive does not even wait for it.
    h.submit(FIND);
    let (_, late) = finding(&h);
    let other = target(2);
    let (_, release) = h.open(&other);
    release.send(Ok(opened(other, sample(), false))).unwrap();
    assert_eq!(h.ready().duplicates, Duplicates::None);
    late.send(Find::Done).unwrap();

    // What was found goes with the tree it was found in.
    let old = find(&mut h, None).id;
    let (_, release) = h.refresh();
    release.send(Refresh::Keep).unwrap();
    assert_eq!(h.ready().duplicates, Duplicates::None);
    assert_eq!(h.app.submit(open(old, 0, true)), Submit::Ignored);
}

#[test]
fn a_search_that_panics_is_an_error_and_leaves_the_tree() {
    let mut h = ready(1);
    h.submit(FIND);
    finding(&h).1.send(Find::Panic).unwrap();
    assert_eq!(end(&mut h), Duplicates::Failed(Problem::ReadFailed));
    let (_, release) = h.refresh();
    release.send(Refresh::Keep).unwrap();
    h.ready();
    assert_eq!(find(&mut h, None).total, 2);
}

fn checks(page: &DuplicatesPage) -> Vec<(CheckState, Option<Blocked>)> {
    page.rows
        .iter()
        .map(|row| match row {
            DuplicateRow::Group { check, blocked, .. }
            | DuplicateRow::Copy { check, blocked, .. } => (check.clone(), *blocked),
        })
        .collect()
}

fn checked(h: &mut Harness, command: Command) -> Vec<(CheckState, Option<Blocked>)> {
    h.submit(command);
    checks(&found(h))
}

fn in_folders(h: &mut Harness, name: &str) {
    let row = h.row(name).key;
    h.submit(Command::ToggleChecked {
        row,
        make_current: false,
    });
}

#[test]
fn the_last_copy_cannot_be_checked() {
    use CheckState::{Checked, Empty};

    let mut h = ready(1);
    let id = find(&mut h, None).id;
    let all = checked(&mut h, open(id, 0, true));
    assert_eq!(all, vec![(Empty, None); 4]);

    let other = Command::ToggleOtherCopies {
        id,
        group: 0,
        clear: None,
    };
    let one_left = vec![
        (Checked, None),
        (Empty, Some(Blocked::LastCopy)),
        (Checked, None),
        (Empty, None),
    ];
    assert_eq!(checked(&mut h, other.clone()), one_left);
    let first = Command::ToggleCopy {
        id,
        group: 0,
        copy: 0,
    };
    assert_eq!(checked(&mut h, first.clone()), one_left);
    // The button takes back what it did.
    assert_eq!(checked(&mut h, other), vec![(Empty, None); 4]);

    // Any copy can be the one that stays.
    let second_left = checked(&mut h, first);
    assert_eq!(second_left[1], (Checked, None));
    assert_eq!(second_left[2], (Empty, Some(Blocked::LastCopy)));

    // A box that is checked among the folders counts as well.
    h.submit(Command::ClearSelection {
        generation: h.app.view().scan.unwrap().generation,
    });
    assert_eq!(checks(&found(&mut h)), vec![(Empty, None); 4]);
    in_folders(&mut h, "first");
    let page = checks(&found(&mut h));
    assert_eq!(page[1], (Checked, None));
    assert_eq!(page[2], (Empty, Some(Blocked::LastCopy)));
}

#[test]
fn the_groups_of_the_chosen_copies_reach_the_engine() {
    let mut h = ready(1);
    let id = find(&mut h, None).id;
    h.submit(Command::ToggleOtherCopies {
        id,
        group: 0,
        clear: None,
    });
    found(&mut h);
    // Also when the copy that was to stay is checked elsewhere.
    in_folders(&mut h, "first");
    found(&mut h);
    let generation = h.app.view().scan.unwrap().generation;
    h.submit(Command::Review {
        generation,
        mode: RemovalMode::Recycle,
        row_if_empty: None,
        limit: 9,
    });
    let Call::KeptCopies(groups) = h.calls.recv().unwrap() else {
        panic!("expected the groups");
    };
    assert_eq!(groups.len(), 1);
    assert_eq!(
        (groups[0].members.len(), groups[0].recoverable),
        (2, 3 * MIB)
    );
}

#[test]
fn only_the_last_copy_asked_for_is_previewed() {
    let mut h = ready(1);
    let found = find(&mut h, None).id;
    let ask = |group, copy| {
        let of = CopyId { found, group, copy };
        (
            of,
            Command::Preview {
                of,
                width: 9,
                height: 9,
            },
        )
    };
    let previewing = |h: &Harness| {
        let Call::Previewing(file, answer) = h.calls.recv().unwrap() else {
            panic!("expected a preview");
        };
        (file, answer)
    };
    let (first, command) = ask(0, 0);
    h.submit(command);
    let (file, answer) = previewing(&h);
    assert_eq!(file.parts, [&b"root"[..], b"first"]);
    assert_eq!(file.size, 3 * MIB);

    // The second copy is not known before its group is opened.
    h.submit(ask(0, 1).1);
    h.submit(ask(1, 0).1);
    h.submit(open(found, 0, true));
    let _ = self::found(&mut h);
    let (last, command) = ask(0, 1);
    h.submit(command);
    h.submit(open(found, 1, true));
    let _ = self::found(&mut h);
    let picture = Picture {
        width: 1,
        height: 1,
        pixels: vec![0; 4],
    };
    answer.send(Some(picture)).unwrap();
    h.until(|event| matches!(event, Event::Preview { of, picture: Some(_) } if *of == first));
    let (file, answer) = previewing(&h);
    assert_eq!(file.parts, [&b"root"[..], b"folder", b"second"]);
    // A panic is no more than a file without a picture.
    drop(answer);
    h.until(|event| matches!(event, Event::Preview { of, picture: None } if *of == last));
}

#[test]
fn a_search_keeps_to_the_smallest_size_and_to_what_is_ignored() {
    let mut h = ready(1);
    assert_eq!(find(&mut h, None).summary.groups, 2);
    let change = SettingChange::Amount(Amount::DuplicateSize, 2 * MIB);
    h.app.change_setting(change);
    assert_eq!(h.app.view().duplicates, Duplicates::None);
    let page = find(&mut h, None);
    assert_eq!(
        (page.summary.groups, page.summary.notes.ignored),
        (1, false)
    );

    let folder = h.row("folder").key;
    h.submit(Command::Ignore(ToIgnore::Row(folder)));
    let view = h.until(|event| matches!(event, Event::Ignored { .. }));
    assert_eq!(view.duplicates, Duplicates::None);
    let page = find(&mut h, None);
    assert_eq!((page.summary.groups, page.summary.notes.ignored), (0, true));
    assert!(!page.summary.notes.nothing_searched);

    // The folder itself is not even read.
    h.submit(Command::FindDuplicates {
        within: Some(folder),
        limit: 9,
    });
    let notes = found(&mut h).summary.notes;
    assert!(notes.ignored && notes.nothing_searched);
}

#[test]
fn chosen_copies_are_compared_even_when_their_groups_are_no_longer_shown() {
    let mut h = ready(1);
    let id = find(&mut h, None).id;
    h.submit(Command::ToggleOtherCopies {
        id,
        group: 0,
        clear: None,
    });
    found(&mut h);
    let change = SettingChange::Amount(Amount::DuplicateSize, 9 * MIB);
    h.app.change_setting(change);
    assert_eq!(h.app.view().duplicates, Duplicates::None);
    // Nor does a search that is stopped make them forgotten.
    h.submit(FIND);
    let (_, go_on) = finding(&h);
    h.submit(Command::CancelDuplicates);
    go_on.send(Find::Done).unwrap();

    let generation = h.app.view().scan.unwrap().generation;
    h.submit(Command::Review {
        generation,
        mode: RemovalMode::Recycle,
        row_if_empty: None,
        limit: 9,
    });
    let Call::KeptCopies(groups) = h.calls.recv().unwrap() else {
        panic!("expected the groups");
    };
    assert_eq!(groups.len(), 1);
}
