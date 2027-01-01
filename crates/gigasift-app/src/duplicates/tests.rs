use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::TreeBuilder;
use gigasift_dupes::{KeepReason, Kind};

use super::*;

/// Each folder or file with the number of the one it lies in. The root is number 1.
fn built(nodes: &[(u64, u64, &str)]) -> Tree {
    let mut builder = TreeBuilder::new(1, b"T:\\");
    for &(file_id, parent_id, name) in nodes {
        builder.add(&Record {
            file_id,
            links: &[Link {
                parent_id,
                name: name.as_bytes(),
            }],
            logical: 0,
            allocated: 0,
            modified: 0,
            flags: if name.contains('.') {
                Flags::default()
            } else {
                Flags::DIRECTORY
            },
        });
    }
    builder.finish()
}

fn node(tree: &Tree, name: &str) -> NodeId {
    fn below(tree: &Tree, folder: NodeId, name: &str) -> Option<NodeId> {
        tree.children(folder).find_map(|child| {
            if tree.name(child) == name.as_bytes() {
                Some(child)
            } else {
                below(tree, child, name)
            }
        })
    }
    below(tree, tree.root(), name).unwrap()
}

/// The first one is kept.
fn group(tree: &Tree, members: &[&str], recoverable: u64) -> Group {
    let members: Vec<NodeId> = members.iter().map(|name| node(tree, name)).collect();
    Group {
        tree: tree.number(),
        kind: Kind::Files,
        seen: vec![0; members.len()],
        keep: members[0],
        members,
        reason: KeepReason::ShortestPath,
        recoverable,
        digest: [0; 32],
    }
}

fn tree() -> Tree {
    built(&[
        (2, 1, "left"),
        (3, 1, "right"),
        (4, 2, "a.bin"),
        (5, 3, "b.bin"),
        (6, 1, "c.bin"),
        (7, 1, "d.bin"),
    ])
}

#[test]
fn groups_that_give_back_the_most_come_first_and_the_report_keeps_its_order() {
    let tree = tree();
    let report = Report {
        groups: vec![
            group(&tree, &["a.bin", "b.bin"], 1),
            group(&tree, &["c.bin", "d.bin"], 3),
            group(&tree, &["left", "right"], 2),
        ],
        recoverable: 6,
        unread: Vec::new(),
        fingerprints: Vec::new(),
    };
    let sizes = |top| -> Vec<u64> {
        let groups = shown(&report, top).into_iter();
        groups.map(|group| group.recoverable).collect()
    };

    assert_eq!(sizes(9), [3, 2, 1]);
    assert_eq!(sizes(1), [3]);
    assert_eq!(report.groups[0].recoverable, 1);
}

#[test]
fn the_copy_to_stay_is_first_and_the_others_follow_by_path() {
    let tree = tree();
    let group = group(&tree, &["c.bin", "d.bin", "b.bin", "a.bin"], 1);
    let name = |node| String::from_utf8(tree.name(node).to_vec()).unwrap();

    let copies = ordered(&group, name);

    let names: Vec<&str> = copies.iter().map(|(_, name)| name.as_str()).collect();
    assert_eq!(names, ["c.bin", "a.bin", "b.bin", "d.bin"]);
    assert_eq!(copies[0].0, group.keep);
}

#[test]
fn a_group_inside_or_around_one_taken_from_overlaps() {
    let tree = tree();
    let folders = group(&tree, &["left", "right"], 2);
    let inside = group(&tree, &["c.bin", "a.bin"], 1);
    let apart = group(&tree, &["c.bin", "d.bin"], 1);

    let mut taken = Taken::default();
    assert!(!taken.overlaps(&tree, &folders));
    taken.take(&tree, &folders);
    assert!(taken.overlaps(&tree, &folders));
    assert!(taken.overlaps(&tree, &inside));
    assert!(!taken.overlaps(&tree, &apart));

    let mut taken = Taken::default();
    taken.take(&tree, &inside);
    assert!(taken.overlaps(&tree, &folders));
    // By the copy that they share.
    assert!(taken.overlaps(&tree, &apart));
}

#[test]
fn overlapping_groups_wait_for_the_next_search() {
    use crate::Viewport;
    use crate::selection::{CheckState, Selection};
    use crate::text::Locale;

    let tree = tree();
    let report = Report {
        groups: vec![
            group(&tree, &["left", "right"], 3),
            group(&tree, &["c.bin", "a.bin"], 2),
        ],
        recoverable: 5,
        unread: Vec::new(),
        fingerprints: Vec::new(),
    };
    let mut found = Found::new(report, SearchNotes::default(), false);
    let mut selection = Selection::new(1);
    let groups = |found: &Found, selection: &Selection| -> Vec<_> {
        let shown = Shown {
            tree: &tree,
            date: &|_| String::new(),
            selection: Some(selection),
            locale: Locale::En,
        };
        let all = Viewport { first: 0, limit: 9 };
        let rows = found.page(DuplicatesId(1), &shown, all).rows.into_iter();
        rows.map(|row| match row {
            DuplicateRow::Group { check, blocked, .. } => (check, blocked),
            DuplicateRow::Copy { .. } => panic!("no group is open"),
        })
        .collect()
    };

    found.toggle_others(&tree, &mut selection, 0, None).unwrap();
    let blocked = (CheckState::Empty, Some(Blocked::OtherGroup));
    assert_eq!(
        groups(&found, &selection),
        [(CheckState::Checked, None), blocked.clone()]
    );
    found.toggle_others(&tree, &mut selection, 1, None).unwrap();
    assert_eq!(groups(&found, &selection)[1], blocked);
    assert_eq!(found.kept(&tree, &selection).count(), 1);

    // Nothing is chosen any more, so the other group can be.
    found.toggle_others(&tree, &mut selection, 0, None).unwrap();
    assert!(selection.is_empty());
    found.toggle_others(&tree, &mut selection, 1, None).unwrap();
    assert_eq!(groups(&found, &selection)[0].1, Some(Blocked::OtherGroup));
}
