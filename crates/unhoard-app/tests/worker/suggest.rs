//! Suggestions looked for beside the view.

use super::support::{CLOUD, Call, Harness, InUse, Refresh, opened, target, tree};
use unhoard_app::programs::{Listing, Program, ProgramId, ProgramKind, RemovalWay, Told};
use unhoard_app::removal::RemovalMode;
use unhoard_app::settings::{Amount, SettingChange, SettingsNotice};
use unhoard_app::suggest::{
    SeekStep, SuggestId, Suggested, SuggestionPage, SuggestionRow, Suggestions,
};
use unhoard_app::{
    CheckState, Command, Event, Problem, SortColumn, SortOrder, Submit, ToIgnore, Viewport,
};
use unhoard_core::tree::Tree;
use unhoard_rules::{Level, RuleId};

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
    ready_with(drive, sample())
}

fn ready_with(drive: u64, tree: Tree) -> Harness {
    let mut h = Harness::new();
    let target = target(drive);
    let (_, release) = h.open(&target);
    release.send(Ok(opened(target, tree, false))).unwrap();
    h.ready();
    h
}

/// Looks for suggestions when nothing is in use.
fn suggestions(h: &mut Harness) -> SuggestionPage {
    h.submit(Command::Suggest { limit: 9 });
    asked(h).send(InUse::No).unwrap();
    found(h)
}

fn toggle(h: &mut Harness, id: SuggestId, index: u32, item: Option<u32>) -> SuggestionPage {
    h.submit(Command::ToggleSuggestion { id, index, item });
    found(h)
}

fn selected(h: &mut Harness) -> (u64, u64) {
    h.submit(Command::ListVolumes);
    let selection = h
        .until(|event| matches!(event, Event::Volumes { .. }))
        .selection;
    (selection.count, selection.allocated)
}

fn suggested(page: &SuggestionPage, rule: RuleId) -> &Suggested {
    page.rows
        .iter()
        .find_map(|row| match row {
            SuggestionRow::Suggestion(suggested) if suggested.rule == rule => Some(suggested),
            _ => None,
        })
        .unwrap()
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
            SuggestionRow::Suggestion(ref suggested),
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
        SuggestionRow::Item { .. } | SuggestionRow::Programs { .. } => false,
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

#[test]
fn only_safe_suggestions_are_checked_and_only_once() {
    let mut h = ready_with(
        1,
        tree(&[
            (2, 1, b"Temp", true, 0),
            (3, 2, b"small", false, MIB),
            (4, 2, b"large", false, 3 * MIB),
            (5, 1, b"old", false, 2 * MIB),
        ]),
    );
    let page = suggestions(&mut h);
    assert_eq!(page.summary.preselected, 2);
    let temp = suggested(&page, RuleId::TempFiles);
    let (index, old) = (temp.index, suggested(&page, RuleId::OldDownloads));
    assert_eq!(
        (&temp.check, &old.check),
        (&CheckState::Checked, &CheckState::Empty)
    );
    let old = old.index;
    assert_eq!(selected(&mut h), (2, 4 * MIB));

    // One item less, and the group says so. Showing it again does not bring the item back.
    let page = toggle(&mut h, page.id, index, Some(0));
    assert_eq!(suggested(&page, RuleId::TempFiles).check, CheckState::Mixed);
    h.submit(Command::SuggestPage {
        id: page.id,
        viewport: Viewport { first: 0, limit: 9 },
    });
    found(&mut h);
    assert_eq!(selected(&mut h), (1, MIB));

    // The box of the group fills it, then empties it.
    let page = toggle(&mut h, page.id, index, None);
    assert_eq!(
        suggested(&page, RuleId::TempFiles).check,
        CheckState::Checked
    );
    toggle(&mut h, page.id, index, None);
    assert_eq!(selected(&mut h), (0, 0));

    let page = toggle(&mut h, page.id, old, None);
    assert_eq!(
        suggested(&page, RuleId::OldDownloads).check,
        CheckState::Checked
    );
    assert_eq!(selected(&mut h), (1, 2 * MIB));

    // The boxes follow a selection that is emptied elsewhere.
    h.submit(Command::ClearSelection {
        generation: h.app.view().scan.unwrap().generation,
    });
    let page = found(&mut h);
    assert_eq!(
        suggested(&page, RuleId::OldDownloads).check,
        CheckState::Empty
    );
}

#[test]
fn a_suggestion_inside_a_checked_folder_is_not_counted_twice() {
    let mut h = ready(1);
    let row = h.row("Temp").key;
    h.submit(Command::ToggleChecked {
        row,
        make_current: false,
    });
    let page = suggestions(&mut h);
    assert_eq!(page.summary.preselected, 0);
    assert_eq!(selected(&mut h), (1, 4 * MIB));
    let temp = suggested(&page, RuleId::TempFiles);
    assert_eq!(temp.check, CheckState::Checked);

    // Its box cannot take anything out of the folder, and says which one.
    h.submit(Command::ToggleSuggestion {
        id: page.id,
        index: temp.index,
        item: None,
    });
    h.until(|event| matches!(event, Event::Covered(text) if text.contains("Temp")));
    assert_eq!(selected(&mut h), (1, 4 * MIB));
}

#[test]
fn an_information_can_never_be_checked() {
    let mut h = ready_with(
        1,
        tree(&[
            (2, 1, b"Temp", true, 0),
            (3, 2, b"small", false, MIB),
            (4, 1, b"system", false, 8 * MIB),
        ]),
    );
    let page = suggestions(&mut h);
    let system = suggested(&page, RuleId::VirtualMemory);
    assert_eq!(system.check, CheckState::Unavailable);
    let index = system.index;
    for item in [None, Some(0), Some(9)] {
        toggle(&mut h, page.id, index, item);
    }
    assert_eq!(selected(&mut h), (1, MIB));
}

#[test]
fn a_suggested_zip_leaves_the_selection_alone_and_waits_for_what_goes_first() {
    let mut h = ready_with(
        1,
        tree(&[
            (3, 1, b"still", true, 0),
            (4, 3, b"child", false, 4096),
            (5, 1, b"project", true, 0),
            (6, 5, b"built", true, 0),
            (7, 1, b"Temp", true, 0),
            (8, 7, b"small", false, MIB),
        ]),
    );
    let page = suggestions(&mut h);
    let generation = h.app.view().scan.unwrap().generation;
    let zips: Vec<_> = page
        .rows
        .iter()
        .filter_map(|row| match row {
            SuggestionRow::Suggestion(zip) if zip.rule == RuleId::StillFolders => {
                Some((zip.index, zip.waits_for, zip.check.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(zips.len(), 2);
    assert!(zips.iter().all(|zip| zip.2 == CheckState::Unavailable));
    let zip = |waits: u64| Command::ReviewSuggestedZip {
        generation,
        id: page.id,
        index: zips.iter().find(|zip| zip.1 == waits).unwrap().0,
        limit: 9,
    };

    h.submit(zip(1));
    h.until(|event| {
        matches!(
            event,
            Event::ReviewFinished {
                result: Ok(None),
                ..
            }
        )
    });
    assert!(h.app.view().review.is_none());

    h.submit(zip(0));
    let view = h.until(|event| matches!(event, Event::ReviewPage(_)));
    let review = view.review.unwrap();
    assert_eq!((review.kind, review.actions), (RemovalMode::Zip.into(), 1));
    h.submit(Command::AnswerReview {
        id: review.id,
        accept: false,
    });
    let view = h.until(|event| matches!(event, Event::ReviewFinished { .. }));
    assert!(matches!(view.suggestions, Suggestions::Found(_)));
    assert_eq!(selected(&mut h), (1, MIB));
}

fn row_to_ignore(h: &Harness, name: &str) -> Command {
    Command::Ignore(ToIgnore::Row(h.row(name).key))
}

fn ignored(h: &mut Harness) -> Vec<String> {
    let view = h.until(|event| matches!(event, Event::Ignored { .. }));
    view.settings.ignored().to_vec()
}

#[test]
fn an_ignored_item_leaves_its_suggestion_and_the_selection() {
    let mut h = ready(1);
    let page = suggestions(&mut h);
    let id = page.id;
    h.submit(open(id, true));
    found(&mut h);
    // The largest is the first.
    h.submit(Command::Ignore(ToIgnore::Suggested {
        id,
        index: 0,
        item: 0,
    }));
    let path = ["root", "Temp", "large"].join(std::path::MAIN_SEPARATOR_STR);
    assert_eq!(ignored(&mut h), [path]);

    let page = found(&mut h);
    assert!(page.summary.ignored);
    assert_eq!((page.summary.safe, page.total), (MIB, 3));
    let SuggestionRow::Item { item, name, .. } = &page.rows[2] else {
        panic!("{:?}", page.rows);
    };
    assert_eq!((*item, name.as_str()), (1, "small"), "its number stays");
    assert_eq!(selected(&mut h), (1, MIB));
    // The number of the one that left is of nobody.
    toggle(&mut h, id, 0, Some(0));
    assert_eq!(selected(&mut h), (1, MIB));
    toggle(&mut h, id, 0, Some(1));
    assert_eq!(selected(&mut h), (0, 0));

    // The next search does not find it either.
    let page = suggestions(&mut h);
    assert!(page.summary.ignored);
    assert_eq!(page.summary.safe, MIB);
    assert_eq!(selected(&mut h), (1, MIB));
}

#[test]
fn a_suggestion_that_is_all_ignored_goes_and_what_holds_it_too() {
    let mut h = ready(1);
    suggestions(&mut h);
    let ignore = row_to_ignore(&h, "Temp");
    h.submit(ignore);
    assert_eq!(ignored(&mut h).len(), 1);
    let page = found(&mut h);
    assert_eq!((page.total, page.summary.safe), (0, 0));
    assert_eq!(selected(&mut h), (0, 0));
}

#[test]
fn what_cannot_be_named_is_not_ignored() {
    let mut h = ready_with(1, tree(&[(2, 1, b"\xed\xa0\x80", false, MIB)]));
    let row = h.app.view().page.unwrap().rows[0].key;
    h.submit(Command::Ignore(ToIgnore::Row(row)));
    let view = h.until(|event| matches!(event, Event::Ignored { path: None, .. }));
    assert_eq!(view.settings_notice, Some(SettingsNotice::NotIgnored));
    assert!(view.settings.ignored().is_empty());
}

#[test]
fn a_new_threshold_stops_the_search_and_hides_what_was_found() {
    let mut h = ready(1);
    h.submit(Command::Suggest { limit: 9 });
    let answer = asked(&h);
    let change = SettingChange::Amount(Amount::LargeFileDays, 1000);
    h.app.change_setting(change);
    answer.send(InUse::No).unwrap();
    assert_eq!(h.app.view().suggestions, Suggestions::None);

    suggestions(&mut h);
    assert_eq!(selected(&mut h), (2, 4 * MIB));
    // The size of the duplicates is nothing to the rules.
    let change = SettingChange::Amount(Amount::DuplicateSize, 5 * MIB);
    h.app.change_setting(change);
    assert!(matches!(h.app.view().suggestions, Suggestions::Found(_)));
    h.app.change_setting(SettingChange::Reset);
    assert_eq!(h.app.view().suggestions, Suggestions::None);
}

#[test]
fn a_new_search_first_takes_back_what_the_last_one_checked() {
    let mut h = ready(1);
    suggestions(&mut h);
    let other = h.row("other").key;
    h.submit(Command::ToggleChecked {
        row: other,
        make_current: false,
    });
    h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == 3));
    h.submit(Command::Suggest { limit: 9 });
    let answer = asked(&h);
    assert_eq!(selected(&mut h), (1, 2 * MIB), "what was checked by hand");
    // Now they are not known to be safe.
    answer.send(InUse::Unknown).unwrap();
    assert_eq!(found(&mut h).summary.preselected, 0);
    assert_eq!(selected(&mut h), (1, 2 * MIB));
}

/// Little used, in the folder `root/{name}`.
fn old_program(name: &str, mib: u64) -> Program {
    Program {
        id: ProgramId::new(name.into(), 1),
        name: name.into(),
        publisher: None,
        version: None,
        folder: Some(["root", name].join(std::path::MAIN_SEPARATOR_STR)),
        declared: Some(mib * MIB),
        installed: None,
        last_used: Some(1000),
        kind: ProgramKind::Program,
        removal: RemovalWay::Own,
    }
}

fn list_programs(h: &mut Harness, programs: Vec<Program>) {
    h.submit(Command::ListPrograms);
    let Call::Listing(send) = h.calls.recv().unwrap() else {
        panic!("expected a list of programs");
    };
    send.send(Ok(programs)).unwrap();
    h.until(|event| {
        matches!(event, Event::Programs(Told::Programs { listing, .. })
            if *listing == Listing::Ready)
    });
}

fn programs_row(page: &SuggestionPage) -> Option<(u32, u64)> {
    page.rows.iter().find_map(|row| match *row {
        SuggestionRow::Programs { count, bytes } => Some((count, bytes)),
        _ => None,
    })
}

#[test]
fn little_used_programs_of_the_scan_are_one_row_out_of_every_sum() {
    let mut h = ready(1);
    let before = suggestions(&mut h);
    assert_eq!(programs_row(&before), None);
    let selection = selected(&mut h);

    let programs = [("Temp", 600), ("other", 400), ("elsewhere", 900)];
    let programs = programs.map(|(name, mib)| old_program(name, mib));
    list_programs(&mut h, programs.into());
    let page = found(&mut h);
    assert_eq!(programs_row(&page), Some((1, 600 * MIB)));
    assert_eq!(page.summary, before.summary);
    assert_eq!(selected(&mut h), selection);
    assert!(page.rows.windows(2).any(|rows| matches!(
        rows,
        [
            SuggestionRow::Level {
                level: Level::Review,
                bytes: 0,
                suggestions: 0
            },
            SuggestionRow::Programs { .. }
        ]
    )));

    // With another limit the other one is there too.
    let limit = SettingChange::Amount(Amount::ProgramSize, 300 * MIB);
    h.app.change_setting(limit);
    assert_eq!(programs_row(&found(&mut h)), Some((2, 1000 * MIB)));
}

#[test]
fn only_the_row_of_the_folder_of_a_program_leads_to_it() {
    let mut h = ready(1);
    assert!(h.row("Temp").program.is_none());
    let twice = Program {
        id: ProgramId::new("again".into(), 1),
        ..old_program("other", 1)
    };
    let programs = vec![old_program("Temp", 1), old_program("other", 1), twice];
    list_programs(&mut h, programs);
    h.until(|event| matches!(event, Event::Page { .. }));
    assert_eq!(h.row("Temp").program, Some(old_program("Temp", 1).id));
    assert_eq!(h.row("other").program, None);
}
