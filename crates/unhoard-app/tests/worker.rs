mod support;

use std::sync::atomic::Ordering;

use support::{Call, Harness, Refresh, opened, pair, target, tree};
use unhoard_app::host::HostError;
use unhoard_app::{
    Command, Event, Phase, Problem, SortColumn, SortOrder, Submit, Viewport, Warning,
};
use unhoard_core::change::{Change, OwnedLink, OwnedRecord};
use unhoard_core::record::Flags;

const NAME_DESC: SortOrder = SortOrder {
    column: SortColumn::Name,
    descending: true,
};

#[test]
fn a_late_scan_cannot_replace_the_new_session() {
    let mut h = Harness::new();
    let (a, release_a) = h.open(&target(1));
    h.submit(Command::Open(target(2)));
    assert_eq!(h.app.view().session, 2);
    assert!(a.progress.is_cancelled());
    release_a
        .send(Ok(opened(target(1), tree(&[]), false)))
        .unwrap();
    let (_, release_b) = h.open_call(&target(2));
    assert_eq!(h.app.view().target, Some(target(2)));
    assert!(h.app.view().page.is_none());
    release_b
        .send(Ok(opened(target(2), pair(), false)))
        .unwrap();
    loop {
        let event = h.event();
        assert_eq!(event.session, 2);
        if matches!(event.event, Event::Ready(_)) {
            break;
        }
    }
    let view = h.app.view();
    assert_eq!(view.page.unwrap().total, 2);
    assert_eq!(view.scan.unwrap().allocated, 8192);
}

#[test]
fn a_fallback_notice_from_an_old_session_is_ignored() {
    let mut h = Harness::new();
    let (a, release_a) = h.open(&target(1));
    h.submit(Command::Open(target(2)));
    a.fallback.send(HostError::AccessDenied).unwrap();
    release_a
        .send(Err(HostError::ReadFailed("old scan".into())))
        .unwrap();
    let (_, release_b) = h.open_call(&target(2));
    release_b
        .send(Ok(opened(target(2), pair(), false)))
        .unwrap();
    loop {
        let event = h.event();
        assert_eq!(event.session, 2);
        assert!(!matches!(
            event.event,
            Event::Fallback(_) | Event::Failed { .. }
        ));
        if matches!(event.event, Event::Ready(_)) {
            break;
        }
    }
    assert_eq!(h.app.view().fallback, None);
}

#[test]
fn a_new_choice_cancels_the_scan_even_when_its_action_must_be_retried() {
    let mut h = Harness::new();
    let (a, release_a) = h.open(&target(1));
    while h.app.submit(Command::ListVolumes) == Submit::Accepted {}
    let next = Command::Open(target(2));
    assert_eq!(h.app.submit(next.clone()), Submit::Full(next.clone()));
    assert!(a.progress.is_cancelled());
    release_a
        .send(Ok(opened(target(1), pair(), false)))
        .unwrap();
    h.until(|event| matches!(event, Event::ActionSpace));
    h.submit(next);
    let (_, release_b) = h.open_call(&target(2));
    release_b
        .send(Ok(opened(target(2), pair(), false)))
        .unwrap();
    assert_eq!(h.ready().target, Some(target(2)));
}

#[test]
fn cancelling_the_first_scan_returns_to_the_volume_choice() {
    let mut h = Harness::new();
    h.submit(Command::ListVolumes);
    h.until(|event| matches!(event, Event::Volumes { .. }));
    let (scan, release) = h.open(&target(1));
    h.app.cancel();
    assert!(scan.progress.is_cancelled());
    release.send(Ok(opened(target(1), pair(), false))).unwrap();
    let view = h.until(|event| matches!(event, Event::Phase(Phase::Choose)));
    assert_eq!(view.target, None);
    assert!(view.page.is_none());
    assert!(view.elevated);
    assert_eq!(view.error, None);
}

#[test]
fn cancelling_a_refresh_with_the_tree_kept_leaves_rows_usable() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), false))).unwrap();
    let before = h.ready().page.unwrap();
    let (scan, release) = h.refresh();
    assert!(h.app.view().previous);
    h.app.cancel();
    assert!(scan.progress.is_cancelled());
    release.send(Refresh::Cancel(false)).unwrap();
    let view = h.until(|event| matches!(event, Event::RefreshCancelled { .. }));
    assert_eq!(view.page.unwrap(), before);
    assert!(!view.previous);
    assert_eq!(view.error, None);
    h.submit(Command::SetCurrent(before.rows[1].key));
    h.until(|event| matches!(event, Event::Page { .. }));
    assert_eq!(h.app.view().current, Some(before.rows[1].key));
}

#[test]
fn cancelling_a_refresh_keeps_the_rows_when_a_read_error_arrives() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), false))).unwrap();
    let before = h.ready().page;
    let (_, release) = h.refresh();
    h.app.cancel();
    release.send(Refresh::Fail).unwrap();
    let view = h.until(|event| matches!(event, Event::RefreshCancelled { .. }));
    assert_eq!(view.phase, Phase::Ready);
    assert_eq!(view.page, before);
    assert!(!view.previous);
}

#[test]
fn cancelling_a_refresh_with_the_tree_lost_requires_another_scan() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), false))).unwrap();
    h.ready();
    let (scan, release) = h.refresh();
    h.app.cancel();
    assert!(scan.progress.is_cancelled());
    release.send(Refresh::Cancel(true)).unwrap();
    let view = h.until(|event| matches!(event, Event::Failed { .. }));
    assert_eq!(view.error, Some(Problem::RescanRequired));
    assert_eq!(view.target, Some(target(1)));
    assert!(view.page.is_none());
    assert!(view.current.is_none());
    let (_, release) = h.refresh();
    release.send(Refresh::Replace(pair())).unwrap();
    assert_eq!(h.ready().page.unwrap().total, 2);
}

#[test]
fn cancelling_a_retry_after_an_unsuccessful_open_requires_another_scan() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Err(HostError::AccessDenied)).unwrap();
    h.until(|event| matches!(event, Event::Failed { .. }));
    h.submit(Command::Refresh);
    let (_, release) = h.open_call(&target(1));
    h.app.cancel();
    release.send(Err(HostError::Cancelled)).unwrap();
    let view = h.until(|event| matches!(event, Event::Failed { .. } | Event::Phase(Phase::Choose)));
    assert_eq!(view.error, Some(Problem::RescanRequired));
    assert_eq!(view.target, Some(target(1)));
}

#[test]
fn refresh_restores_paths_and_rejects_reused_slots() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    let before = tree(&[
        (2, 1, b"gone", true, 0),
        (3, 1, b"keep", true, 0),
        (4, 2, b"file", false, 1),
        (5, 3, b"gone", false, 1),
        (6, 3, b"stays", false, 1),
    ]);
    release.send(Ok(opened(target(1), before, false))).unwrap();
    h.ready();
    let gone = h.row("gone").key;
    let keep = h.row("keep").key;
    h.submit(Command::SetSort(NAME_DESC));
    h.submit(Command::SetOpen {
        row: gone,
        open: true,
    });
    h.submit(Command::SetOpen {
        row: keep,
        open: true,
    });
    let open = h.until(|event| matches!(event, Event::Page { page, .. } if page.total == 5));
    let child = open
        .page
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .find(|row| row.depth == 1 && row.cells.name == "gone")
        .unwrap()
        .key;
    h.submit(Command::SetCurrent(child));
    h.until(|event| matches!(event, Event::Page { current, .. } if *current == Some(child)));

    let (_, release) = h.refresh();
    let after = tree(&[
        (2, 1, b"new", true, 0),
        (3, 1, b"keep", true, 0),
        (4, 2, b"file", false, 1),
        (6, 3, b"stays", false, 1),
    ]);
    release.send(Refresh::Replace(after)).unwrap();
    let view = h.ready();
    let new = h.row("new");
    let keep_again = h.row("keep");
    assert_eq!(view.current, Some(keep_again.key));
    assert!(keep_again.open);
    assert!(!new.open);
    let page = view.page.unwrap();
    assert_eq!(page.generation, open.page.unwrap().generation + 1);
    assert_eq!(page.rows[0].cells.name, "new");
    h.submit(Command::SetOpen {
        row: gone,
        open: true,
    });
    h.submit(Command::SetCurrent(gone));
    h.submit(Command::ListVolumes);
    let view = h.until(|event| matches!(event, Event::Volumes { .. }));
    assert_eq!(view.page.unwrap(), page);
    assert_eq!(view.current, Some(keep_again.key));
}

#[test]
fn a_failed_save_leaves_the_first_page_available() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    let save = h.save();
    let view = h.until(|event| matches!(event, Event::Phase(Phase::Saving)));
    assert_eq!(view.page.unwrap().total, 2);
    h.submit(Command::ListVolumes);
    save.send(Err(HostError::SaveFailed("test error".into())))
        .unwrap();
    let view = h.until(|event| {
        matches!(
            event,
            Event::SaveFinished {
                warning: Some(_),
                ..
            }
        )
    });
    assert_eq!(view.warning, Some(Warning::SaveFailed));
    assert_eq!(view.page.unwrap().total, 2);
    let (_, release) = h.refresh();
    release.send(Refresh::Keep).unwrap();
    h.save().send(Ok(())).unwrap();
    let view = h.until(|event| matches!(event, Event::SaveFinished { warning: None, .. }));
    assert_eq!(view.warning, None);
    assert_eq!(view.scan.unwrap().saved_at, Some(42));
}

#[test]
fn pending_interaction_is_served_before_saving() {
    let mut h = Harness::new();
    let (_, open) = h.open(&target(1));
    h.submit(Command::Viewport(Viewport { first: 0, limit: 1 }));
    h.submit(Command::SetSort(NAME_DESC));
    open.send(Ok(opened(target(1), pair(), true))).unwrap();
    let save = h.save();
    let view = h.until(|event| matches!(event, Event::Phase(Phase::Saving)));
    let page = view.page.unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].cells.name, "z");
    save.send(Ok(())).unwrap();
}

#[test]
fn an_unchanged_sort_does_not_publish_a_second_page() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    h.submit(Command::SetSort(SortOrder::default()));
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    let save = h.save();
    save.send(Ok(())).unwrap();
    assert_eq!(h.formatted.load(Ordering::Relaxed), 2);
}

#[test]
fn a_save_failure_from_an_old_session_is_ignored() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    let save = h.save();
    h.submit(Command::Open(target(2)));
    save.send(Err(HostError::SaveFailed("old scan".into())))
        .unwrap();
    let (_, release) = h.open_call(&target(2));
    release.send(Ok(opened(target(2), pair(), false))).unwrap();
    loop {
        let event = h.event();
        assert_eq!(event.session, 2);
        assert!(!matches!(event.event, Event::SaveFinished { .. }));
        if matches!(event.event, Event::Ready(_)) {
            break;
        }
    }
    assert_eq!(h.app.view().warning, None);
}

#[test]
fn full_queue_keeps_actions_in_order_and_wakes_for_a_retry() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    let save = h.save();
    h.until(|event| matches!(event, Event::Phase(Phase::Saving)));
    let open = Command::SetSort(NAME_DESC);
    h.submit(Command::SetSort(SortOrder::default()));
    h.submit(open.clone());
    let retry = Command::ListVolumes;
    loop {
        match h.app.submit(retry.clone()) {
            Submit::Accepted => {}
            Submit::Full(command) => {
                assert_eq!(command, retry);
                break;
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }
    save.send(Ok(())).unwrap();
    h.until(|event| matches!(event, Event::ActionSpace));
    h.submit(Command::SetSort(SortOrder::default()));
    h.until(|event| matches!(event, Event::Page { page, .. } if page.revision == 2));
    assert_eq!(h.app.view().page.unwrap().rows[0].cells.name, "a");
}

#[test]
fn only_the_latest_waiting_viewport_is_served() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    let save = h.save();
    h.until(|event| matches!(event, Event::Phase(Phase::Saving)));
    for first in [0, 0, 1] {
        h.submit(Command::Viewport(Viewport { first, limit: 1 }));
    }
    save.send(Ok(())).unwrap();
    let view = h.until(|event| matches!(event, Event::Page { .. }));
    let page = view.page.unwrap();
    assert_eq!(page.first, 1);
    assert_eq!(page.rows[0].cells.name, "z");
    assert_eq!(h.formatted.load(Ordering::Relaxed), 3);
}

#[test]
fn drop_returns_with_the_host_still_stuck() {
    let mut h = Harness::new();
    let (scan, release) = h.open(&target(1));
    let Harness { app, calls, .. } = h;
    drop(app);
    assert!(scan.progress.is_cancelled());
    release.send(Err(HostError::Cancelled)).unwrap();
    assert!(matches!(calls.recv().unwrap(), Call::Dropped));
}

#[test]
fn a_host_panic_is_an_error_and_wakes_the_window() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    drop(release);
    let view = h.until(|event| matches!(event, Event::Stopped));
    assert_eq!(view.phase, Phase::Error);
    assert_eq!(view.error, Some(Problem::WorkerStopped));
    assert_eq!(h.app.submit(Command::ListVolumes), Submit::Closed);
}

#[test]
fn a_refresh_error_keeps_the_old_page_with_row_actions_suspended() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), false))).unwrap();
    let before = h.ready();
    let (_, release) = h.refresh();
    release.send(Refresh::Fail).unwrap();
    let view = h.until(|event| matches!(event, Event::Failed { .. }));
    assert_eq!(view.page, support::suspended(before.page));
    assert!(view.previous);
    let row = view.page.unwrap().rows[1].key;
    h.submit(Command::SetCurrent(row));
    h.submit(Command::ListVolumes);
    assert_eq!(
        h.until(|event| matches!(event, Event::Volumes { .. }))
            .current,
        before.current
    );
}

#[test]
fn queued_row_actions_and_sort_are_applied_before_refresh() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    let before = tree(&[
        (2, 1, b"Foo", true, 0),
        (3, 1, b"foo", true, 0),
        (4, 1, b"\xed\xa0\x80", true, 0),
        (5, 1, b"gone", false, 1),
        (6, 2, b"upper", false, 4),
        (7, 3, b"lower", false, 3),
        (8, 4, b"raw", false, 2),
    ]);
    let gone_slot = before
        .children(before.root())
        .find(|&node| before.name(node) == b"gone")
        .unwrap();
    release.send(Ok(opened(target(1), before, true))).unwrap();
    let save = h.save();
    let original = h.ready().page.unwrap();
    let lower = h.row("foo").key;
    let raw = h.row("<U+D800>").key;
    let gone = h.row("gone").key;
    h.submit(Command::SetSort(NAME_DESC));
    for row in [lower, raw] {
        h.submit(Command::SetOpen { row, open: true });
    }
    h.submit(Command::SetCurrent(lower));
    h.submit(Command::Refresh);
    save.send(Ok(())).unwrap();
    let Call::Refresh(_, release) = h.calls.recv().unwrap() else {
        panic!("expected a refresh");
    };
    release
        .send(Refresh::Apply {
            reused: gone_slot,
            changes: vec![
                Change::Remove { file_id: 5 },
                Change::Set(OwnedRecord {
                    file_id: 9,
                    links: vec![OwnedLink {
                        parent_id: 1,
                        name: b"new".to_vec(),
                    }],
                    logical: 1,
                    allocated: 1,
                    modified: 0,
                    flags: Flags::default(),
                }),
            ],
        })
        .unwrap();
    let view = h.ready();
    let page = view.page.unwrap();
    assert_eq!(page.generation, original.generation + 1);
    assert_eq!(
        page.rows
            .iter()
            .map(|r| r.cells.name.as_str())
            .collect::<Vec<_>>(),
        ["<U+D800>", "raw", "new", "foo", "lower", "Foo"],
    );
    assert!(!h.row("Foo").open);
    assert!(h.row("foo").open);
    assert!(h.row("<U+D800>").open);
    assert_eq!(view.current, Some(h.row("foo").key));
    let new = h.row("new").key;
    assert_ne!(new, gone);
    h.submit(Command::SetCurrent(gone));
    h.submit(Command::ListVolumes);
    h.until(|event| matches!(event, Event::Volumes { .. }));
    h.submit(Command::Viewport(Viewport { first: 0, limit: 6 }));
    let view = h.until(|event| matches!(event, Event::Page { .. }));
    assert_eq!(view.current, Some(h.row("foo").key));
}

#[test]
fn a_new_choice_keeps_queued_sort_changes() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    let save = h.save();
    h.ready();
    h.submit(Command::SetSort(NAME_DESC));
    h.submit(Command::Open(target(2)));
    save.send(Ok(())).unwrap();
    let (_, release) = h.open_call(&target(2));
    release.send(Ok(opened(target(2), pair(), false))).unwrap();
    assert_eq!(h.ready().page.unwrap().rows[0].cells.name, "z");
}

#[test]
fn a_refresh_error_with_the_tree_lost_keeps_its_reason() {
    use unhoard_app::text::{Locale, TextKey, text};

    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), false))).unwrap();
    h.ready();
    for (error, problem) in [
        (HostError::AccessDenied, Problem::AccessDenied),
        (HostError::NotFound, Problem::NotFound),
    ] {
        let (_, release) = h.refresh();
        release.send(Refresh::LoseTree(Err(error))).unwrap();
        let view = h.until(|event| matches!(event, Event::Failed { .. }));
        assert_eq!(view.error, Some(problem));
        assert!(view.page.is_none() && view.scan.is_none() && view.current.is_none());
        assert!(!view.previous);
        assert_eq!(view.target, Some(target(1)));
        for locale in [Locale::En, Locale::It] {
            let message = view.problem_text(locale).unwrap();
            assert!(message.starts_with(&text(locale, TextKey::Problem(problem))));
            assert!(message.ends_with(&text(locale, TextKey::NoScanToShow)));
        }
    }
    let (_, release) = h.refresh();
    release.send(Refresh::LoseTree(Ok(()))).unwrap();
    let view = h.until(|event| matches!(event, Event::Failed { .. }));
    assert_eq!(view.error, Some(Problem::RescanRequired));
    let (_, release) = h.refresh();
    release.send(Refresh::Replace(pair())).unwrap();
    assert_eq!(h.ready().page.unwrap().total, 2);
}

#[test]
fn cancelled_refresh_restores_the_previous_messages_and_rows() {
    let mut h = Harness::new();
    h.submit(Command::ListVolumes);
    h.until(|event| matches!(event, Event::Volumes { .. }));
    let (scan, release) = h.open(&target(1));
    scan.fallback
        .send(HostError::ReadFailed("initial".into()))
        .unwrap();
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    h.save()
        .send(Err(HostError::SaveFailed("test error".into())))
        .unwrap();
    let mut before = h.until(|event| matches!(event, Event::SaveFinished { .. }));
    assert_eq!(before.warning, Some(Warning::SaveFailed));
    assert_eq!(before.fallback, Some(Problem::ReadFailed));
    for after_error in [false, true] {
        if after_error {
            let (_, release) = h.refresh();
            release.send(Refresh::Fail).unwrap();
            before = h.until(|event| matches!(event, Event::Failed { .. }));
            assert_eq!(before.error, Some(Problem::ReadFailed));
            assert_eq!(before.warning, Some(Warning::SaveFailed));
            assert_eq!(before.fallback, Some(Problem::ReadFailed));
        }
        let (scan, release) = h.refresh();
        scan.fallback.send(HostError::AccessDenied).unwrap();
        h.app.cancel();
        release.send(Refresh::Cancel(false)).unwrap();
        h.submit(Command::ListVolumes);
        let view = h.until(|event| matches!(event, Event::Volumes { .. }));
        before.session += 1;
        assert_eq!(view, before);
    }
    h.submit(Command::SetCurrent(h.row("z").key));
    let (_, release) = h.refresh();
    release.send(Refresh::Keep).unwrap();
    assert_eq!(h.ready().current, Some(h.row("a").key));
}

#[test]
fn a_cancelled_refresh_republishes_a_page_the_window_missed() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    let folders = tree(&[
        (2, 1, b"foo", true, 0),
        (3, 2, b"child", false, 1),
        (4, 1, b"z", false, 0),
    ]);
    release.send(Ok(opened(target(1), folders, true))).unwrap();
    let save = h.save();
    h.until(|event| matches!(event, Event::Phase(Phase::Saving)));
    h.clear_wakes();
    let foo = h.row("foo");
    let current = h.row("z").key;
    h.submit(Command::SetOpen {
        row: foo.key,
        open: true,
    });
    h.submit(Command::SetCurrent(current));
    save.send(Ok(())).unwrap();
    h.wait_for_wake(); // SaveFinished
    h.wait_for_wake(); // Page
    let view = h.until(|event| matches!(event, Event::SaveFinished { .. }));
    assert_eq!(view.phase, Phase::Ready);
    assert_eq!(view.current, Some(foo.key));
    assert!(!h.row("foo").open);

    let (_, release) = h.refresh();
    h.app.cancel();
    release.send(Refresh::Cancel(false)).unwrap();
    let view = h.until(|event| matches!(event, Event::RefreshCancelled { .. }));
    assert!(h.row("foo").open);
    assert_eq!(view.current, Some(current));
}

#[test]
fn a_cancelled_refresh_keeps_the_save_result_from_the_previous_session() {
    let mut results = Vec::new();
    for result in [Ok(()), Err(HostError::SaveFailed("test error".into()))] {
        let mut h = Harness::new();
        let (_, release) = h.open(&target(1));
        release.send(Ok(opened(target(1), pair(), true))).unwrap();
        let save = h.save();
        let view = h.until(|event| matches!(event, Event::Phase(Phase::Saving)));
        assert_eq!(view.warning, None);
        assert_eq!(view.scan.unwrap().saved_at, None);
        h.submit(Command::Refresh);
        save.send(result).unwrap();
        let Call::Refresh(_, release) = h.calls.recv().unwrap() else {
            panic!("expected a refresh");
        };
        h.app.cancel();
        release.send(Refresh::Cancel(false)).unwrap();
        let view = h.until(|event| matches!(event, Event::RefreshCancelled { .. }));
        results.push((view.scan.unwrap().saved_at, view.warning));
    }
    assert_eq!(
        results,
        [(Some(42), None), (None, Some(Warning::SaveFailed))]
    );
}

#[test]
fn a_failed_refresh_shows_the_notices_of_the_scan_it_kept() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    h.save()
        .send(Err(HostError::SaveFailed("test error".into())))
        .unwrap();
    let before = h.until(|event| matches!(event, Event::SaveFinished { .. }));
    assert_eq!(before.warning, Some(Warning::SaveFailed));
    assert_eq!(before.fallback, None);

    let (scan, release) = h.refresh();
    scan.fallback.send(HostError::AccessDenied).unwrap();
    h.until(|event| matches!(event, Event::Fallback(Problem::AccessDenied)));
    release.send(Refresh::Fail).unwrap();
    let kept = h.until(|event| matches!(event, Event::Failed { .. }));
    assert_eq!(kept.error, Some(Problem::ReadFailed));
    assert_eq!(kept.page, support::suspended(before.page));
    assert!(kept.previous);

    let (scan, release) = h.refresh();
    scan.fallback.send(HostError::AccessDenied).unwrap();
    h.until(|event| matches!(event, Event::Fallback(Problem::AccessDenied)));
    release
        .send(Refresh::LoseTree(Err(HostError::ReadFailed(
            "test error".into(),
        ))))
        .unwrap();
    let lost = h.until(|event| matches!(event, Event::Failed { .. }));
    assert!(lost.page.is_none() && lost.no_scan_to_show);

    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), false))).unwrap();
    h.ready();
    let (scan, release) = h.refresh();
    scan.fallback.send(HostError::AccessDenied).unwrap();
    h.until(|event| matches!(event, Event::Fallback(Problem::AccessDenied)));
    drop(release);
    let stopped = h.until(|event| matches!(event, Event::Stopped));
    assert_eq!(stopped.error, Some(Problem::WorkerStopped));
    assert!(stopped.previous);

    assert_eq!(
        [
            (kept.warning, kept.fallback),
            (lost.warning, lost.fallback),
            (stopped.warning, stopped.fallback),
        ],
        [
            (Some(Warning::SaveFailed), None),
            (None, None),
            (None, None)
        ],
    );
}

#[test]
fn a_viewport_requested_before_refresh_carries_over() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    let save = h.save();
    assert_eq!(h.ready().page.unwrap().first, 0);
    h.submit(Command::Viewport(Viewport { first: 1, limit: 1 }));
    h.submit(Command::Refresh);
    save.send(Ok(())).unwrap();
    let Call::Refresh(_, release) = h.calls.recv().unwrap() else {
        panic!("expected a refresh");
    };
    release.send(Refresh::Keep).unwrap();
    let page = h.ready().page.unwrap();
    assert_eq!(page.first, 1);
    assert_eq!(page.rows[0].cells.name, "z");
}

#[test]
fn row_actions_during_refresh_are_ignored_even_if_it_is_cancelled() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    let folders = tree(&[
        (2, 1, b"foo", true, 0),
        (3, 2, b"child", false, 1),
        (4, 1, b"z", false, 0),
    ]);
    release.send(Ok(opened(target(1), folders, false))).unwrap();
    let before = h.ready();
    let foo = h.row("foo").key;
    let z = h.row("z").key;

    let (_, release) = h.refresh();
    let open = h.app.submit(Command::SetOpen {
        row: foo,
        open: true,
    });
    let current = h.app.submit(Command::SetCurrent(z));
    h.app.cancel();
    release.send(Refresh::Cancel(false)).unwrap();
    let after = h.until(|event| matches!(event, Event::RefreshCancelled { .. }));
    assert_eq!([open, current], [Submit::Ignored, Submit::Ignored]);
    assert_eq!(after.page, before.page);
    assert_eq!(after.current, before.current);
}

#[test]
fn a_volume_listing_survives_a_session_change() {
    let mut h = Harness::new();
    let (_, release) = h.open(&target(1));
    release.send(Ok(opened(target(1), pair(), true))).unwrap();
    let save = h.save();
    assert!(!h.ready().elevated);
    h.submit(Command::ListVolumes);
    h.submit(Command::Refresh);
    save.send(Ok(())).unwrap();
    let Call::Refresh(_, release) = h.calls.recv().unwrap() else {
        panic!("expected a refresh");
    };
    let envelope = h.app.try_event().expect("volume listing");
    assert!(matches!(envelope.event, Event::Volumes { .. }));
    assert_eq!(envelope.session, h.app.view().session);
    assert!(h.app.view().elevated);
    release.send(Refresh::Keep).unwrap();
    h.ready();
}
