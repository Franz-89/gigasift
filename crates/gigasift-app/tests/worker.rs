#[path = "worker/advice.rs"]
mod advice;
#[path = "worker/duplicates.rs"]
mod duplicates;
#[path = "worker/map.rs"]
mod map;
#[path = "worker/programs.rs"]
mod programs;
#[path = "worker/settings.rs"]
mod settings;
#[path = "worker/shrink.rs"]
mod shrink;
#[path = "worker/suggest.rs"]
mod suggest;
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use gigasift_actions::{NoZip, Reason};
use gigasift_app::host::HostError;
use gigasift_app::removal::{
    ArchiveProblem, FollowUp, RemovalMode, ReviewKind, ReviewPage, ReviewRefusal, ReviewRow,
    ZipSpaceWarning,
};
use gigasift_app::{
    CheckState, Command, Event, JournalPage, Phase, Problem, SortColumn, SortOrder, Submit,
    Viewport, Warning,
};
use gigasift_core::change::{Change, OwnedLink, OwnedRecord};
use gigasift_core::record::Flags;
use support::{Call, Harness, Refresh, opened, pair, target, tree};

const NAME_DESC: SortOrder = SortOrder {
    column: SortColumn::Name,
    descending: true,
};

fn check_rows(h: &mut Harness, names: &[&str]) {
    for name in names {
        let row = h.row(name).key;
        h.submit(Command::ToggleChecked {
            row,
            make_current: false,
        });
    }
    h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == names.len() as u64));
}

fn request_review(h: &mut Harness, mode: RemovalMode) {
    h.submit(Command::Review {
        generation: h.app.view().scan.unwrap().generation,
        mode,
        limit: 24,
        row_if_empty: None,
    });
}

fn review_page(h: &mut Harness) -> ReviewPage {
    h.until(|event| matches!(event, Event::ReviewPage(_)))
        .review
        .unwrap()
}

fn worker_fence(h: &mut Harness) {
    h.submit(Command::ListVolumes);
    h.until(|event| matches!(event, Event::Volumes { .. }));
}

fn open_and_check(h: &mut Harness, entries: &[(u64, u64, &[u8], bool, u64)], names: &[&str]) {
    let choice = target(1);
    h.open(&choice)
        .1
        .send(Ok(opened(choice, tree(entries), false)))
        .unwrap();
    h.ready();
    check_rows(h, names);
}

#[test]
fn partial_result_refreshes_the_tree_even_after_cancel() {
    for fail in [false, true] {
        let mut h = Harness::with_result();
        open_and_check(
            &mut h,
            &[
                (2, 1, b"binned", false, 8192),
                (3, 1, b"aside", true, 0),
                (4, 3, b"child", false, 4096),
                (5, 1, b"untouched", false, 20480),
            ],
            &["binned", "aside"],
        );
        assert_eq!(h.app.view().scan.unwrap().allocated, 32768);
        let old = h.row("aside").key;
        h.submit(Command::SetOpen {
            row: old,
            open: true,
        });
        h.until(|event| matches!(event, Event::Page { page, .. } if page.total == 4));
        request_review(&mut h, RemovalMode::Recycle);
        let id = review_page(&mut h).id;
        h.submit(Command::AnswerReview { id, accept: true });
        let Call::ExecutedResult(action, finish) =
            h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected execution");
        };
        h.submit(Command::Cancel);
        assert!(action.is_cancelled());
        finish
            .send(Ok(gigasift_app::removal::RemovalResult {
                in_bin: 8192,
                completed: 1,
                undone: 1,
                cancelled: true,
                executed: true,
                rows: vec![
                    gigasift_app::removal::ResultItem::status(
                        vec![b"root".to_vec(), b"binned".to_vec()],
                        &gigasift_actions::Status::InBin,
                    ),
                    gigasift_app::removal::ResultItem::status(
                        vec![b"root".to_vec(), b"aside".to_vec()],
                        &gigasift_actions::Status::SetAside(gigasift_actions::NoBin::Full),
                    ),
                ],
                ..Default::default()
            }))
            .unwrap();
        let view = h.until(|event| matches!(event, Event::ReviewFinished { .. }));
        let result = view.result.unwrap();
        assert_eq!((result.summary.in_bin, result.summary.freed), (8192, 0));
        assert_eq!(
            (result.rows[0].name.as_str(), result.rows[1].name.as_str()),
            ("aside", "binned")
        );
        assert!(result.rows[0].detail.contains("full"));
        assert_eq!(view.phase, Phase::Refreshing);
        assert_eq!(h.app.submit(Command::Refresh), Submit::Ignored);
        let Call::Refresh(signals, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected the post-action refresh");
        };
        assert!(!Arc::ptr_eq(&signals.progress, &action));
        assert!(!signals.progress.is_cancelled());
        finish
            .send(if fail {
                Refresh::Fail
            } else {
                Refresh::Replace(tree(&[
                    (6, 1, b"aside", true, 0),
                    (7, 6, b"child", false, 4096),
                    (5, 1, b"untouched", false, 20480),
                ]))
            })
            .unwrap();
        let view = h.until(|event| matches!(event, Event::Ready(_) | Event::Failed { .. }));
        let result = view.result.unwrap();
        assert_eq!((result.summary.in_bin, result.summary.freed), (8192, 0));
        assert_eq!(view.selection.count, 0);
        assert_eq!(
            h.app.submit(Command::AnswerReview { id, accept: true }),
            Submit::Ignored
        );
        h.submit(Command::CloseResult(id));
        worker_fence(&mut h);
        assert!(matches!(h.calls.try_recv(), Ok(Call::ResultClosed)));
        assert!(h.calls.try_recv().is_err(), "only one refresh");
        if fail {
            assert!(view.previous);
            assert!(
                view.page
                    .unwrap()
                    .rows
                    .iter()
                    .all(|row| row.check == CheckState::Unavailable)
            );
        } else {
            assert_ne!(h.row("aside").key.parts().0, old.parts().0);
            assert!(h.row("aside").open);
            assert_eq!(h.row("aside").allocated, 4096);
            assert_eq!(h.row("child").cells.name, "child");
            assert!(
                view.page
                    .unwrap()
                    .rows
                    .iter()
                    .all(|row| row.cells.name != "binned")
            );
        }
        let _ = h.app.submit(Command::ToggleChecked {
            row: old,
            make_current: false,
        });
        worker_fence(&mut h);
        assert_eq!(h.app.view().selection.count, 0);
    }
}

#[test]
fn the_refresh_after_an_action_stops_on_cancel_and_on_closing() {
    #[derive(Clone, Copy, PartialEq)]
    enum Stop {
        Cancel,
        Close,
        CloseBeforeTheResultArrives,
    }
    for stop in [Stop::Cancel, Stop::Close, Stop::CloseBeforeTheResultArrives] {
        let mut h = Harness::with_result();
        open_and_check(&mut h, &[(2, 1, b"binned", false, 8192)], &["binned"]);
        request_review(&mut h, RemovalMode::Recycle);
        let id = review_page(&mut h).id;
        h.submit(Command::AnswerReview { id, accept: true });
        let Call::ExecutedResult(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected execution");
        };
        finish
            .send(Ok(gigasift_app::removal::RemovalResult {
                executed: true,
                ..Default::default()
            }))
            .unwrap();
        if stop != Stop::CloseBeforeTheResultArrives {
            h.until(|event| matches!(event, Event::ReviewFinished { .. }));
        }
        let Call::Refresh(signals, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected the refresh after the action");
        };
        assert!(!signals.progress.is_cancelled());
        if stop == Stop::Cancel {
            h.app.cancel();
            assert!(signals.progress.is_cancelled());
            finish.send(Refresh::Cancel(false)).unwrap();
            let view = h.until(|event| matches!(event, Event::Failed { .. }));
            assert!(view.previous && view.result.is_some());
        } else {
            drop(h.app);
            let started = std::time::Instant::now();
            while !signals.progress.is_cancelled() {
                assert!(started.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            }
            finish.send(Refresh::Cancel(false)).unwrap();
        }
    }
}

/// Opens a result with both permanent actions, over a list that is up to date.
fn open_result(h: &mut Harness) -> gigasift_app::removal::ReviewId {
    open_and_check(h, &[(2, 1, b"binned", false, 8192)], &["binned"]);
    request_review(h, RemovalMode::Recycle);
    let id = review_page(h).id;
    h.submit(Command::AnswerReview { id, accept: true });
    let Call::ExecutedResult(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected execution");
    };
    let report = gigasift_app::removal::RemovalResult {
        executed: true,
        can_free: 1,
        can_delete: 1,
        in_bin: 8192,
        ..Default::default()
    };
    finish.send(Ok(report)).unwrap();
    let view = h.until(|event| matches!(event, Event::ReviewFinished { .. }));
    assert!(
        !view.can_follow_up(FollowUp::FreeFromBin),
        "still refreshing"
    );
    refreshed(h, Refresh::Keep);
    id
}

fn refreshed(h: &mut Harness, refresh: Refresh) {
    let Call::Refresh(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("expected the refresh after the action");
    };
    finish.send(refresh).unwrap();
    h.until(|event| matches!(event, Event::Ready(_) | Event::Failed { .. }));
}

fn follow_up(result: gigasift_app::removal::ReviewId, follow_up: FollowUp) -> Command {
    Command::FollowUp {
        result,
        follow_up,
        limit: 8,
    }
}

#[test]
fn each_permanent_action_has_its_own_list_and_consent() {
    let mut h = Harness::with_result();
    let result = open_result(&mut h);

    // Left without an answer, the result is as it was.
    h.submit(follow_up(result, FollowUp::FreeFromBin));
    let free = review_page(&mut h);
    assert_eq!(free.kind, ReviewKind::FollowUp(FollowUp::FreeFromBin));
    assert_eq!(h.app.submit(Command::Refresh), Submit::Ignored);
    assert_eq!(h.app.submit(Command::CloseResult(result)), Submit::Ignored);
    h.submit(Command::AnswerReview {
        id: free.id,
        accept: false,
    });
    let view = h.until(|event| matches!(event, Event::ReviewFinished { .. }));
    assert_eq!(view.result.unwrap().summary.in_bin, 8192);

    // The yes to a list that was left is worth nothing for the other one.
    h.submit(follow_up(result, FollowUp::DeleteSetAside));
    let delete = review_page(&mut h);
    assert_ne!(delete.id, free.id);
    let stale = Command::AnswerReview {
        id: free.id,
        accept: true,
    };
    assert_eq!(h.app.submit(stale), Submit::Ignored);
    assert!(h.calls.try_recv().is_err());

    let answer = Command::AnswerReview {
        id: delete.id,
        accept: true,
    };
    h.submit(answer.clone());
    let Call::FollowedUp(FollowUp::DeleteSetAside, finish) =
        h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected the confirmed action");
    };
    let report = gigasift_app::removal::RemovalResult {
        executed: true,
        can_free: 1,
        in_bin: 8192,
        freed: 4096,
        ..Default::default()
    };
    finish.send(Ok(report)).unwrap();
    let view = h.until(|event| matches!(event, Event::ReviewFinished { .. }));
    let page = view.result.unwrap();
    assert_eq!(page.id, result);
    assert_eq!((page.summary.in_bin, page.summary.freed), (8192, 4096));
    refreshed(&mut h, Refresh::Keep);
    assert_eq!(h.app.submit(answer), Submit::Ignored);
    assert_eq!(
        h.app.submit(follow_up(result, FollowUp::DeleteSetAside)),
        Submit::Ignored
    );

    h.submit(Command::CloseResult(result));
    worker_fence(&mut h);
    assert!(matches!(h.calls.try_recv(), Ok(Call::ResultClosed)));
    assert_eq!(
        h.app.submit(follow_up(result, FollowUp::FreeFromBin)),
        Submit::Ignored
    );
}

#[test]
fn a_permanent_action_that_ends_badly_says_so_and_offers_nothing_more() {
    let mut h = Harness::with_result();
    let result = open_result(&mut h);
    h.submit(follow_up(result, FollowUp::FreeFromBin));
    let id = review_page(&mut h).id;
    h.submit(Command::AnswerReview { id, accept: true });
    let Call::FollowedUp(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("expected the confirmed action");
    };
    // The host panics as well when nobody answers it.
    drop(finish);
    let view = h.until(|event| matches!(event, Event::ReviewFinished { .. }));
    let summary = view.result.unwrap().summary;
    assert!(summary.failure.is_some());
    assert_eq!((summary.can_free, summary.can_delete), (0, 0));
    assert!(matches!(
        h.calls.recv_timeout(Duration::from_secs(5)),
        Ok(Call::ResultClosed)
    ));
    refreshed(&mut h, Refresh::Fail);
    assert!(!h.app.view().can_follow_up(FollowUp::DeleteSetAside));
}

#[test]
fn an_old_list_offers_only_what_is_in_the_bin() {
    let mut h = Harness::with_result();
    open_and_check(&mut h, &[(2, 1, b"binned", false, 8192)], &["binned"]);
    request_review(&mut h, RemovalMode::Recycle);
    let id = review_page(&mut h).id;
    h.submit(Command::AnswerReview { id, accept: true });
    let Call::ExecutedResult(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected execution");
    };
    finish
        .send(Ok(gigasift_app::removal::RemovalResult {
            executed: true,
            can_free: 1,
            can_delete: 1,
            ..Default::default()
        }))
        .unwrap();
    refreshed(&mut h, Refresh::Fail);
    let view = h.app.view();
    assert!(view.can_follow_up(FollowUp::FreeFromBin));
    assert!(!view.can_follow_up(FollowUp::DeleteSetAside));
}

#[test]
fn history_shows_unfinished_entries_and_damaged_lines() {
    fn page(h: &mut Harness, command: Command) -> JournalPage {
        h.submit(command);
        let page = std::cell::RefCell::new(None);
        h.until(|event| {
            if let Event::JournalPage(shown) = event {
                page.replace(Some(shown.clone()));
            }
            page.borrow().is_some()
        });
        page.into_inner().unwrap()
    }

    let mut h = Harness::with_result();
    let first = page(&mut h, Command::Journal { limit: 1 });
    assert_eq!((first.total, first.damaged, first.failed), (2, 1, false));
    let [unfinished] = &first.rows[..] else {
        panic!("one row asked for");
    };
    assert_eq!(unfinished.name, "a<U+202E>b");
    assert_eq!(
        unfinished.action,
        "Permanent deletion · Outcome not recorded"
    );
    let id = first.id;
    let viewport = Viewport { first: 1, limit: 9 };
    let all = page(&mut h, Command::JournalPage { id, viewport });
    assert_eq!((all.first, all.rows.len()), (0, 2));
    assert_eq!(all.rows[1].name, "older");
    assert!(all.rows[1].action.contains("Not carried out"));
    assert!(all.rows[1].detail.contains("full"));

    // Every opening reads again, under an id of its own.
    h.submit(Command::CloseJournal(id));
    let again = page(&mut h, Command::Journal { limit: 0 });
    assert_ne!(again.id, id);
    h.submit(Command::JournalPage { id, viewport });
    let viewport = Viewport { first: 0, limit: 2 };
    let id = again.id;
    assert_eq!(page(&mut h, Command::JournalPage { id, viewport }).id, id);

    // A journal that does not exist holds nothing.
    let nothing = JournalPage::new(
        gigasift_app::text::Locale::It,
        id,
        &Ok(Default::default()),
        viewport,
        |_| None,
    );
    assert_eq!((nothing.total, nothing.failed), (0, false));
    let mut h = Harness::with_wide_review();
    assert!(page(&mut h, Command::Journal { limit: 1 }).failed);
}

#[test]
fn zip_result_reports_the_archive_separately_from_the_original() {
    use gigasift_actions::{NoBin, Skip, Status};
    use gigasift_app::removal::{RemovalResult, ResultItem};
    use std::path::PathBuf;

    for moved in [true, false] {
        let mut h = Harness::with_result();
        open_and_check(&mut h, &[(2, 1, b"folder", true, 8192)], &["folder"]);
        request_review(&mut h, RemovalMode::Zip);
        let id = review_page(&mut h).id;
        h.submit(Command::AnswerReview { id, accept: true });
        let Call::ExecutedResult(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected execution");
        };
        let status = if moved {
            Status::InBin
        } else {
            Status::Skipped(Skip::NoBin(NoBin::Full))
        };
        let mut item = ResultItem::status(vec![b"root".to_vec(), b"folder".to_vec()], &status);
        item.archive = Some(PathBuf::from("folder.zip"));
        finish
            .send(Ok(RemovalResult {
                in_bin: if moved { 8192 } else { 0 },
                written: 2048,
                completed: u64::from(moved),
                undone: u64::from(!moved),
                executed: true,
                rows: vec![item],
                ..Default::default()
            }))
            .unwrap();
        let view = h.until(|event| matches!(event, Event::ReviewFinished { .. }));
        let page = view.result.unwrap();
        assert_eq!(
            (
                page.summary.in_bin,
                page.summary.freed,
                page.summary.written
            ),
            (if moved { 8192 } else { 0 }, 0, 2048)
        );
        assert!(page.rows[0].detail.contains("folder.zip"));
        if !moved {
            assert!(page.rows[0].detail.contains("full"));
        }
        let Call::Refresh(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("expected the post-action refresh");
        };
        let mut entries: Vec<(u64, u64, &[u8], bool, u64)> =
            vec![(3, 1, b"folder.zip", false, 2048)];
        entries.extend((!moved).then_some((2, 1, &b"folder"[..], true, 8192)));
        finish.send(Refresh::Replace(tree(&entries))).unwrap();
        let view = h.ready();
        assert_eq!(
            view.page
                .unwrap()
                .rows
                .iter()
                .filter(|row| row.cells.name == "folder.zip")
                .count(),
            1
        );
        h.submit(Command::CloseResult(id));
    }
}

#[test]
fn result_refresh_reruns_the_query_at_the_same_scroll_position() {
    let mut h = Harness::with_result();
    let names = (0..12)
        .map(|id| format!("match-{id:02}"))
        .collect::<Vec<_>>();
    let entries = names
        .iter()
        .enumerate()
        .map(|(index, name)| (index as u64 + 2, 1, name.as_bytes(), false, 8192))
        .collect::<Vec<_>>();
    open_and_check(&mut h, &entries, &["match-00"]);
    h.submit(Command::Search {
        query: "match-".into(),
    });
    h.until(|event| matches!(event, Event::Search { state, .. } if !state.running));
    let viewport = Viewport { first: 5, limit: 4 };
    h.submit(Command::Viewport(viewport));
    h.until(|event| matches!(event, Event::Page { page, .. } if page.first == 5));
    request_review(&mut h, RemovalMode::Recycle);
    let id = review_page(&mut h).id;
    h.submit(Command::AnswerReview { id, accept: true });
    let Call::ExecutedResult(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected execution");
    };
    finish
        .send(Ok(gigasift_app::removal::RemovalResult {
            executed: true,
            completed: 1,
            in_bin: 8192,
            ..Default::default()
        }))
        .unwrap();
    h.until(|event| matches!(event, Event::ReviewFinished { .. }));
    let Call::Refresh(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("expected the post-action refresh");
    };
    finish.send(Refresh::Replace(tree(&entries[1..]))).unwrap();
    h.ready();
    h.submit(Command::CloseResult(id));
    let view = h.until(|event| matches!(event, Event::Search { state, .. } if !state.running));
    let page = view.page.unwrap();
    assert_eq!((page.first, page.total, view.selection.count), (5, 11, 0));
    assert_eq!(page.rows[0].cells.name, "match-06");
}

#[test]
fn cancellation_before_the_executor_does_not_refresh() {
    use gigasift_app::removal::{RemovalResult, ResultTitle};
    let mut h = Harness::with_result();
    open_and_check(&mut h, &[(2, 1, b"file", false, 8192)], &["file"]);
    request_review(&mut h, RemovalMode::Recycle);
    let id = review_page(&mut h).id;
    h.submit(Command::AnswerReview { id, accept: true });
    let Call::ExecutedResult(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected confirmation");
    };
    finish
        .send(Ok(RemovalResult {
            cancelled: true,
            undone: 1,
            ..Default::default()
        }))
        .unwrap();
    let view = h.until(|event| matches!(event, Event::ReviewFinished { .. }));
    assert_eq!(view.phase, Phase::Ready);
    assert_eq!(view.result.unwrap().summary.title, ResultTitle::Cancelled);
    worker_fence(&mut h);
    assert!(h.calls.try_recv().is_err());
}

#[test]
fn zip_review_keeps_preflight_refusals_beside_accepted_folders() {
    let mut h = Harness::new();
    open_and_check(
        &mut h,
        &[
            (2, 1, b"taken", true, 0),
            (3, 1, b"TAKEN.ZIP", false, 0),
            (4, 1, b"ready", true, 0),
            (5, 4, b"data", false, 2_097_152),
            (6, 1, b"inner", true, 0),
            (7, 6, b"data", false, 524_288),
        ],
        &["taken", "ready", "inner"],
    );
    request_review(&mut h, RemovalMode::Zip);
    let page = review_page(&mut h);
    assert_eq!((page.total, page.actions), (3, 2));
    assert!(
        matches!(
            page.rows.as_slice(),
            [
                ReviewRow::Item { item: ready, zip_estimate: Some(Ok(524_288)) },
                ReviewRow::Item { item: unknown, zip_estimate: Some(Err(ArchiveProblem::InUse(in_use))) },
                ReviewRow::Refused { path: Some(taken), reason: ReviewRefusal::ZipExists },
            ] if unknown.path.last().unwrap() == b"inner" && in_use == std::path::Path::new("inner")
                && ready.path.last().unwrap() == b"ready" && taken.last().unwrap() == b"taken"
        ),
        "{:?}",
        page.rows
    );
    assert_eq!(page.summary.gross_space, 2_621_440);
    assert_eq!(page.summary.net_space, 1_572_864);
    assert_eq!(page.summary.shared_groups, 0);
    assert!(!page.summary.all_names);
    assert_eq!(
        page.summary.zip_space_warnings,
        [ZipSpaceWarning {
            root: "volume".into(),
            free: 537_971_915,
            needed: 537_971_916,
        }]
    );
}

#[test]
fn going_back_during_an_estimate_cancels_preparation() {
    let mut h = Harness::with_blocked_estimate(|_| {});
    open_and_check(&mut h, &[(2, 1, b"folder", true, 0)], &["folder"]);
    request_review(&mut h, RemovalMode::Zip);
    let Call::Estimating(progress, release) =
        h.calls.recv_timeout(Duration::from_secs(15)).unwrap()
    else {
        panic!("expected an estimate");
    };
    h.submit(Command::Cancel);
    release.send(()).unwrap();
    assert!(matches!(
        h.event().event,
        Event::ReviewFinished {
            result: Ok(None),
            ..
        }
    ));
    let view = h.app.view();
    assert!(progress.is_cancelled());
    assert_eq!(view.selection.count, 1);
    assert!(view.review.is_none());
    assert!(view.error.is_none());
    worker_fence(&mut h);
    assert!(h.calls.try_recv().is_err());
}

#[test]
fn consent_blocks_new_work_before_review_started_is_read() {
    consent_blocks_new_work(false);
}

#[test]
fn consent_blocks_new_work_after_review_started_is_read() {
    consent_blocks_new_work(true);
}

fn consent_blocks_new_work(read_started: bool) {
    let (blocked, hit) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let arm = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&arm);
    let mut h = Harness::with_hooks(
        || {},
        move |_| {
            if gate.swap(false, Ordering::AcqRel) {
                blocked.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(15)).unwrap();
            }
        },
    );
    open_and_check(&mut h, &[(2, 1, b"folder", true, 0)], &["folder"]);
    request_review(&mut h, RemovalMode::Recycle);
    let id = review_page(&mut h).id;
    let before = h.app.view();
    h.settle();
    arm.store(true, Ordering::Release);
    h.submit(Command::AnswerReview { id, accept: true });
    hit.recv_timeout(Duration::from_secs(15)).unwrap();
    if read_started {
        assert_eq!(h.event().event, Event::ReviewStarted { id });
    }

    let commands = [
        Command::Review {
            generation: before.scan.unwrap().generation,
            mode: RemovalMode::Zip,
            limit: 24,
            row_if_empty: None,
        },
        Command::Refresh,
        Command::Open(target(2)),
    ];
    let results = commands.clone().map(|command| h.app.submit(command));
    arm.store(true, Ordering::Release);
    release.send(()).unwrap();
    assert_eq!(results, [Submit::Ignored, Submit::Ignored, Submit::Ignored]);
    hit.recv_timeout(Duration::from_secs(15)).unwrap();
    let results = commands.map(|command| h.app.submit(command));
    release.send(()).unwrap();
    assert_eq!(results, [Submit::Ignored, Submit::Ignored, Submit::Ignored]);
    assert_eq!(h.app.view().session, before.session);
    if !read_started {
        assert_eq!(h.event().event, Event::ReviewStarted { id });
    }
    assert!(matches!(
        h.event().event,
        Event::ReviewFinished {
            id: finished,
            result: Ok(Some(_)),
            refreshing: true,
        } if finished == id
    ));
    assert!(matches!(
        h.calls.try_recv().unwrap(),
        Call::Executed(RemovalMode::Recycle)
    ));
    let Call::Refresh(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("expected the post-action refresh");
    };
    finish.send(Refresh::Keep).unwrap();
    h.ready();
    assert!(h.calls.try_recv().is_err());

    h.submit(Command::CloseResult(id));
}

#[test]
fn refresh_before_consent_is_taken_cancels_the_review() {
    let (blocked, hit) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let arm = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&arm);
    let mut h = Harness::with_blocked_estimate(move |_| {
        if gate.swap(false, Ordering::AcqRel) {
            blocked.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(15)).unwrap();
        }
    });
    open_and_check(&mut h, &[(2, 1, b"folder", true, 0)], &["folder"]);
    request_review(&mut h, RemovalMode::Zip);
    let Call::Estimating(progress, estimate_done) =
        h.calls.recv_timeout(Duration::from_secs(15)).unwrap()
    else {
        panic!("expected an estimate");
    };
    arm.store(true, Ordering::Release);
    estimate_done.send(()).unwrap();
    hit.recv_timeout(Duration::from_secs(15)).unwrap();
    let id = review_page(&mut h).id;
    h.submit(Command::AnswerReview { id, accept: true });
    h.submit(Command::Refresh);
    release.send(()).unwrap();
    let Call::Refresh(_, refresh_done) = h.calls.recv_timeout(Duration::from_secs(15)).unwrap()
    else {
        panic!("expected a refresh before execution");
    };
    refresh_done.send(Refresh::Keep).unwrap();
    assert_eq!(h.ready().selection.count, 0);
    assert!(progress.is_cancelled());
    assert!(h.calls.try_recv().is_err());
}

#[test]
fn a_stale_or_repeated_confirmation_never_executes() {
    let mut h = Harness::new();
    let choice = target(1);
    let folders = || tree(&[(2, 1, b"a", true, 8192), (3, 1, b"z", false, 0)]);
    h.open(&choice)
        .1
        .send(Ok(opened(choice, folders(), false)))
        .unwrap();
    h.ready();
    check_rows(&mut h, &["a", "z"]);

    request_review(&mut h, RemovalMode::Recycle);
    let old = review_page(&mut h);
    let accept = Command::AnswerReview {
        id: old.id,
        accept: true,
    };
    h.refresh().1.send(Refresh::Keep).unwrap();
    assert_eq!(h.app.submit(accept.clone()), Submit::Ignored);
    assert!(h.app.view().review.is_none());
    h.ready();
    check_rows(&mut h, &["a", "z"]);

    request_review(&mut h, RemovalMode::Recycle);
    assert_eq!(h.app.submit(accept), Submit::Ignored);
    let recycle = review_page(&mut h);
    request_review(&mut h, RemovalMode::Zip);
    assert_eq!(
        h.app.submit(Command::AnswerReview {
            id: recycle.id,
            accept: true
        }),
        Submit::Ignored
    );
    let zip = review_page(&mut h);
    assert_ne!(zip.id, recycle.id);
    assert_eq!(
        (zip.kind, zip.total, zip.actions),
        (RemovalMode::Zip.into(), 2, 1)
    );
    assert!(matches!(
        zip.rows.as_slice(),
        [
            ReviewRow::Item { .. },
            ReviewRow::Refused {
                reason: ReviewRefusal::Plan(Reason::CannotZip(NoZip::NotAFolder)),
                ..
            }
        ]
    ));
    assert_eq!(
        h.app.submit(Command::AnswerReview {
            id: recycle.id,
            accept: true
        }),
        Submit::Ignored
    );
    h.submit(Command::AnswerReview {
        id: zip.id,
        accept: false,
    });
    h.until(|event| matches!(event, Event::ReviewFinished { .. }));
    assert_eq!(h.app.view().selection.count, 2);
    assert!(h.calls.try_recv().is_err());

    request_review(&mut h, RemovalMode::Zip);
    let zip = review_page(&mut h);
    let answer = Command::AnswerReview {
        id: zip.id,
        accept: true,
    };
    h.submit(answer.clone());
    let _ = h.app.submit(answer.clone());
    let view = h.until(|event| matches!(event, Event::ReviewStarted { .. }));
    assert_eq!(view.selection.count, 0);
    assert!(view.review.is_none());
    h.until(|event| matches!(event, Event::ReviewFinished { .. }));
    assert_eq!(h.app.submit(answer), Submit::Ignored);
    assert!(matches!(
        h.calls.recv_timeout(Duration::from_secs(5)).unwrap(),
        Call::Executed(RemovalMode::Zip)
    ));
    let Call::Refresh(_, finish) = h.calls.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("expected the post-action refresh");
    };
    finish.send(Refresh::Keep).unwrap();
    h.ready();
    worker_fence(&mut h);
    assert!(h.calls.try_recv().is_err());
    assert_eq!(h.app.view().selection.count, 0);
}

#[test]
fn refresh_drive_change_and_restart_clear_the_selection() {
    let mut h = Harness::new();
    h.open(&target(1))
        .1
        .send(Ok(opened(target(1), pair(), false)))
        .unwrap();
    h.ready();
    check_rows(&mut h, &["a", "z"]);
    h.refresh().1.send(Refresh::Keep).unwrap();
    assert_eq!(h.ready().selection.count, 0);

    check_rows(&mut h, &["a", "z"]);
    h.refresh().1.send(Refresh::Fail).unwrap();
    let view = h.until(|event| matches!(event, Event::Failed { .. }));
    assert_eq!(view.selection.count, 0);
    let page = view.page.unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.rows.len(), 2);
    assert!(
        page.rows
            .iter()
            .all(|row| row.check == CheckState::Unavailable)
    );
    let _ = h.app.submit(Command::ToggleChecked {
        row: page.rows[0].key,
        make_current: false,
    });
    assert_eq!(
        h.app.submit(Command::Review {
            generation: page.generation,
            mode: RemovalMode::Recycle,
            limit: 24,
            row_if_empty: None,
        }),
        Submit::Ignored
    );
    worker_fence(&mut h);
    assert_eq!(h.app.view().selection.count, 0);
    assert!(h.app.view().review.is_none());
    assert!(h.calls.try_recv().is_err());

    h.refresh().1.send(Refresh::Keep).unwrap();
    h.ready();
    check_rows(&mut h, &["a", "z"]);
    let (scan, release) = h.refresh();
    h.app.cancel();
    assert!(scan.progress.is_cancelled());
    release.send(Refresh::Cancel(false)).unwrap();
    assert_eq!(
        h.until(|event| matches!(event, Event::RefreshCancelled { .. }))
            .selection
            .count,
        0
    );

    check_rows(&mut h, &["a", "z"]);
    request_review(&mut h, RemovalMode::Recycle);
    let old = review_page(&mut h);
    let (_, release) = h.open(&target(2));
    assert!(h.app.view().review.is_none());
    release.send(Ok(opened(target(2), pair(), false))).unwrap();
    assert_eq!(h.ready().selection.count, 0);
    assert_eq!(
        h.app.submit(Command::AnswerReview {
            id: old.id,
            accept: true
        }),
        Submit::Ignored
    );

    check_rows(&mut h, &["a", "z"]);
    request_review(&mut h, RemovalMode::Recycle);
    let before_restart = review_page(&mut h).id;
    let Harness { app, calls, .. } = h;
    drop(app);
    assert!(matches!(
        calls.recv_timeout(Duration::from_secs(15)).unwrap(),
        Call::Dropped
    ));
    let mut restarted = Harness::new();
    assert_eq!(restarted.app.view().selection.count, 0);
    restarted
        .open(&target(2))
        .1
        .send(Ok(opened(target(2), pair(), false)))
        .unwrap();
    assert_eq!(restarted.ready().selection.count, 0);
    check_rows(&mut restarted, &["a", "z"]);
    request_review(&mut restarted, RemovalMode::Recycle);
    assert_ne!(review_page(&mut restarted).id, before_restart);
    assert_eq!(
        restarted.app.submit(Command::AnswerReview {
            id: before_restart,
            accept: true,
        }),
        Submit::Ignored
    );
    assert!(restarted.calls.try_recv().is_err());
}

#[test]
fn a_large_review_sends_only_the_visible_page() {
    let mut h = Harness::with_wide_review();
    let choice = target(1);
    let entries: Vec<_> = (2..=300_002)
        .map(|id| (id, 1, b"entry".as_slice(), false, id))
        .collect();
    h.open(&choice)
        .1
        .send(Ok(opened(choice, tree(&entries), false)))
        .unwrap();
    h.ready();
    h.submit(Command::Viewport(Viewport {
        first: 0,
        limit: 24,
    }));
    h.until(|event| matches!(event, Event::Page { page, .. } if page.rows.len() == 24));
    check_rows(&mut h, &["entry"]);
    request_review(&mut h, RemovalMode::Recycle);
    let first = review_page(&mut h);
    assert_eq!(
        (first.first, first.total, first.rows.len()),
        (0, 300_001, 24)
    );
    let last = Command::ReviewPage {
        id: first.id,
        viewport: Viewport {
            first: 300_000,
            limit: 24,
        },
    };
    h.submit(last.clone());
    let end = review_page(&mut h);
    assert_eq!(
        (end.first, end.total, end.rows.len()),
        (299_977, 300_001, 24)
    );
    assert!(matches!(end.rows.last(), Some(ReviewRow::Item { item, .. }) if item.space == 300_002));
    assert_eq!(first.summary, end.summary);

    h.app.cancel();
    assert_eq!(h.app.submit(last), Submit::Ignored);
    worker_fence(&mut h);
    assert!(h.app.view().review.is_none());
    assert_eq!(h.app.view().selection.count, 1);
    assert!(h.calls.try_recv().is_err());
}

#[test]
fn a_full_review_queue_wakes_for_pages_and_refresh_without_confirming() {
    let (blocked, hit) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let arm = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&arm);
    let mut h = Harness::with_hooks(
        || {},
        move |_| {
            if gate.swap(false, Ordering::AcqRel) {
                blocked.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(15)).unwrap();
            }
        },
    );
    h.open(&target(1))
        .1
        .send(Ok(opened(target(1), pair(), false)))
        .unwrap();
    h.ready();
    check_rows(&mut h, &["a"]);
    h.settle();
    arm.store(true, Ordering::Release);
    request_review(&mut h, RemovalMode::Recycle);
    hit.recv_timeout(Duration::from_secs(15)).unwrap();
    let id = review_page(&mut h).id;
    let page = Command::ReviewPage {
        id,
        viewport: Viewport {
            first: 0,
            limit: 24,
        },
    };
    for _ in 0..32 {
        h.submit(page.clone());
    }
    assert_eq!(h.app.submit(page.clone()), Submit::Full(page.clone()));
    release.send(()).unwrap();
    h.until(|event| matches!(event, Event::ActionSpace));
    for _ in 0..32 {
        assert_eq!(review_page(&mut h).id, id);
    }

    h.settle();
    arm.store(true, Ordering::Release);
    h.submit(page.clone());
    hit.recv_timeout(Duration::from_secs(15)).unwrap();
    assert_eq!(review_page(&mut h).id, id);
    h.submit(Command::AnswerReview { id, accept: true });
    for _ in 1..32 {
        h.submit(page.clone());
    }
    assert_eq!(h.app.submit(page.clone()), Submit::Full(page));
    assert_eq!(
        h.app.submit(Command::Refresh),
        Submit::Full(Command::Refresh)
    );
    release.send(()).unwrap();
    h.until(|event| matches!(event, Event::ActionSpace));
    h.refresh().1.send(Refresh::Keep).unwrap();
    assert_eq!(h.ready().selection.count, 0);
    assert!(h.app.view().review.is_none());
    assert!(h.calls.try_recv().is_err());
}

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
    use gigasift_app::text::{Locale, TextKey, text};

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
