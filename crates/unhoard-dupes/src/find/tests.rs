use std::cell::Cell;
use std::num::NonZeroUsize;
use std::sync::Arc;

use unhoard_core::change::{Change, OwnedLink, OwnedRecord};
use unhoard_core::record::Flags;

use super::*;
use crate::testing::{Call, Disk, Faults, Fixture, TOP};
use crate::{AlreadyApplied, UnreadCause, remove_gone};

const EDGE: usize = 64 << 10;
pub(super) const SMALL: usize = 1000;
pub(super) const LARGE: usize = 5 * EDGE;

/// Bytes that depend on the position, with `seed` written at one of them.
fn content(len: usize, at: usize, seed: u8) -> Vec<u8> {
    let mut bytes: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    bytes[at] = seed;
    bytes
}

pub(super) fn plain(len: usize) -> Vec<u8> {
    content(len, 0, 0)
}

/// A tree with one file for each content, and the disk that holds them.
fn world(contents: &[Vec<u8>]) -> (Tree, Disk, Vec<NodeId>) {
    let mut fixture = Fixture::new();
    let disk = Disk::default();
    let nodes = contents
        .iter()
        .map(|bytes| {
            let node = fixture.file(TOP, bytes.len() as u64, Flags::default());
            disk.put(node, bytes.clone());
            node
        })
        .collect();
    (fixture.finish(), disk, nodes)
}

pub(super) fn options(readers: usize) -> Options<'static> {
    Options {
        min_size: 1,
        readers: NonZeroUsize::new(readers).unwrap(),
        ..Options::default()
    }
}

pub(super) fn run(tree: &Tree, disk: &Disk, known: &[Fingerprint]) -> Report {
    find(tree, disk, &options(1), known, &Progress::default()).expect("not cancelled")
}

pub(super) fn members(report: &Report) -> Vec<Vec<NodeId>> {
    report.groups.iter().map(|g| g.members.clone()).collect()
}

fn unread(report: &Report) -> Vec<(NodeId, bool)> {
    report
        .unread
        .iter()
        .map(|u| (u.node, matches!(u.cause, UnreadCause::Changed)))
        .collect()
}

#[test]
fn equal_files_are_grouped_by_content_the_largest_first() {
    let (tree, disk, n) = world(&[plain(SMALL), plain(LARGE), plain(SMALL), plain(LARGE)]);
    let report = run(&tree, &disk, &[]);
    assert_eq!(members(&report), [vec![n[1], n[3]], vec![n[0], n[2]]]);
    assert!(report.groups.iter().all(|g| g.kind == Kind::Files));
    assert_eq!(
        report.groups[0].digest,
        *blake3::hash(&plain(LARGE)).as_bytes()
    );
    assert!(report.unread.is_empty());
}

#[test]
fn one_difference_anywhere_separates_files() {
    for at in [0, LARGE / 2, LARGE - 1] {
        let (tree, disk, n) = world(&[plain(LARGE), content(LARGE, at, 255), plain(LARGE)]);
        let report = run(&tree, &disk, &[]);
        assert_eq!(members(&report), [vec![n[0], n[2]]], "byte {at}");
    }
}

#[test]
fn different_edges_spare_the_full_read() {
    let (tree, disk, n) = world(&[plain(LARGE), content(LARGE, LARGE - 1, 255)]);
    assert!(run(&tree, &disk, &[]).groups.is_empty());
    for node in n {
        assert_eq!((disk.opens(node), disk.served(node)), (1, 2 * EDGE as u64));
    }
}

#[test]
fn small_files_are_read_once() {
    for len in [SMALL, 2 * EDGE] {
        let (tree, disk, n) = world(&[plain(len), plain(len)]);
        let report = run(&tree, &disk, &[]);
        assert_eq!(report.groups.len(), 1);
        for node in n {
            assert_eq!((disk.opens(node), disk.served(node)), (1, len as u64));
        }
    }
}

#[test]
fn files_that_cannot_match_are_never_opened() {
    let mut fixture = Fixture::new();
    let disk = Disk::default();
    let unique = fixture.file(TOP, 7, Flags::default());
    let cloud = fixture.file(TOP, SMALL as u64, Flags::CLOUD);
    let first = fixture.add(TOP, 50, SMALL as u64, Flags::default());
    let extra = fixture.add(TOP, 50, SMALL as u64, Flags::default());
    let other = fixture.file(TOP, SMALL as u64, Flags::default());
    for node in [unique, cloud, first, extra, other] {
        disk.put(node, plain(SMALL));
    }
    let report = run(&fixture.finish(), &disk, &[]);
    assert_eq!(members(&report), [vec![first, other]]);
    for node in [unique, cloud, extra] {
        assert_eq!(disk.opens(node), 0);
    }
}

#[test]
fn faulty_files_are_reported_once_and_the_others_compared() {
    let no_open = Faults {
        no_open: true,
        ..Faults::default()
    };
    let breaks = Faults {
        fail_after: Some(10),
        ..Faults::default()
    };
    let breaks_later = Faults {
        fail_after: Some(2 * EDGE as u64 + 10),
        ..Faults::default()
    };
    let touched = Faults {
        touched_by_reading: true,
        ..Faults::default()
    };
    let resized = Faults {
        reported_size: Some(LARGE as u64 - 1),
        ..Faults::default()
    };
    for (faults, changed) in [
        (no_open, false),
        (breaks, false),
        (breaks_later, false),
        (touched, true),
        (resized, true),
    ] {
        let (tree, disk, n) = world(&[plain(LARGE), plain(LARGE), plain(LARGE)]);
        disk.set_faults(n[1], faults);
        let report = run(&tree, &disk, &[]);
        assert_eq!(unread(&report), [(n[1], changed)]);
        assert_eq!(members(&report), [vec![n[0], n[2]]]);
    }
}

#[test]
fn content_shorter_or_longer_than_its_stamp_is_a_change() {
    for (tree_len, real_len) in [
        (SMALL, SMALL - 1),
        (SMALL, SMALL + 1),
        (LARGE, LARGE + 1),
        (LARGE, SMALL),
    ] {
        let (tree, disk, n) = world(&[plain(tree_len), plain(tree_len)]);
        disk.put(n[0], plain(real_len));
        let lies = Faults {
            reported_size: Some(tree_len as u64),
            ..Faults::default()
        };
        disk.set_faults(n[0], lies);
        let report = run(&tree, &disk, &[]);
        assert_eq!(unread(&report), [(n[0], true)], "{tree_len} {real_len}");
        assert!(report.groups.is_empty());
    }
}

#[test]
fn an_interrupted_read_is_retried() {
    let (tree, disk, n) = world(&[plain(SMALL), plain(SMALL)]);
    let faults = Faults {
        interrupted: true,
        ..Faults::default()
    };
    disk.set_faults(n[0], faults);
    let report = run(&tree, &disk, &[]);
    assert!(report.unread.is_empty());
    assert_eq!(report.groups.len(), 1);
}

#[test]
#[should_panic(expected = "the source panicked")]
fn a_panic_of_the_source_reaches_the_caller() {
    let (tree, disk, n) = world(&[plain(SMALL), plain(SMALL), plain(SMALL)]);
    let faults = Faults {
        panics: true,
        ..Faults::default()
    };
    disk.set_faults(n[1], faults);
    let _ = find(&tree, &disk, &options(4), &[], &Progress::default());
}

#[test]
fn known_fingerprints_spare_reading_the_content() {
    let (tree, disk, n) = world(&[plain(LARGE), plain(LARGE), plain(SMALL), plain(SMALL)]);
    let first = run(&tree, &disk, &[]);
    assert_eq!(first.fingerprints.len(), 4);
    let read = disk.served_in_all();
    let second = run(&tree, &disk, &first.fingerprints);
    assert_eq!(disk.served_in_all(), read);
    assert_eq!(second.groups, first.groups);
    assert_eq!(second.fingerprints, first.fingerprints);
    assert!(n.iter().all(|&node| disk.opens(node) >= 2));
}

/// On such a volume the next scan can give the number of one file to another, of the same size and
/// date.
#[test]
fn fingerprints_under_numbers_that_pass_on_are_neither_used_nor_kept() {
    let (tree, disk, n) = world(&[plain(LARGE), plain(LARGE), plain(SMALL), plain(SMALL)]);
    let known = run(&tree, &disk, &[]).fingerprints;
    disk.forget_lasting(true);
    disk.put(n[0], content(LARGE, LARGE / 2, 255));
    disk.put(n[2], content(SMALL, 5, 255));

    let report = run(&tree, &disk, &known);

    assert!(report.groups.is_empty(), "{:?}", report.groups);
    assert_eq!(report.fingerprints, []);
}

/// Nor are those of files that the search did not get to.
#[test]
fn a_cancelled_search_keeps_no_fingerprints_under_numbers_that_pass_on() {
    let (tree, disk, _) = world(&[plain(SMALL), plain(SMALL)]);
    let known = run(&tree, &disk, &[]).fingerprints;
    disk.forget_lasting(true);
    let progress = Progress::default();
    progress.cancel();

    let cancelled = find(&tree, &disk, &options(1), &known, &progress).expect_err("cancelled");

    assert_eq!(cancelled.fingerprints, []);
}

#[test]
fn known_edges_without_a_full_digest_are_still_used() {
    let (tree, disk, n) = world(&[plain(LARGE), plain(LARGE)]);
    let mut known = run(&tree, &disk, &[]).fingerprints;
    for print in &mut known {
        print.full = None;
    }
    let before = disk.served(n[0]);
    let report = run(&tree, &disk, &known);
    assert_eq!(disk.served(n[0]) - before, LARGE as u64);
    assert_eq!(members(&report), [n]);
}

#[test]
fn a_changed_stamp_ignores_and_replaces_the_known_fingerprint() {
    let (tree, disk, n) = world(&[plain(SMALL), plain(SMALL)]);
    let old = run(&tree, &disk, &[]).fingerprints;
    disk.put(n[0], content(SMALL, 5, 255));
    disk.touch(n[0]);
    let tree = later(tree, n[0]);
    let report = run(&tree, &disk, &old);
    assert!(report.groups.is_empty());
    assert_eq!(disk.served(n[0]), 2 * SMALL as u64);
    assert_eq!(disk.served(n[1]), SMALL as u64);
    assert_eq!(report.fingerprints.len(), 2);
    assert!(!report.fingerprints.contains(&old[0]));
}

/// The tree, once it was told of a file that was written to a second later.
fn later(mut tree: Tree, node: NodeId) -> Tree {
    let own = tree.own(node);
    let record = OwnedRecord {
        file_id: tree.file_id(node),
        links: vec![OwnedLink {
            parent_id: tree.file_id(TOP),
            name: tree.name(node).to_vec(),
        }],
        logical: own.logical,
        allocated: own.allocated,
        modified: own.modified + 1,
        flags: tree.flags(node),
    };
    tree.apply(&[Change::Set(record)]);
    tree
}

/// Else a group could have a member whose content is not that of the date in the tree.
#[test]
fn a_file_with_another_date_than_in_the_tree_is_left_out_unread() {
    let (tree, disk, n) = world(&[plain(LARGE), plain(LARGE), plain(LARGE)]);
    disk.touch(n[0]);
    let report = run(&tree, &disk, &[]);
    assert_eq!(members(&report), [[n[1], n[2]]]);
    assert_eq!(unread(&report), [(n[0], true)]);
    assert_eq!(disk.served(n[0]), 0);
    assert_eq!(run(&later(tree, n[0]), &disk, &[]).groups[0].members, n);
}

/// The last thing a search does is to note what it saw, which can take long too.
#[test]
fn cancel_is_answered_while_the_members_are_noted() {
    let (tree, disk, _) = world(&vec![plain(SMALL); 100]);
    let progress = Arc::new(Progress::default());
    disk.cancel_at_id(&progress);
    let cancelled = find(&tree, &disk, &options(1), &[], &progress).expect_err("cancelled");
    assert_eq!(cancelled.fingerprints.len(), 100);
    // Once for a member, and then for each fingerprint to keep.
    assert_eq!(disk.ids_asked(), 1 + 100);
}

#[test]
fn any_known_entry_with_the_same_stamp_serves() {
    let (tree, disk, _) = world(&[plain(SMALL), plain(SMALL)]);
    let good = run(&tree, &disk, &[]).fingerprints;
    let mut known = good.clone();
    for mut stale in good.clone() {
        stale.stamp.modified += 1;
        known.insert(0, stale);
    }
    let read = disk.served_in_all();
    let report = run(&tree, &disk, &known);
    assert_eq!(disk.served_in_all(), read);
    assert_eq!(report.fingerprints, good);
}

#[test]
fn known_fingerprints_of_files_not_examined_are_kept() {
    let (tree, disk, n) = world(&[plain(SMALL), plain(SMALL)]);
    let mut known = run(&tree, &disk, &[]).fingerprints;
    let mut elsewhere = known[0];
    elsewhere.file_id = 9999;
    known.push(elsewhere);
    let excluded = [n[0]];
    let narrowed = Options {
        excluded: &excluded,
        ..options(1)
    };
    let report = find(&tree, &disk, &narrowed, &known, &Progress::default()).unwrap();
    assert_eq!(report.fingerprints, known);
    let faults = Faults {
        no_open: true,
        ..Faults::default()
    };
    disk.set_faults(n[0], faults);
    assert_eq!(run(&tree, &disk, &known).fingerprints, known);
}

#[test]
fn a_cancelled_search_resumes_without_reading_finished_files_again() {
    let contents = [
        plain(LARGE),
        plain(LARGE),
        plain(LARGE),
        plain(SMALL),
        plain(SMALL),
    ];
    let (tree, disk, _) = world(&contents);
    let uninterrupted = run(&tree, &disk, &[]);
    let total = disk.served_in_all();

    let (large, small, ends) = (LARGE as u64, SMALL as u64, 2 * EDGE as u64);
    let all_edges = 3 * ends + 2 * small;
    // For each file: the saved fingerprint, if any, and whether it has the
    // full digest; then the bytes left to read.
    let (edges, done) = (Some(false), Some(true));
    let cases = [
        // In the middle of the edges of the second file.
        (
            ends + 1,
            [edges, None, None, None, None],
            [large, ends + large, ends + large, small, small],
        ),
        // While the first file is read whole.
        (
            all_edges + 1,
            [done, edges, edges, done, done],
            [0, large, large, 0, 0],
        ),
        // At the last read.
        (total - 1, [done; 5], [0; 5]),
    ];
    for (stop_after, saved, left) in cases {
        let (tree, disk, n) = world(&contents);
        let progress = Arc::new(Progress::default());
        disk.cancel_after(stop_after, &progress);
        let cancelled = find(&tree, &disk, &options(1), &[], &progress).expect_err("cancelled");
        let found: Vec<Option<bool>> = n
            .iter()
            .map(|&node| {
                let id = tree.file_id(node);
                let print = cancelled.fingerprints.iter().find(|p| p.file_id == id);
                print.map(|p| p.full.is_some())
            })
            .collect();
        assert_eq!(found, saved, "stopped after {stop_after}");
        let before: Vec<u64> = n.iter().map(|&node| disk.served(node)).collect();
        let resumed = run(&tree, &disk, &cancelled.fingerprints);
        let read: Vec<u64> = n
            .iter()
            .zip(before)
            .map(|(&node, before)| disk.served(node) - before)
            .collect();
        assert_eq!(read, left, "stopped after {stop_after}");
        // Each world has a tree of its own.
        let mut groups = uninterrupted.groups.clone();
        groups
            .iter_mut()
            .for_each(|group| group.tree = tree.number());
        assert_eq!(resumed.groups, groups);
        assert_eq!(resumed.fingerprints, uninterrupted.fingerprints);
    }
}

#[test]
fn a_call_that_is_always_interrupted_stops_on_cancellation() {
    for call in [Call::Open, Call::Stamp, Call::Seek, Call::Read] {
        let (tree, disk, n) = world(&[plain(SMALL), plain(SMALL)]);
        let progress = Arc::new(Progress::default());
        disk.cancel_after(u64::MAX / 2, &progress);
        let faults = Faults {
            stuck: Some(call),
            ..Faults::default()
        };
        disk.set_faults(n[0], faults);
        let cancelled = find(&tree, &disk, &options(1), &[], &progress);
        assert!(cancelled.is_err(), "{call:?}");
        assert_eq!(disk.interrupts(), 3, "{call:?}");
    }
}

#[test]
fn cancelling_keeps_the_known_fingerprints_not_yet_reached() {
    let (tree, disk, _) = world(&[plain(SMALL), plain(SMALL)]);
    let known = run(&tree, &disk, &[]).fingerprints;
    let progress = Progress::default();
    progress.cancel();
    let opened = disk.opened().len();
    let cancelled = find(&tree, &disk, &options(1), &known, &progress).expect_err("cancelled");
    assert_eq!(cancelled.fingerprints, known);
    assert_eq!(disk.opened().len(), opened);
}

#[test]
fn many_readers_find_what_one_finds() {
    let contents: Vec<Vec<u8>> = (0..40)
        .map(|i| {
            let len = if i % 2 == 0 { SMALL } else { LARGE };
            content(len, len / 2, (i % 3) as u8)
        })
        .collect();
    let (tree, disk, n) = world(&contents);
    disk.set_faults(
        n[7],
        Faults {
            no_open: true,
            ..Faults::default()
        },
    );
    let one = run(&tree, &disk, &[]);
    let eight = find(&tree, &disk, &options(8), &[], &Progress::default()).unwrap();
    assert_eq!(eight.groups.len(), 6);
    assert_eq!(eight.groups, one.groups);
    assert_eq!(eight.fingerprints, one.fingerprints);
    assert_eq!(unread(&eight), unread(&one));
}

#[test]
fn one_reader_opens_one_file_at_a_time_in_file_id_order() {
    let mut fixture = Fixture::new();
    let disk = Disk::default();
    let nodes = [30, 10, 20].map(|file_id| {
        let node = fixture.add(TOP, file_id, SMALL as u64, Flags::default());
        disk.put(node, plain(SMALL));
        node
    });
    run(&fixture.finish(), &disk, &[]);
    assert_eq!(disk.most_open(), 1);
    assert_eq!(disk.opened(), [nodes[1], nodes[2], nodes[0]]);
}

#[test]
fn progress_counts_each_file_once_and_stays_within_the_total() {
    let (tree, disk, _) = world(&[plain(LARGE), plain(LARGE), plain(SMALL), plain(SMALL)]);
    let progress = Progress::default();
    find(&tree, &disk, &options(2), &[], &progress).unwrap();
    assert_eq!(progress.items(), 4);
    assert_eq!(progress.bytes_done(), disk.served_in_all());
    assert_eq!(progress.bytes_done(), progress.bytes_total());
}

#[test]
fn a_member_taken_out_goes_with_what_was_seen_of_it() {
    let (tree, disk, n) = world(&vec![plain(SMALL); 4]);
    let group = run(&tree, &disk, &[]).groups.remove(0);
    let size = |node| tree.totals(node).allocated;
    for gone in [n[1], group.keep] {
        let mut left = group.clone();
        left.remove(&tree, &[], |member| member == gone);
        let mut sums = Sums::new(&tree, |_| true);
        assert_eq!(left.members.len(), 3);
        assert!(!left.members.contains(&gone));
        assert!((0..3).all(|place| left.is_as_seen(place, &mut sums)));
        assert!(left.members.contains(&left.keep));
        assert_eq!(left.keep == group.keep, gone != group.keep);
        assert_eq!(left.recoverable, 2 * size(n[0]));
    }

    let mut last = group.clone();
    last.remove(&tree, &[], |member| member != n[2]);
    assert_eq!((last.members, last.seen.len()), (vec![n[2]], 1));
    assert_eq!((last.keep, last.recoverable), (n[2], 0));

    let mut none = group.clone();
    none.remove(&tree, &[], |_| true);
    assert!(none.members.is_empty() && none.seen.is_empty());
    assert_eq!(none.recoverable, 0);

    let mut same = group.clone();
    same.remove(&tree, &[], |_| false);
    assert_eq!(same, group);
}

/// The copy in the downloads is worse than any other also when the one to keep went.
#[test]
fn the_next_one_to_keep_is_chosen_as_the_first_was() {
    let mut fixture = Fixture::new();
    let disk = Disk::default();
    let folders = [0; 3].map(|_| fixture.dir(TOP, Flags::default()));
    let nodes = folders.map(|folder| {
        let node = fixture.file(folder, SMALL as u64, Flags::default());
        disk.put(node, plain(SMALL));
        // So that the folders themselves are no duplicates.
        fixture.file(folder, 1 + folder.0 as u64, Flags::default());
        node
    });
    let tree = fixture.finish();
    let transient = [folders[1]];
    let options = Options {
        transient: &transient,
        ..options(1)
    };
    let report = find(&tree, &disk, &options, &[], &Progress::default()).unwrap();
    let mut group = report.groups[0].clone();
    assert_eq!(group.keep, nodes[0]);
    group.remove(&tree, &transient, |member| member == nodes[0]);
    assert_eq!(group.keep, nodes[2]);
    assert_eq!(group.reason, KeepReason::OutsideTransient);
}

/// Whoever calls decides what the predicate says, and how often it says the same.
#[test]
fn a_member_and_its_sum_go_together_whatever_the_predicate_says_next() {
    let (tree, disk, n) = world(&vec![plain(SMALL); 3]);
    let group = run(&tree, &disk, &[]).groups.remove(0);
    for (first, left) in [(true, vec![n[0], n[2]]), (false, n.clone())] {
        let mut group = group.clone();
        let asked = Cell::new(0);
        group.remove(&tree, &[], |member| {
            if member != n[1] {
                return false;
            }
            asked.set(asked.get() + 1);
            (asked.get() == 1) == first
        });
        assert_eq!(asked.get(), 1);
        assert_eq!(group.members, left);
        assert_eq!(group.seen.len(), left.len());
        let mut sums = Sums::new(&tree, |_| true);
        assert!((0..left.len()).all(|place| group.is_as_seen(place, &mut sums)));
    }
}

/// Somebody else deleted it, which the tree knows and the one who calls does not say.
#[test]
fn a_keeper_that_the_tree_no_longer_has_does_not_stay_the_one_to_keep() {
    let (mut tree, disk, n) = world(&vec![plain(SMALL); 4]);
    let group = run(&tree, &disk, &[]).groups.remove(0);
    let size = tree.totals(n[0]).allocated;
    let others: Vec<NodeId> = n.into_iter().filter(|&node| node != group.keep).collect();
    let file_id = tree.file_id(group.keep);
    tree.apply(&[Change::Remove { file_id }]);

    let mut two = group.clone();
    two.remove(&tree, &[], |member| member == others[0]);
    assert!(others[1..].contains(&two.keep));
    assert_eq!(two.recoverable, size);

    let mut one = group.clone();
    one.remove(&tree, &[], |member| others[..2].contains(&member));
    assert_eq!((one.keep, one.recoverable), (others[2], 0));
}

/// A file is gone once no name of it is left, and what the last change says of it counts.
#[test]
fn only_what_the_changes_take_away_is_taken_out() {
    let (tree, disk, n) = world(&vec![plain(SMALL); 5]);
    let group = run(&tree, &disk, &[]).groups.remove(0);
    let file_id = |node| tree.file_id(node);
    let set = |node, names: &[&str]| {
        let link = |name: &&str| OwnedLink {
            parent_id: file_id(TOP),
            name: name.as_bytes().to_vec(),
        };
        Change::Set(OwnedRecord {
            file_id: file_id(node),
            links: names.iter().map(link).collect(),
            logical: SMALL as u64,
            allocated: SMALL as u64,
            modified: 0,
            flags: Flags::default(),
        })
    };
    let remove = |node| Change::Remove {
        file_id: file_id(node),
    };
    let changes = [
        remove(n[0]),
        set(n[1], &["left"]),
        set(n[2], &[]),
        remove(n[3]),
        set(n[3], &["back"]),
    ];
    let mut other = group.clone();
    other.tree += 1;
    let mut groups = [group, other.clone()];

    remove_gone(&mut groups, &tree, &[], &changes).unwrap();

    let [group, untouched] = groups;
    assert_eq!(group.members, [n[1], n[3], n[4]]);
    assert_eq!(group.seen.len(), 3);
    assert!(group.members.contains(&group.keep));
    assert_eq!(untouched, other);
}

#[test]
fn members_are_not_looked_for_in_a_tree_that_is_without_them_already() {
    let (mut tree, disk, n) = world(&vec![plain(SMALL); 4]);
    let mut groups = run(&tree, &disk, &[]).groups;
    let before = groups.clone();
    let [one, two] = [n[0], n[1]].map(|node| Change::Remove {
        file_id: tree.file_id(node),
    });
    tree.apply(&[one.clone()]);

    let late = remove_gone(&mut groups, &tree, &[], &[one.clone()]);
    assert_eq!((late, &groups), (Err(AlreadyApplied), &before));

    // Somebody else deleted one of the two, which the tree was told.
    remove_gone(&mut groups, &tree, &[], &[one, two]).unwrap();
    assert!(!groups[0].members.contains(&n[1]));
    // An operation that moved nothing.
    remove_gone(&mut groups, &tree, &[], &[]).unwrap();
}
