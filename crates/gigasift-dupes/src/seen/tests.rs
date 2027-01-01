use std::cell::Cell;

use gigasift_core::change::{Change, OwnedLink, OwnedRecord};
use gigasift_core::scan::Progress;
use gigasift_core::tree::TreeBuilder;

use super::*;
use crate::testing::{Disk, ROOT_FILE_ID};
use crate::{Kind, Options, find};

const SAME: &[u8] = b"the same in both";
const DATE: i64 = 1_700_000_000;

/// A file with content, or a folder without, in the folder with the second id.
fn record(file_id: u64, parent_id: u64, name: &str, content: Option<&[u8]>) -> OwnedRecord {
    let size = content.map_or(0, <[u8]>::len) as u64;
    OwnedRecord {
        file_id,
        links: vec![OwnedLink {
            parent_id,
            name: name.as_bytes().to_vec(),
        }],
        logical: size,
        allocated: size,
        modified: DATE,
        flags: match content {
            Some(_) => Flags::default(),
            None => Flags::DIRECTORY,
        },
    }
}

fn build(records: &[OwnedRecord]) -> Tree {
    let mut builder = TreeBuilder::new(ROOT_FILE_ID, b"root");
    for record in records {
        record.with_record(|record| builder.add(record));
    }
    builder.finish()
}

const P: u64 = 10;
const Q: u64 = 20;
const P_X: u64 = 11;
const Q_X: u64 = 21;

/// `p/x` and `q/x` are the same; the folders are not.
fn files() -> Vec<OwnedRecord> {
    vec![
        record(P, ROOT_FILE_ID, "p", None),
        record(P_X, P, "x", Some(SAME)),
        record(12, P, "own", Some(b"only in p")),
        record(Q, ROOT_FILE_ID, "q", None),
        record(Q_X, Q, "x", Some(SAME)),
        record(22, Q, "own", Some(b"only in q, and longer")),
    ]
}

/// `p` and `q` are the same: a file, and a folder with a file and an empty folder.
fn folders() -> Vec<OwnedRecord> {
    let mut all = Vec::new();
    for (top, name) in [(P, "p"), (Q, "q")] {
        all.extend([
            record(top, ROOT_FILE_ID, name, None),
            record(top + 1, top, "x", Some(SAME)),
            record(top + 2, top, "in", None),
            record(top + 3, top + 2, "y", Some(b"further down")),
            record(top + 4, top + 2, "empty", None),
        ]);
    }
    all
}

/// Groups found in a tree that then changes.
struct Found {
    tree: Tree,
    group: Group,
    /// Whether the disk is one whose ids stay with their files.
    lasting: bool,
}

/// The one group of the tree of `records`, whose contents are all told by their sizes.
fn found(records: &[OwnedRecord], lasting: bool) -> Found {
    let tree = build(records);
    let disk = Disk::default();
    disk.forget_lasting(!lasting);
    for id in (0..tree.id_limit() as u32).map(NodeId) {
        if !tree.flags(id).contains(Flags::DIRECTORY) {
            disk.put(id, vec![b'c'; tree.totals(id).logical as usize]);
            disk.date(id, DATE);
        }
    }
    let options = Options {
        min_size: 1,
        ..Options::default()
    };
    let report = find(&tree, &disk, &options, &[], &Progress::default()).expect("not cancelled");
    let [group] = <[Group; 1]>::try_from(report.groups).expect("one group");
    assert_eq!(group.members.len(), 2);
    Found {
        tree,
        group,
        lasting,
    }
}

impl Found {
    fn apply(&mut self, changes: &[Change]) {
        self.tree.apply(changes);
    }

    fn set(&mut self, records: &[OwnedRecord]) {
        let changes: Vec<Change> = records.iter().cloned().map(Change::Set).collect();
        self.apply(&changes);
    }

    /// Of each member, in the order of the tree, `p` before `q`.
    fn as_seen(&self) -> [bool; 2] {
        let mut sums = Sums::new(&self.tree, |_| self.lasting);
        [0, 1].map(|place| self.group.is_as_seen(place, &mut sums))
    }

    fn member(&self, place: usize) -> NodeId {
        self.group.members[place]
    }
}

#[test]
fn right_after_the_search_every_member_is_as_seen() {
    for records in [files(), folders()] {
        for lasting in [true, false] {
            let found = found(&records, lasting);
            assert_eq!(found.group.seen.len(), 2);
            assert_eq!(found.as_seen(), [true, true]);
        }
    }
    assert_eq!(found(&folders(), true).group.kind, Kind::Folders);
}

#[test]
fn a_file_with_another_size_or_date_is_not_as_seen() {
    let shorter = record(P_X, P, "x", Some(b"shorter"));
    let mut later = record(P_X, P, "x", Some(SAME));
    later.modified += 1;
    for changed in [shorter, later] {
        for lasting in [true, false] {
            let mut found = found(&files(), lasting);
            found.set(std::slice::from_ref(&changed));
            assert_eq!(found.as_seen(), [false, true], "{changed:?} {lasting}");
        }
    }
}

#[test]
fn what_changes_elsewhere_does_not_matter() {
    for lasting in [true, false] {
        let mut found = found(&files(), lasting);
        found.set(&[
            record(12, P, "own", Some(b"now something else")),
            record(P_X, P, "x", Some(SAME)),
            record(30, P, "more", Some(SAME)),
        ]);
        assert_eq!(found.as_seen(), [true, true]);
    }
}

/// `apply` gives the slot of what is gone to what comes.
#[test]
fn a_stranger_in_the_slot_of_a_member_is_not_the_member() {
    let elsewhere = record(30, Q, "other", Some(SAME));
    let same_name = record(30, 12, "x", Some(SAME));
    for (stranger, lasting) in [
        (elsewhere.clone(), true),
        (elsewhere, false),
        (same_name.clone(), true),
        (same_name, false),
    ] {
        let mut records = files();
        records[2] = record(12, P, "deeper", None);
        let mut found = found(&records, lasting);
        found.apply(&[Change::Remove { file_id: P_X }]);
        assert_eq!(found.as_seen(), [false, true]);
        found.set(std::slice::from_ref(&stranger));
        assert_eq!(found.tree.nodes_of(30), [found.member(0)]);
        assert_eq!(found.as_seen(), [false, true], "{stranger:?} {lasting}");
    }
}

/// Where ids do not last, the next file has that of the one that is gone.
#[test]
fn a_file_that_took_over_the_id_of_a_member_is_not_the_member() {
    for (parent, name) in [(P, "other"), (Q, "other"), (ROOT_FILE_ID, "x")] {
        let mut found = found(&files(), false);
        found.set(&[record(P_X, parent, name, Some(SAME))]);
        assert_eq!(found.tree.nodes_of(P_X), [found.member(0)]);
        assert_eq!(found.as_seen(), [false, true], "{parent} {name}");
    }
}

#[test]
fn a_member_only_renamed_or_moved_is_as_seen_where_ids_last() {
    let moves = [
        record(P_X, P, "renamed", Some(SAME)),
        record(P_X, Q, "moved", Some(SAME)),
        record(P, Q, "with its folder", None),
    ];
    for moved in moves {
        for lasting in [true, false] {
            let mut found = found(&files(), lasting);
            found.set(std::slice::from_ref(&moved));
            assert_eq!(found.as_seen(), [lasting, true], "{moved:?}");
        }
    }
    let mut found = found(&folders(), true);
    found.set(&[record(P, ROOT_FILE_ID, "renamed", None)]);
    assert_eq!(found.as_seen(), [true, true]);
}

#[test]
fn a_file_with_one_more_name_is_as_seen_whichever_name_has_the_size() {
    let link = OwnedLink {
        parent_id: Q,
        name: b"link".to_vec(),
    };
    let mut linked = record(P_X, P, "x", Some(SAME));
    linked.links.push(link);
    for lasting in [true, false] {
        let mut found = found(&files(), lasting);
        found.set(&[linked.clone()]);
        assert_eq!(found.as_seen(), [true, true]);
        // `apply` gives the names in turn to the slots: the member is the other name now.
        linked.links.reverse();
        found.set(&[linked.clone()]);
        assert_eq!(found.tree.name(found.member(0)), b"link");
        assert_eq!(found.as_seen(), [lasting, true]);

        // In a new tree the name of the member can be the one without the size.
        let mut records = files();
        records[1] = linked.clone();
        let tree = build(&records);
        let names = tree.nodes_of(P_X);
        let x = names.into_iter().find(|&name| tree.name(name) == b"x");
        assert_eq!(tree.totals(x.unwrap()).logical, 0);
        let mut sums = Sums::new(&tree, |_| lasting);
        assert_eq!(sums.of(x.unwrap()), Some(found.group.seen[0]));
        linked.links.reverse();
    }
}

type Edit = (&'static str, fn() -> Vec<Change>);

const IN_A_FOLDER: [Edit; 9] = [
    ("an entry lost", || vec![Change::Remove { file_id: P + 1 }]),
    ("an entry lost further down", || {
        vec![Change::Remove { file_id: P + 3 }]
    }),
    ("an empty folder lost", || {
        vec![Change::Remove { file_id: P + 4 }]
    }),
    ("an entry more", || {
        vec![Change::Set(record(30, P + 4, "new", Some(b"")))]
    }),
    ("a folder more", || {
        vec![Change::Set(record(30, P, "new", None))]
    }),
    ("a file rewritten", || {
        let mut later = record(P + 3, P + 2, "y", Some(b"further down"));
        later.modified += 1;
        vec![Change::Set(later)]
    }),
    ("a file renamed", || {
        vec![Change::Set(record(P + 1, P, "z", Some(SAME)))]
    }),
    ("a folder renamed", || {
        vec![Change::Set(record(P + 4, P + 2, "full", None))]
    }),
    ("an entry moved up", || {
        vec![Change::Set(record(P + 4, P, "empty", None))]
    }),
];

#[test]
fn a_folder_is_as_seen_only_with_all_it_held() {
    for (what, changes) in IN_A_FOLDER {
        for lasting in [true, false] {
            let mut found = found(&folders(), lasting);
            found.apply(&changes());
            assert_eq!(found.as_seen(), [false, true], "{what} {lasting}");
        }
    }
}

#[test]
fn another_file_in_a_folder_counts_where_ids_last() {
    let mut found = found(&folders(), true);
    found.apply(&[
        Change::Remove { file_id: P + 1 },
        Change::Set(record(30, P, "x", Some(SAME))),
    ]);
    assert_eq!(found.as_seen(), [false, true]);
}

#[test]
fn an_entry_of_another_kind_with_the_same_id_is_not_as_seen() {
    let mut found = found(&folders(), true);
    let mut link = record(P + 4, P + 2, "empty", None);
    link.flags = Flags::DIRECTORY | Flags::LINK;
    found.set(&[link]);
    assert_eq!(found.as_seen(), [false, true]);
    found.set(&[record(Q + 4, Q + 2, "empty", Some(b""))]);
    assert_eq!(found.as_seen(), [false, false]);
}

/// A folder told by the paths of its files is another one elsewhere.
#[test]
fn a_folder_in_the_place_of_a_member_counts_as_it_only_by_its_files() {
    for lasting in [true, false] {
        let mut found = found(&folders(), lasting);
        found.set(&[record(P, ROOT_FILE_ID, "elsewhere", None)]);
        assert_eq!(found.as_seen(), [lasting, true]);
    }
}

/// One scanner has the ids of folders, the other makes them up, and each has its own order.
#[test]
fn trees_of_both_scanners_have_the_same_sums() {
    const MADE_UP: u64 = 0xFFFF_FFFF_0000_0000;
    let first = found(&folders(), true);
    let folder_id = |id: u64| match id % 10 {
        1 | 3 => id,
        _ if id == ROOT_FILE_ID => id,
        _ => MADE_UP + 100 - id,
    };
    let mut records = folders();
    for record in &mut records {
        record.file_id = folder_id(record.file_id);
        record.links[0].parent_id = match record.links[0].parent_id {
            ROOT_FILE_ID => ROOT_FILE_ID,
            id => folder_id(id),
        };
    }
    records.reverse();
    let tree = build(&records);
    let mut sums = Sums::new(&tree, |id| id < MADE_UP);
    let now = [P, Q].map(|id| sums.of(tree.nodes_of(folder_id(id))[0]));
    assert_eq!(
        now.to_vec(),
        first
            .group
            .seen
            .iter()
            .map(|&sum| Some(sum))
            .collect::<Vec<_>>()
    );
    assert_ne!(now[0], now[1]);
}

/// The scanners do not agree on the id, size and date of one, and no member holds one.
#[test]
fn a_link_is_told_by_its_name_alone() {
    let sum_with = |file_id: u64, name: &str, modified: i64| {
        let mut link = record(file_id, P + 2, name, None);
        link.flags = Flags::DIRECTORY | Flags::LINK;
        link.modified = modified;
        let mut records = folders();
        records.push(link);
        let tree = build(&records);
        Sums::new(&tree, |id| id != 31).of(tree.nodes_of(P)[0])
    };
    let sum = sum_with(30, "link", DATE);
    assert_eq!(sum, sum_with(31, "link", 0));
    assert_ne!(sum, sum_with(30, "other", DATE));
}

#[test]
fn a_member_that_the_tree_or_the_list_does_not_have_is_not_as_seen() {
    let mut found = found(&files(), true);
    found.group.members.push(NodeId(u32::MAX));
    found.group.seen.push(0);
    found.group.members.push(found.group.members[0]);
    let mut sums = Sums::new(&found.tree, |_| true);
    let seen = [0, 1, 2, 3, 4].map(|place| found.group.is_as_seen(place, &mut sums));
    assert_eq!(seen, [true, true, false, false, false]);
    assert_eq!(sums.of(NodeId(u32::MAX)), None);
}

/// Groups may be saved, so a sum must not change with the program that made it.
#[test]
fn the_sums_are_the_same_in_every_run() {
    let last = found(&folders(), true).group.seen;
    let place = found(&folders(), false).group.seen;
    assert_eq!(
        (last, place),
        (
            vec![7698794816571436911, 245644960793548549],
            vec![11637988755386550754, 7931308128406239613]
        )
    );
}

/// The deepest folder holds the only file; each folder on the way is asked about.
#[test]
fn deep_folders_are_summed_up_once_each() {
    const DEPTH: u64 = 20_000;
    let mut records: Vec<OwnedRecord> = (0..DEPTH)
        .map(|level| {
            record(
                100 + level,
                if level == 0 { ROOT_FILE_ID } else { 99 + level },
                "d",
                None,
            )
        })
        .collect();
    records.push(record(10, 99 + DEPTH, "x", Some(SAME)));
    let tree = build(&records);
    let asked = Cell::new(0);
    let mut sums = Sums::new(&tree, |_| {
        asked.set(asked.get() + 1);
        false
    });
    let mut all: Vec<u64> = (0..DEPTH)
        .map(|level| sums.of(tree.nodes_of(100 + level)[0]).unwrap())
        .collect();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), DEPTH as usize);
    assert_eq!(asked.get(), 1);
}

/// A folder can hold millions of files.
#[test]
fn a_sum_is_stopped_in_the_middle_of_a_folder_and_can_be_asked_again() {
    let records: Vec<OwnedRecord> = (0..100)
        .flat_map(|number| {
            let folder = record(100 + number, P, &format!("d{number}"), None);
            let file = record(1000 + number, 100 + number, "x", Some(SAME));
            [folder, file]
        })
        .chain([record(P, ROOT_FILE_ID, "p", None)])
        .collect();
    let tree = build(&records);
    let top = tree.nodes_of(P)[0];
    let whole = Sums::new(&tree, |_| true).of(top);
    let (progress, asked) = (Progress::default(), Cell::new(0));
    let mut sums = Sums::new(&tree, |_| {
        asked.set(asked.get() + 1);
        if asked.get() == 3 {
            progress.cancel();
        }
        true
    });
    sums.stop_with(Some(&progress));
    assert_eq!(sums.of(top), None);
    assert_eq!(asked.get(), 3);
    assert_eq!(sums.of(tree.nodes_of(1000)[0]), None);
    sums.stop_with(None);
    assert_eq!(sums.of(top), whole);
    // Only the folder that it was stopped in is gone through again.
    assert_eq!(asked.get(), 100 + 1);
}

/// It can hold them all itself, and has to sort them.
#[test]
fn a_sum_is_stopped_among_the_files_of_one_folder() {
    const FILES: u64 = 10_000;
    let records: Vec<OwnedRecord> = (0..FILES)
        .map(|number| record(1000 + number, P, &format!("f{number}"), Some(SAME)))
        .chain([record(P, ROOT_FILE_ID, "p", None)])
        .collect();
    let tree = build(&records);
    let top = tree.nodes_of(P)[0];
    // The last one is right before they are sorted.
    for stop in [3, FILES] {
        let (progress, asked) = (Progress::default(), Cell::new(0));
        let mut sums = Sums::new(&tree, |_| {
            asked.set(asked.get() + 1);
            if asked.get() == stop {
                progress.cancel();
            }
            true
        });
        sums.stop_with(Some(&progress));
        assert_eq!(sums.of(top), None, "{stop}");
        assert_eq!(asked.get(), stop);
    }
}
