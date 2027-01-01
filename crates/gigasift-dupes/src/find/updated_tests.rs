//! A tree brought up to date has ids past its length and ids that name nothing.

use gigasift_core::change::{Change, OwnedLink, OwnedRecord};
use gigasift_core::record::Flags;
use gigasift_core::tree::TreeBuilder;

use super::tests::{options, run};
use super::*;
use crate::testing::{Disk, ROOT_FILE_ID};
use crate::{VerifyError, verify};

/// File id, parent file id, name and content; no content means a folder.
type Entry = (u64, u64, &'static str, Option<&'static [u8]>);

const SAME: &[u8] = b"the same in both folders";
const LOOSE: &[u8] = b"the same in two loose files";

const JUNK: [Entry; 5] = [
    (11, ROOT_FILE_ID, "j1", Some(b"1")),
    (12, ROOT_FILE_ID, "j2", Some(b"22")),
    (13, ROOT_FILE_ID, "j3", Some(b"333")),
    (14, ROOT_FILE_ID, "j4", Some(b"4444")),
    (15, ROOT_FILE_ID, "j5", Some(b"55555")),
];
const STAY: [Entry; 5] = [
    (20, ROOT_FILE_ID, "a", None),
    (21, 20, "f", Some(SAME)),
    (30, ROOT_FILE_ID, "b", None),
    (31, 30, "f", Some(SAME)),
    (40, ROOT_FILE_ID, "x", Some(LOOSE)),
];
const ADDED: Entry = (41, ROOT_FILE_ID, "y", Some(LOOSE));

fn record((file_id, parent_id, name, content): Entry) -> OwnedRecord {
    let size = content.map_or(0, <[u8]>::len) as u64;
    OwnedRecord {
        file_id,
        links: vec![OwnedLink {
            parent_id,
            name: name.as_bytes().to_vec(),
        }],
        logical: size,
        allocated: size,
        modified: 0,
        flags: match content {
            Some(_) => Flags::default(),
            None => Flags::DIRECTORY,
        },
    }
}

fn build(entries: &[Entry]) -> Tree {
    let mut builder = TreeBuilder::new(ROOT_FILE_ID, b"root");
    for &entry in entries {
        record(entry).with_record(|record| builder.add(record));
    }
    builder.finish()
}

fn disk_of(tree: &Tree) -> Disk {
    let disk = Disk::default();
    for (file_id, _, _, content) in STAY.into_iter().chain([ADDED]) {
        if let Some(content) = content {
            disk.put(tree.nodes_of(file_id)[0], content.to_vec());
        }
    }
    disk.mirror(tree);
    disk
}

/// The junk is removed and one file added, and the ids it leaves unused.
fn updated() -> (Tree, Vec<NodeId>) {
    let before: Vec<Entry> = JUNK.into_iter().chain(STAY).collect();
    let mut tree = build(&before);
    let mut changes: Vec<Change> = JUNK
        .iter()
        .map(|&(file_id, ..)| Change::Remove { file_id })
        .collect();
    changes.push(Change::Set(record(ADDED)));
    tree.apply(&changes);
    let unused: Vec<NodeId> = (0..tree.id_limit() as u32)
        .map(NodeId)
        .filter(|&id| !tree.contains(id))
        .collect();
    assert!(tree.nodes_of(31)[0].0 as usize >= tree.len());
    assert!(!unused.is_empty());
    (tree, unused)
}

fn fresh() -> Tree {
    let entries: Vec<Entry> = STAY.into_iter().chain([ADDED]).collect();
    build(&entries)
}

/// The groups told by paths, which two trees of the same disk share.
fn told(tree: &Tree, report: &Report) -> Vec<String> {
    let path = |node| tree.path(node).join(&b"/"[..]);
    let mut groups: Vec<String> = report
        .groups
        .iter()
        .map(|group| {
            let mut members: Vec<Vec<u8>> = group.members.iter().map(|&m| path(m)).collect();
            members.sort();
            format!(
                "{:?} {members:?} keep {:?} {:?} {} {:?}",
                group.kind,
                path(group.keep),
                group.reason,
                group.recoverable,
                group.digest
            )
        })
        .collect();
    groups.sort();
    groups
}

fn search(tree: &Tree, options: &Options<'_>) -> Vec<String> {
    let disk = disk_of(tree);
    let report = find(tree, &disk, options, &[], &Progress::default()).expect("not cancelled");
    told(tree, &report)
}

#[test]
fn an_updated_tree_gives_what_a_fresh_one_gives() {
    let (tree, unused) = updated();
    let fresh = fresh();
    let expected = search(&fresh, &options(1));
    assert_eq!(expected.len(), 2);
    let with_unused = Options {
        excluded: &unused,
        unreadable: &unused,
        transient: &unused,
        ..options(1)
    };
    assert_eq!(search(&tree, &with_unused), expected);
}

#[test]
fn live_ids_past_the_length_can_be_named_in_the_options() {
    let (tree, _) = updated();
    let fresh = fresh();
    let narrowed = |tree: &Tree| {
        let b = [tree.nodes_of(30)[0]];
        let excluded = search(
            tree,
            &Options {
                excluded: &b,
                ..options(1)
            },
        );
        let unreadable = search(
            tree,
            &Options {
                unreadable: &b,
                ..options(1)
            },
        );
        let transient = search(
            tree,
            &Options {
                transient: &b,
                ..options(1)
            },
        );
        let within = Options {
            within: Some(b[0]),
            ..options(1)
        };
        [excluded, unreadable, transient, search(tree, &within)]
    };
    assert_eq!(narrowed(&tree), narrowed(&fresh));
}

#[test]
fn an_unused_id_as_the_folder_to_search_finds_nothing() {
    let (tree, unused) = updated();
    for id in unused {
        let within = Options {
            within: Some(id),
            ..options(1)
        };
        assert!(search(&tree, &within).is_empty());
    }
}

#[test]
fn copies_in_an_updated_tree_can_be_verified() {
    let (tree, unused) = updated();
    let disk = disk_of(&tree);
    let report = run(&tree, &disk, &[]);
    assert_eq!(report.groups.len(), 2);
    for group in &report.groups {
        let doomed: Vec<NodeId> = group
            .members
            .iter()
            .copied()
            .filter(|&member| member != group.keep)
            .collect();
        let checked = verify(
            &tree,
            &disk,
            group,
            group.keep,
            &doomed,
            &Progress::default(),
        );
        let checked = checked.expect("the copy to keep is sound");
        assert!(checked.iter().all(|c| c.outcome.is_ok()), "{checked:?}");
    }
    let mut group = report.groups[0].clone();
    group.members.push(unused[0]);
    let check =
        |keep, doomed: &[NodeId]| verify(&tree, &disk, &group, keep, doomed, &Progress::default());
    assert!(matches!(
        check(unused[0], &[group.keep]),
        Err(VerifyError::KeepNotMember)
    ));
    assert!(matches!(
        check(group.keep, &[unused[0]]),
        Err(VerifyError::NotMember(node)) if node == unused[0]
    ));
}
