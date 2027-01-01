use std::cell::Cell;

use super::*;
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::TreeBuilder;

struct Fake<'a> {
    cursor: Cell<u8>,
    dropped: &'a Cell<bool>,
}

impl Scanner for Fake<'_> {
    fn scan(&self, _: &Progress) -> Result<ScanOutcome, ScanError> {
        assert!(self.dropped.get(), "the old tree is still held");
        Ok(opened().outcome)
    }

    fn refresh(
        &self,
        tree: &mut Tree,
        meta: &mut SnapshotMeta,
        _: &Progress,
    ) -> Result<Refresh, ScanError> {
        let cursor = self.cursor.get();
        assert_eq!(meta.cursor, [cursor]);
        meta.cursor = vec![cursor + 1];
        self.cursor.set(cursor + 1);
        tree.add_skipped(1);
        Ok(Refresh::Updated {
            changed: if cursor == 1 { 11 } else { 0 },
        })
    }
}

fn opened() -> Opened {
    let mut builder = TreeBuilder::new(5, br"T:\");
    for file_id in 24..1023 {
        builder.add(&Record {
            file_id,
            links: &[Link {
                parent_id: 5,
                name: file_id.to_string().as_bytes(),
            }],
            logical: 0,
            allocated: 0,
            modified: 0,
            flags: Flags::default(),
        });
    }
    Opened {
        outcome: ScanOutcome {
            tree: builder.finish(),
            meta: SnapshotMeta {
                volume_id: 17,
                taken_at: unix_now(),
                cursor: vec![1],
            },
            method: Method::FileIndex,
            unreadable: 0,
            unreadable_folders: Vec::new(),
        },
        full_scan_reason: Some(FullScanReason::NoSnapshot),
        seconds: Stages::default(),
        save_due: false,
        save_error: None,
    }
}

#[test]
fn a_live_refresh_uses_the_cursor_and_keeps_unsaved_work() {
    let scanner = Fake {
        cursor: Cell::new(1),
        dropped: &Cell::new(false),
    };
    let mut opened = opened();
    let saved_at = opened.outcome.meta.taken_at;
    let mut history = SaveHistory {
        saved_at: Some(saved_at),
        ..SaveHistory::default()
    };
    assert_eq!(opened.outcome.tree.len(), 1000);
    for (changed, unreadable) in [(11, 1), (0, 2)] {
        let result = refresh_loaded(&scanner, &mut opened, &Progress::default()).unwrap();
        assert_eq!(result, Refresh::Updated { changed });
        assert_eq!(opened.outcome.unreadable, unreadable);
        assert_eq!(opened.full_scan_reason, None);
        opened.save_due =
            save_after_refresh(&mut history, &opened.outcome.tree, changed, opened.save_due);
        assert!(opened.save_due);
        assert_eq!(history.changed, 11);
        assert_eq!(history.saved_at, Some(saved_at));
    }
}

#[test]
fn a_due_save_stays_due_with_a_recent_save_and_no_changes() {
    let mut history = SaveHistory {
        saved_at: Some(unix_now()),
        ..SaveHistory::default()
    };
    let tree = opened().outcome.tree;

    assert!(!save_after_refresh(&mut history, &tree, 0, false));
    assert!(save_after_refresh(&mut history, &tree, 0, true));
}

#[test]
fn the_old_tree_is_dropped_before_the_full_scan_starts() {
    struct OldTree<'a> {
        _tree: Tree,
        dropped: &'a Cell<bool>,
    }

    impl Drop for OldTree<'_> {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    let dropped = Cell::new(false);
    let scanner = Fake {
        cursor: Cell::new(1),
        dropped: &dropped,
    };
    let old = OldTree {
        _tree: opened().outcome.tree,
        dropped: &dropped,
    };
    let replacement = scan_replacing(
        old,
        &scanner,
        FullScanReason::HistoryLost,
        &Progress::default(),
    )
    .unwrap();
    assert_eq!(
        replacement.full_scan_reason,
        Some(FullScanReason::HistoryLost)
    );
}
