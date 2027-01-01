//! The two permanent actions after an operation.

#[path = "support/removal_fixture.rs"]
mod removal_fixture;

use std::cell::Cell;

use gigasift_actions::{Choice, Irrevocable, Loss, NoBin, Outcome, Request};
use gigasift_app::removal::{
    FinalItem, FollowUp, FollowUpDetails, RemovalConsent, RemovalError, RemovalMode, RemovalResult,
    ReviewRefusal, ReviewRow, run_follow_up, run_window_removal,
};
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::{Method, Progress, ScanOutcome};
use gigasift_core::snapshot::SnapshotMeta;
use gigasift_core::tree::TreeBuilder;
use removal_fixture::{Disk, TestEngine};

/// The id, the parent and the name of each, with the id that the disk knows it by.
fn scan(entries: &[(u64, u64, &[u8], u64)]) -> ScanOutcome {
    let mut builder = TreeBuilder::new(1, b"root");
    for &(file_id, parent_id, name, like) in entries {
        let state = Disk::state(like);
        builder.add(&Record {
            file_id,
            links: &[Link { parent_id, name }],
            flags: if like == 3 {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
            allocated: state.logical,
            logical: state.logical,
            modified: 0,
        });
    }
    ScanOutcome {
        tree: builder.finish(),
        meta: SnapshotMeta {
            volume_id: 1,
            taken_at: 0,
            cursor: vec![],
        },
        method: Method::FileIndex,
        unreadable: 0,
        unreadable_folders: vec![],
    }
}

struct Trial {
    engine: TestEngine<'static>,
    disk: Disk,
    report: RemovalResult,
    last: Option<Outcome<u64>>,
}

impl Trial {
    fn new(disk: Disk, scan: &ScanOutcome, ids: &[u64]) -> Self {
        let engine = TestEngine::default();
        let requests: Vec<_> = ids
            .iter()
            .map(|&id| Request {
                node: scan.tree.nodes_of(id)[0],
                choice: Choice::Recycle,
            })
            .collect();
        let mut last = None;
        let report = run_window_removal(
            &engine,
            &disk,
            scan,
            &[],
            &requests,
            &[],
            RemovalMode::Recycle,
            &Progress::default(),
            &mut |_| Some(RemovalConsent::confirmed_by_user()),
            &mut last,
        )
        .unwrap()
        .unwrap();
        Self {
            engine,
            disk,
            report,
            last,
        }
    }

    fn follow_up(
        &mut self,
        scan: &ScanOutcome,
        follow_up: FollowUp,
        progress: &Progress,
        review: &mut dyn FnMut(&FollowUpDetails) -> Option<Irrevocable>,
    ) -> Result<bool, RemovalError> {
        run_follow_up(
            &self.engine,
            &self.disk,
            scan,
            &[],
            follow_up,
            &mut self.report,
            progress,
            review,
            &mut self.last,
        )
    }

    fn deleted(&self) -> Vec<u64> {
        self.disk.deleted.borrow().clone()
    }
}

fn yes(_: &FollowUpDetails) -> Option<Irrevocable> {
    Some(Irrevocable::confirmed_by_user())
}

fn last_name(path: &[Vec<u8>]) -> &[u8] {
    path.last().unwrap()
}

#[test]
fn free_now_only_uses_receipts_from_this_operation() {
    let scan = scan(&[(2, 1, b"binned", 2), (4, 1, b"third", 4)]);
    let disk = Disk {
        no_receipt: vec![4],
        ..Disk::default()
    };
    let mut trial = Trial::new(disk, &scan, &[2, 4]);
    assert_eq!((trial.report.can_free, trial.report.can_delete), (1, 0));
    assert_eq!(trial.report.in_bin, 12288);
    let before = trial.report.clone();

    let progress = Progress::default();
    let left = trial.follow_up(&scan, FollowUp::FreeFromBin, &progress, &mut |details| {
        assert_eq!((details.actions, details.space), (1, 8192));
        assert!(
            matches!(&details.rows[..], [ReviewRow::Final(FinalItem { path, .. }),
            ReviewRow::Refused { path: Some(other), reason: ReviewRefusal::NoReceipt }]
            if last_name(path) == b"binned" && last_name(other) == b"third")
        );
        None
    });
    assert_eq!(left, Ok(false));
    assert!(trial.deleted().is_empty() && trial.report == before);

    let freed = trial.follow_up(&scan, FollowUp::FreeFromBin, &progress, &mut yes);
    assert_eq!(freed, Ok(true));
    assert_eq!(trial.deleted(), [2]);
    let report = &trial.report;
    assert_eq!((report.in_bin, report.freed), (4096, 8192));
    assert_eq!((report.completed, report.undone), (1, 1));
    assert_eq!((report.can_free, report.can_delete), (0, 0));

    // Nothing is left that a second yes could free.
    let again = trial.follow_up(&scan, FollowUp::FreeFromBin, &progress, &mut |details| {
        assert_eq!(details.actions, 0);
        None
    });
    assert_eq!((again, trial.deleted()), (Ok(false), vec![2]));
}

#[test]
fn set_aside_requires_a_fresh_list_and_its_own_consent() {
    let first = scan(&[(2, 1, b"binned", 2), (4, 1, b"third", 4)]);
    let disk = Disk {
        refused: vec![2, 4],
        ..Disk::default()
    };
    let mut trial = Trial::new(disk, &first, &[2, 4]);
    assert_eq!((trial.report.can_free, trial.report.can_delete), (0, 2));
    let progress = Progress::default();

    // A yes for the Bin deletes nothing from where the items are.
    let freed = trial.follow_up(&first, FollowUp::FreeFromBin, &progress, &mut |details| {
        assert_eq!(details.actions, 0);
        Some(Irrevocable::confirmed_by_user())
    });
    assert_eq!(freed, Ok(true));
    assert!(trial.deleted().is_empty());
    assert_eq!(trial.report.can_delete, 2);

    // Another file has taken the place of the second.
    let fresh = scan(&[(2, 1, b"binned", 2), (5, 1, b"third", 4)]);
    let mut listed = |details: &FollowUpDetails| {
        assert_eq!((details.actions, details.space), (1, 8192));
        assert!(
            matches!(&details.rows[..], [ReviewRow::Final(FinalItem { path, refused_by_bin, .. }),
            ReviewRow::Refused { path: Some(other), reason: ReviewRefusal::Lost(Loss::Changed) }]
            if last_name(path) == b"binned" && *refused_by_bin == Some(NoBin::TooLarge)
                && last_name(other) == b"third")
        );
        None
    };
    let left = trial.follow_up(&fresh, FollowUp::DeleteSetAside, &progress, &mut listed);
    assert_eq!((left, trial.deleted()), (Ok(false), vec![]));

    let deleted = trial.follow_up(&fresh, FollowUp::DeleteSetAside, &progress, &mut yes);
    assert_eq!((deleted, trial.deleted()), (Ok(true), vec![2]));
    let report = &trial.report;
    assert_eq!((report.in_bin, report.freed), (0, 8192));
    assert_eq!((report.completed, report.undone), (1, 1));
    assert_eq!(report.can_delete, 1);
}

#[test]
fn a_part_that_stays_is_told_for_the_folder_and_what_went_with_it() {
    let scan = scan(&[(3, 1, b"aside", 3), (4, 3, b"child", 4)]);
    let mut trial = Trial::new(Disk::default(), &scan, &[3, 4]);
    assert_eq!((trial.report.rows.len(), trial.report.can_delete), (2, 1));

    let progress = Progress::default();
    let done = trial.follow_up(&scan, FollowUp::DeleteSetAside, &progress, &mut yes);
    assert_eq!((done, trial.deleted()), (Ok(true), vec![3]));
    let page = trial.report.clone();
    assert_eq!((page.completed, page.undone, page.freed), (0, 1, 0));
    assert!(
        page.rows
            .iter()
            .all(|row| format!("{row:?}").contains("Partly deleted"))
    );
}

#[test]
fn a_cancel_or_an_error_after_the_yes_is_never_a_success() {
    let scan = scan(&[(2, 1, b"binned", 2), (4, 1, b"third", 4)]);
    let refused = || Disk {
        refused: vec![4],
        ..Disk::default()
    };
    for follow_up in [FollowUp::FreeFromBin, FollowUp::DeleteSetAside] {
        let mut trial = Trial::new(refused(), &scan, &[2, 4]);
        let progress = Progress::default();
        let done = trial.follow_up(&scan, follow_up, &progress, &mut |_| {
            progress.cancel();
            Some(Irrevocable::confirmed_by_user())
        });
        assert_eq!((done, trial.deleted()), (Ok(true), vec![]));
        assert!(trial.report.cancelled);
        assert_eq!(trial.report.freed, 0);
        // What was not reached can be tried again, from a new list.
        assert_eq!((trial.report.can_free, trial.report.can_delete), (1, 1));
    }

    let mut trial = Trial::new(refused(), &scan, &[2, 4]);
    trial.engine.final_fails = Cell::new(true);
    let progress = Progress::default();
    let done = trial.follow_up(&scan, FollowUp::DeleteSetAside, &progress, &mut yes);
    assert_eq!((done, trial.deleted()), (Ok(true), vec![]));
    assert!(trial.report.failure.is_some() && !trial.report.cancelled);

    // Without an operation there is nothing to act on.
    trial.last = None;
    for follow_up in [FollowUp::FreeFromBin, FollowUp::DeleteSetAside] {
        let nothing = trial.follow_up(&scan, follow_up, &progress, &mut |_| unreachable!());
        assert_eq!(nothing, Err(RemovalError::Unavailable));
    }
}
