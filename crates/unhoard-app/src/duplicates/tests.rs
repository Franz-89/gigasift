use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::tree::TreeBuilder;
use unhoard_dupes::{KeepReason, Kind};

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
