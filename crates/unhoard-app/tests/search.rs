#[allow(dead_code)]
mod support;

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use support::{Call, Harness, Refresh, opened, target, tree};
use unhoard_app::host::HostError;
use unhoard_app::text::{Locale, TextKey, text};
use unhoard_app::{
    Command, Event, Phase, Row, SearchState, SortColumn, SortOrder, Submit, ViewState, Viewport,
};
use unhoard_core::change::Change;
use unhoard_core::tree::Tree;

const NAME_DESC: SortOrder = SortOrder {
    column: SortColumn::Name,
    descending: true,
};

fn query(h: &mut Harness, name: &str) {
    h.submit(Command::Search { query: name.into() });
}

fn ready(h: &mut Harness, contents: Tree) {
    let (_, release) = h.open(&target(1));
    release
        .send(Ok(opened(target(1), contents, false)))
        .unwrap();
    h.ready();
}

fn finished(h: &mut Harness) -> ViewState {
    h.until(|event| matches!(event, Event::Search { state, .. } if !state.running))
}

fn names(view: &ViewState) -> Vec<&str> {
    view.page
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .map(|row| row.cells.name.as_str())
        .collect()
}

fn matching(count: usize) -> Tree {
    let labels: Vec<_> = (0..count).map(|id| format!("hit{id:05}")).collect();
    let entries: Vec<_> = labels
        .iter()
        .enumerate()
        .map(|(id, name)| (id as u64 + 2, 1, name.as_bytes(), false, 1))
        .collect();
    tree(&entries)
}

fn gated(pause_at_ready: bool) -> (Harness, Receiver<Sender<()>>, Arc<AtomicBool>) {
    let (arrive, gates) = mpsc::channel();
    let enabled = Arc::new(AtomicBool::new(true));
    let pending = Arc::new(AtomicBool::new(false));
    let mark = Arc::clone(&pending);
    let pause = Arc::clone(&enabled);
    let first_wakes = Cell::new(0);
    let h = Harness::with_hooks(
        move || mark.store(true, Ordering::Relaxed),
        move |formatted| {
            // After the first folder rows are formatted, the worker sends Page then Ready.
            let ready =
                pause_at_ready && first_wakes.get() < 2 && formatted.load(Ordering::Relaxed) > 0;
            if ready {
                first_wakes.set(first_wakes.get() + 1);
            }
            if (pending.swap(false, Ordering::Relaxed) || ready && first_wakes.get() == 2)
                && pause.load(Ordering::Relaxed)
            {
                let (release, gate) = mpsc::channel();
                if arrive.send(release).is_ok() {
                    let _ = gate.recv();
                }
            }
        },
    );
    (h, gates, enabled)
}

#[test]
fn a_new_query_discards_the_old_batch() {
    let (mut h, gates, enabled) = gated(false);
    let mut entries = vec![
        (2, 1, b"docs".as_slice(), true, 0),
        (3, 2, "CAFFÈ.txt".as_bytes(), true, 2),
        (4, 2, "caffè.png".as_bytes(), false, 1),
        (5, 2, b"caffe.txt", false, 1),
        (6, 3, b"child", false, 1),
    ];
    entries.extend((7..9000).map(|id| (id, 1, b"other".as_slice(), false, 0)));
    ready(&mut h, tree(&entries));
    query(&mut h, "  caffè  ");
    let release = gates.recv().unwrap();
    let first = h.until(|event| matches!(event, Event::Page { page, .. } if page.total == 2));
    assert_eq!(names(&first), ["CAFFÈ.txt", "caffè.png"]);
    let row = &first.page.as_ref().unwrap().rows[0];
    assert_eq!(row.folder_path.as_deref(), Some("root/docs"));
    assert!(row.is_directory && !row.expandable && !row.open && row.depth == 0);
    h.submit(Command::SetOpen {
        row: row.key,
        open: true,
    });
    h.submit(Command::Viewport(Viewport { first: 1, limit: 1 }));
    release.send(()).unwrap();
    let release = gates.recv().unwrap();
    query(&mut h, "png");
    assert!(h.app.view().page.is_none());
    enabled.store(false, Ordering::Relaxed);
    release.send(()).unwrap();
    loop {
        match h.event().event {
            Event::Page { page, .. } => {
                assert_ne!(page.revision, first.page.as_ref().unwrap().revision);
                assert_eq!(page.first, 0);
                assert!(page.rows.iter().all(|row| row.cells.name == "caffè.png"));
            }
            Event::Search { state, .. } if !state.running => break,
            _ => {}
        }
    }
    assert_eq!(names(&h.app.view()), ["caffè.png"]);
}

#[test]
fn a_refresh_restarts_the_same_query_in_the_new_tree() {
    let (mut h, gates, enabled) = gated(false);
    ready(&mut h, matching(9000));
    query(&mut h, "hit");
    let release = gates.recv().unwrap();
    let before = h.until(|event| matches!(event, Event::Page { page, .. } if page.total > 0));
    assert!(before.search.unwrap().running);
    h.submit(Command::Refresh);
    assert_eq!(h.app.view().page, before.page);
    enabled.store(false, Ordering::Relaxed);
    release.send(()).unwrap();
    let Call::Refresh(_, release) = h.calls.recv().unwrap() else {
        panic!("expected a refresh");
    };
    release
        .send(Refresh::Replace(tree(&[(2, 1, b"new hit", false, 1)])))
        .unwrap();
    let view = finished(&mut h);
    assert_eq!(view.page.as_ref().unwrap().generation, 2);
    assert_eq!(names(&view), ["new hit"]);
    assert_eq!(view.search.unwrap().found, 1);
}

#[test]
fn clearing_the_query_restores_the_folders() {
    let mut h = Harness::new();
    ready(
        &mut h,
        tree(&[
            (2, 1, b"hit folder", true, 0),
            (3, 2, b"hit child", false, 2),
            (4, 1, b"hit file", false, 1),
        ]),
    );
    let folder = h.row("hit folder");
    let file = h.row("hit file");
    h.submit(Command::SetOpen {
        row: folder.key,
        open: true,
    });
    h.submit(Command::SetCurrent(file.key));
    h.submit(Command::Viewport(Viewport { first: 1, limit: 2 }));
    let before = h.until(|event| {
        matches!(event, Event::Page { page, current, .. }
        if page.first == 1 && page.total == 3 && *current == Some(file.key))
    });
    query(&mut h, "hit");
    let results = finished(&mut h);
    assert_eq!(results.page.as_ref().unwrap().first, 0);
    assert_ne!(results.current, before.current);
    h.submit(Command::SetCurrent(folder.key));
    h.until(|event| matches!(event, Event::Page { current, .. } if *current == Some(folder.key)));
    h.submit(Command::SetOpen {
        row: folder.key,
        open: false,
    });
    h.submit(Command::SetSort(NAME_DESC));
    h.submit(Command::Viewport(Viewport { first: 2, limit: 1 }));
    h.until(|event| matches!(event, Event::Page { page, .. } if page.first == 2));
    query(&mut h, " \t ");
    let restored = h.until(|event| matches!(event, Event::Page { .. }));
    assert_eq!(restored.search, None);
    assert_eq!(restored.page, before.page);
    assert_eq!(restored.current, before.current);
}

#[test]
fn a_pending_save_still_runs_when_a_search_starts() {
    let (mut h, gates, enabled) = gated(true);
    let (_, release) = h.open(&target(1));
    release
        .send(Ok(opened(target(1), matching(9000), true)))
        .unwrap();
    h.ready();
    let release = gates.recv().unwrap();
    query(&mut h, "hit");
    enabled.store(false, Ordering::Relaxed);
    release.send(()).unwrap();
    h.save().send(Ok(())).unwrap();
    let mut saved = false;
    let mut searched = false;
    while !saved || !searched {
        match h.event().event {
            Event::SaveFinished {
                saved_at: Some(42),
                warning: None,
            } => saved = true,
            Event::Search { state, .. } if !state.running => searched = true,
            _ => {}
        }
    }
    assert_eq!(h.app.view().search.unwrap().found, 9000);
    assert_eq!(h.app.view().scan.unwrap().saved_at, Some(42));
}

#[test]
fn choosing_another_folder_voids_the_search() {
    let (mut h, gates, enabled) = gated(false);
    ready(&mut h, matching(9000));
    query(&mut h, "hit");
    let release = gates.recv().unwrap();
    let other = unhoard_app::host::ScanTarget::Folder {
        path: b"elsewhere".to_vec(),
    };
    h.submit(Command::Open(other.clone()));
    assert!(h.app.try_event().is_none());
    enabled.store(false, Ordering::Relaxed);
    release.send(()).unwrap();
    let (_, release) = h.open_call(&other);
    release
        .send(Ok(opened(
            other,
            tree(&[(2, 1, b"elsewhere", false, 1)]),
            false,
        )))
        .unwrap();
    let view = h.ready();
    assert_eq!(view.search, None);
    assert_eq!(names(&view), ["elsewhere"]);
}

#[test]
fn search_matches_the_shown_name_and_skips_a_freed_slot() {
    let mut h = Harness::new();
    let mut contents = tree(&[
        (2, 1, "left\u{202e}right\t".as_bytes(), false, 1),
        (3, 1, b"a\xed\xa0\x80b", false, 1),
        (4, 1, b"gone", false, 1),
        (5, 1, b"two words", false, 1),
        (6, 1, b"twowords", false, 1),
        (7, 1, "Kelvin".as_bytes(), false, 1),
    ]);
    let removed = contents.nodes_of(4)[0];
    contents.apply(&[Change::Remove { file_id: 4 }]);
    assert!(!contents.contains(removed));
    ready(&mut h, contents);
    let before = h.app.view();
    query(&mut h, " \u{2003}\t ");
    assert_eq!(h.app.view(), before);
    for (needle, expected) in [
        ("<u+202e>right<u+0009>", &["left<U+202E>right<U+0009>"][..]),
        ("<u+d800>", &["a<U+D800>b"][..]),
        ("  two words ", &["two words"][..]),
        ("KELVIN", &["Kelvin"][..]),
        ("gone", &[][..]),
        ("root", &[][..]),
    ] {
        query(&mut h, needle);
        assert_eq!(names(&finished(&mut h)), expected);
    }
}

#[test]
fn search_yields_every_4096_slots_and_limits_the_results() {
    let (mut h, gates, enabled) = gated(false);
    ready(&mut h, matching(13_000));
    query(&mut h, "hit");
    let release = gates.recv().unwrap();
    h.submit(Command::ListVolumes);
    let first = h.until(|event| matches!(event, Event::Page { page, .. } if page.total > 0));
    assert_eq!(first.page.unwrap().total, 4095);
    enabled.store(false, Ordering::Relaxed);
    release.send(()).unwrap();
    let mut found = 0;
    let mut served = false;
    let mut pages = 0;
    loop {
        match h.event().event {
            Event::Volumes { .. } => served = true,
            Event::Page { page, .. } => {
                assert!(served);
                assert!(page.rows.len() <= 256);
                pages += 1;
            }
            Event::Search { state, .. } => {
                // Every slot matches except the root.
                let slots = state.found - found + u64::from(found == 0);
                assert!((1..=4096).contains(&slots));
                found = state.found;
                if !state.running {
                    assert_eq!(
                        state,
                        SearchState {
                            found: 13_000,
                            running: false,
                            limited: true
                        }
                    );
                    assert!(text(Locale::En, TextKey::SearchStatus(state)).contains("13"));
                    assert!(text(Locale::It, TextKey::SearchStatus(state)).contains("13"));
                    break;
                }
            }
            _ => {}
        }
    }
    assert_eq!(pages, 2);
    h.submit(Command::SetSort(NAME_DESC));
    let restarted = h.until(|event| matches!(event, Event::Page { .. }));
    assert_eq!(restarted.page.unwrap().total, 0);
    assert_eq!(finished(&mut h).search.unwrap().found, 13_000);
    h.submit(Command::Viewport(Viewport {
        first: 9999,
        limit: u16::MAX,
    }));
    let page = h.until(|event| {
        matches!(event, Event::Page { page, .. }
        if page.first == 9999)
    });
    assert_eq!(page.page.as_ref().unwrap().total, 10_000);
    assert_eq!(names(&page), ["hit03000"]);
    h.submit(Command::Viewport(Viewport {
        first: 0,
        limit: u16::MAX,
    }));
    let view = h.until(|event| matches!(event, Event::Page { page, .. } if page.first == 0));
    assert_eq!(view.page.as_ref().unwrap().rows.len(), 256);
    assert_eq!(names(&view)[0], "hit12999");
}

#[test]
fn cancelling_a_queued_refresh_keeps_the_search_on_the_retained_tree() {
    let (mut h, gates, enabled) = gated(false);
    ready(&mut h, matching(9000));
    query(&mut h, "hit");
    let release = gates.recv().unwrap();
    h.submit(Command::Refresh);
    h.submit(Command::Cancel);
    enabled.store(false, Ordering::Relaxed);
    release.send(()).unwrap();
    h.until(|event| matches!(event, Event::RefreshCancelled { error: None, .. }));
    let view = finished(&mut h);
    assert_eq!(view.page.unwrap().generation, 1);
    assert_eq!(view.search.unwrap().found, 9000);
    assert!(h.calls.try_recv().is_err());
    query(&mut h, "hit08999");
    let view = finished(&mut h);
    assert_eq!(view.page.as_ref().unwrap().generation, 1);
    assert_eq!(names(&view), ["hit08999"]);
}

#[test]
fn a_sort_change_reorders_results_and_keeps_the_current_row() {
    let mut h = Harness::new();
    ready(
        &mut h,
        tree(&[
            (2, 1, b"a", true, 0),
            (3, 1, b"b", true, 0),
            (4, 2, b"hit z", false, 1),
            (5, 3, b"hit a", false, 2),
            (6, 2, b"hit b", false, 4),
        ]),
    );
    query(&mut h, "hit");
    let start = finished(&mut h);
    assert_eq!(names(&start), ["hit b", "hit a", "hit z"]);
    let current = start.current;
    h.submit(Command::SetSort(NAME_DESC));
    let sorted = h.until(|event| matches!(event, Event::Page { .. }));
    assert_eq!(names(&sorted), ["hit z", "hit b", "hit a"]);
    assert_eq!(sorted.current, current);
    let rows: Vec<Row> = sorted.page.unwrap().rows;
    assert_eq!(rows[0].folder_path.as_deref(), Some("root/a"));
    assert_eq!(rows[2].folder_path.as_deref(), Some("root/b"));
}

#[test]
fn dropping_the_window_between_batches_releases_the_host() {
    let (mut h, gates, enabled) = gated(true);
    let (_, open) = h.open(&target(1));
    open.send(Ok(opened(target(1), matching(9000), true)))
        .unwrap();
    h.ready();
    let release = gates.recv().unwrap();
    query(&mut h, "hit");
    release.send(()).unwrap();
    let release = gates.recv().unwrap();
    let Harness { app, calls, .. } = h;
    drop(app);
    enabled.store(false, Ordering::Relaxed);
    release.send(()).unwrap();
    let Call::Save(save) = calls.recv().unwrap() else {
        panic!("expected the pending save");
    };
    save.send(Ok(())).unwrap();
    assert!(matches!(calls.recv().unwrap(), Call::Dropped));
}

#[test]
fn clearing_during_a_search_returns_to_the_folder_viewport() {
    let (mut h, gates, enabled) = gated(false);
    ready(&mut h, matching(9000));
    h.submit(Command::Viewport(Viewport {
        first: 600,
        limit: 3,
    }));
    query(&mut h, "hit");
    let release = gates.recv().unwrap();
    let first = h.until(|event| matches!(event, Event::Page { page, .. } if page.total > 0));
    assert_eq!(names(&first), ["hit00000", "hit00001", "hit00002"]);
    assert!(first.search.unwrap().running);
    query(&mut h, "");
    enabled.store(false, Ordering::Relaxed);
    release.send(()).unwrap();
    let folders = h.until(|event| matches!(event, Event::Page { .. }));
    assert_eq!(folders.search, None);
    assert_eq!(folders.page.as_ref().unwrap().first, 600);
    assert_eq!(names(&folders), ["hit00600", "hit00601", "hit00602"]);
}

#[test]
fn the_limit_is_reported_when_there_is_one_more_match() {
    for (count, limited) in [(10_000, false), (10_001, true)] {
        let mut h = Harness::new();
        ready(&mut h, matching(count));
        query(&mut h, "hit");
        let view = finished(&mut h);
        assert_eq!(view.page.unwrap().total, 10_000);
        assert_eq!(view.search.unwrap().limited, limited);
    }
}

#[test]
fn a_failed_refresh_keeps_the_completed_search_page_and_count() {
    let mut h = Harness::new();
    ready(&mut h, matching(2));
    query(&mut h, "hit");
    let before = finished(&mut h);
    let (_, release) = h.refresh();
    let refreshing = h.app.view();
    release.send(Refresh::Fail).unwrap();
    let after = h.until(|event| matches!(event, Event::Failed { .. }));
    assert!(refreshing.previous && refreshing.page == before.page);
    assert!(after.previous && after.page == before.page);
    assert_eq!(after.search, before.search);
}

#[test]
fn a_failed_refresh_keeps_results_even_if_the_last_batch_was_unread() {
    let (mut h, gates, enabled) = gated(false);
    ready(&mut h, matching(9000));
    query(&mut h, "hit");
    let batch = gates.recv().unwrap();
    h.submit(Command::Refresh);
    enabled.store(false, Ordering::Relaxed);
    batch.send(()).unwrap();
    let Call::Refresh(_, release) = h.calls.recv().unwrap() else {
        panic!("expected a refresh");
    };
    release.send(Refresh::Fail).unwrap();
    let after = h.until(|event| matches!(event, Event::Failed { .. }));
    assert!(after.previous);
    let page = after.page.unwrap();
    assert_eq!(page.generation, 1);
    assert_eq!(page.total, 4095);
    assert_eq!(after.search.unwrap().found, page.total);
    assert!(!after.search.unwrap().running);
}

#[test]
fn a_viewport_request_cannot_hide_the_result_of_a_failed_refresh() {
    let (mut h, gates, enabled) = gated(false);
    ready(&mut h, matching(9000));
    query(&mut h, "hit");
    let batch = gates.recv().unwrap();
    let before = h.until(|event| matches!(event, Event::Page { page, .. } if page.total > 0));
    assert!(before.search.unwrap().running);
    h.submit(Command::Refresh);
    batch.send(()).unwrap();
    let Call::Refresh(_, release) = h.calls.recv().unwrap() else {
        panic!("expected a refresh");
    };
    release.send(Refresh::Fail).unwrap();
    let retained = gates.recv().unwrap();
    h.submit(Command::Viewport(Viewport { first: 1, limit: 1 }));
    enabled.store(false, Ordering::Relaxed);
    retained.send(()).unwrap();
    let after = h.until(|event| matches!(event, Event::Failed { .. }));
    assert!(after.previous);
    assert_eq!(after.page, before.page);
    assert!(!after.search.unwrap().running);
}

#[test]
fn cancelling_a_refresh_keeps_the_search_page_and_position() {
    let mut h = Harness::new();
    ready(&mut h, matching(20));
    query(&mut h, "hit");
    finished(&mut h);
    h.submit(Command::Viewport(Viewport { first: 5, limit: 3 }));
    let before = h.until(|event| matches!(event, Event::Page { page, .. } if page.first == 5));
    let (_, release) = h.refresh();
    h.app.cancel();
    release.send(Refresh::Cancel(false)).unwrap();
    let after = h.until(|event| matches!(event, Event::RefreshCancelled { .. }));
    assert_eq!(after.page, before.page);
    assert_eq!(after.search, before.search);
    assert!(!after.previous);
}

#[test]
fn searches_end_when_an_unsuccessful_refresh_loses_the_tree() {
    for result in [
        Refresh::LoseTree(Err(HostError::AccessDenied)),
        Refresh::Cancel(true),
    ] {
        let mut h = Harness::new();
        ready(&mut h, matching(2));
        query(&mut h, "hit");
        finished(&mut h);
        let (_, release) = h.refresh();
        release.send(result).unwrap();
        let lost = h.until(|event| matches!(event, Event::Failed { .. }));
        assert!(lost.search.is_none() && lost.page.is_none() && !lost.previous);
        let (_, release) = h.refresh();
        release
            .send(Refresh::Replace(tree(&[(2, 1, b"other", false, 1)])))
            .unwrap();
        let recovered = h.ready();
        assert_eq!(names(&recovered), ["other"]);
        assert_eq!(recovered.search, None);
    }
}

#[test]
fn a_search_submitted_after_a_retained_error_is_ignored() {
    let mut h = Harness::new();
    ready(&mut h, matching(2));
    let (_, release) = h.refresh();
    release.send(Refresh::Fail).unwrap();
    h.until(|event| matches!(event, Event::Failed { .. }));
    assert_eq!(
        h.app.submit(Command::Search {
            query: "hit".into()
        }),
        Submit::Ignored
    );
    let (_, release) = h.refresh();
    release.send(Refresh::Keep).unwrap();
    assert_eq!(names(&h.ready()), ["hit00000", "hit00001"]);
}

#[test]
fn clearing_a_search_during_a_retained_error_restores_the_folders() {
    let mut h = Harness::new();
    ready(
        &mut h,
        tree(&[(2, 1, b"hit", false, 1), (3, 1, b"other", false, 2)]),
    );
    query(&mut h, "hit");
    finished(&mut h);
    let (_, release) = h.refresh();
    release.send(Refresh::Fail).unwrap();
    h.until(|event| matches!(event, Event::Failed { .. }));
    query(&mut h, "");
    h.submit(Command::ListVolumes);
    let restored = h.until(|event| matches!(event, Event::Volumes { .. }));
    assert!(restored.previous);
    assert_eq!(restored.search, None);
    assert_eq!(names(&restored), ["other", "hit"]);
}

#[test]
fn only_a_blank_query_is_accepted_during_an_unsuccessful_open() {
    for error in [HostError::AccessDenied, HostError::Cancelled] {
        let mut h = Harness::new();
        let (_, release) = h.open(&target(1));
        let submitted = h.app.submit(Command::Search {
            query: "hit".into(),
        });
        query(&mut h, " ");
        release.send(Err(error)).unwrap();
        let ended =
            h.until(|event| matches!(event, Event::Failed { .. } | Event::Phase(Phase::Choose)));
        assert!(ended.search.is_none() && ended.page.is_none());
        assert_eq!(submitted, Submit::Ignored);
        query(&mut h, "");
        h.submit(Command::ListVolumes);
        h.until(|event| matches!(event, Event::Volumes { .. }));
        assert!(h.app.view().search.is_none());
    }
}

#[test]
fn a_search_keeps_the_largest_file_even_when_it_is_found_last() {
    let mut h = Harness::new();
    let mut entries: Vec<_> = (2..=10_001)
        .map(|id| (id, 1, b"hit".as_slice(), false, 1))
        .collect();
    entries.push((10_002, 1, b"hit largest", false, 100));
    ready(&mut h, tree(&entries));
    query(&mut h, "hit");
    let view = finished(&mut h);
    assert_eq!(view.search.unwrap().found, 10_001);
    assert_eq!(view.page.as_ref().unwrap().total, 10_000);
    assert_eq!(names(&view)[0], "hit largest");
}

#[test]
fn a_batch_below_the_full_page_updates_the_count_without_sending_a_page() {
    let mut h = Harness::new();
    let mut entries: Vec<_> = (2..=10_000)
        .map(|id| (id, 1, b"hit big".as_slice(), false, 3))
        .collect();
    entries.push((10_001, 1, b"hit small", false, 1));
    entries.extend((10_002..=12_288).map(|id| (id, 1, b"other".as_slice(), false, 0)));
    entries.push((12_289, 1, b"hit middle", false, 2));
    ready(&mut h, tree(&entries));
    query(&mut h, "hit");
    let full = h.until(|event| matches!(event, Event::Page { page, .. } if page.total == 10_000));
    loop {
        match h.event().event {
            Event::Page { .. } => panic!("a match below the visible rows sent another page"),
            Event::Search { state, .. } if !state.running => {
                assert_eq!(state.found, 10_001);
                assert_eq!(h.app.view().page, full.page);
                break;
            }
            _ => {}
        }
    }
    h.submit(Command::Viewport(Viewport {
        first: 9999,
        limit: 1,
    }));
    let tail = h.until(|event| matches!(event, Event::Page { page, .. } if page.first == 9999));
    assert_eq!(names(&tail), ["hit middle"]);
}

#[test]
fn a_blank_query_is_still_empty_after_the_worker_answers() {
    let mut h = Harness::new();
    ready(&mut h, matching(2));
    let before = h.app.view();
    query(&mut h, " \u{2003}\t ");
    h.submit(Command::ListVolumes);
    h.submit(Command::Viewport(Viewport {
        first: 0,
        limit: 256,
    }));
    loop {
        match h.event().event {
            Event::Page { .. } => break,
            Event::Search { .. } => panic!("a blank query started a search"),
            _ => {}
        }
    }
    assert_eq!(h.app.view().page, before.page);
    assert_eq!(h.app.view().search, None);
}

#[test]
fn a_search_matches_replacement_characters_in_a_non_text_name() {
    let mut h = Harness::new();
    ready(
        &mut h,
        tree(&[(2, 1, b"a\xffb", false, 1), (3, 1, b"a?b", false, 1)]),
    );
    query(&mut h, "\u{fffd}b");
    assert_eq!(names(&finished(&mut h)), ["a\u{fffd}b"]);
}

#[test]
fn a_search_matches_a_name_whose_lowercase_expands() {
    let mut h = Harness::new();
    ready(
        &mut h,
        tree(&[
            (2, 1, "\u{130}X".as_bytes(), false, 1),
            (3, 1, b"iX", false, 1),
        ]),
    );
    query(&mut h, "i\u{307}x");
    assert_eq!(names(&finished(&mut h)), ["\u{130}X"]);
}
