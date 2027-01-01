use std::sync::Arc;

use gigasift_core::record::Flags;

use super::tests::{LARGE, SMALL, members, options, plain, run};
use super::*;
use crate::testing::{Disk, Faults, Fixture, TOP};

/// A tree and the disk that holds its files.
#[derive(Default)]
struct World {
    fixture: Option<Fixture>,
    disk: Disk,
    files: Vec<NodeId>,
}

impl World {
    fn fixture(&mut self) -> &mut Fixture {
        self.fixture.get_or_insert_with(Fixture::new)
    }

    fn dir(&mut self, parent: NodeId, name: &str) -> NodeId {
        self.dated_dir(parent, name, 0)
    }

    fn dated_dir(&mut self, parent: NodeId, name: &str, modified: i64) -> NodeId {
        let fixture = self.fixture();
        let file_id = fixture.next_file_id();
        fixture.entry(
            parent,
            file_id,
            name.as_bytes(),
            0,
            modified,
            Flags::DIRECTORY,
        )
    }

    fn file(&mut self, parent: NodeId, name: &str, content: &[u8]) -> NodeId {
        let file_id = self.fixture().next_file_id();
        self.name_of(parent, file_id, name, content, 0)
    }

    fn name_of(
        &mut self,
        parent: NodeId,
        file_id: u64,
        name: &str,
        content: &[u8],
        modified: i64,
    ) -> NodeId {
        let size = content.len() as u64;
        let node = self.fixture().entry(
            parent,
            file_id,
            name.as_bytes(),
            size,
            modified,
            Flags::default(),
        );
        self.disk.put(node, content.to_vec());
        self.disk.date(node, modified);
        self.files.push(node);
        node
    }

    /// A folder with a large and a small file, the same every time.
    fn copy(&mut self, parent: NodeId, name: &str) -> NodeId {
        let dir = self.dir(parent, name);
        self.file(dir, "big", &plain(LARGE));
        self.file(dir, "small", &plain(SMALL));
        dir
    }

    fn finish(mut self) -> (Tree, Disk) {
        self.fixture();
        let tree = self.fixture.expect("just made").finish();
        (tree, self.disk)
    }
}

fn report(world: World) -> (Tree, Report) {
    let (tree, disk) = world.finish();
    let report = run(&tree, &disk, &[]);
    check_recoverable(&tree, &report);
    (tree, report)
}

fn folders(report: &Report) -> Vec<Vec<NodeId>> {
    report
        .groups
        .iter()
        .filter(|g| g.kind == Kind::Folders)
        .map(|g| g.members.clone())
        .collect()
}

fn kept(report: &Report) -> Vec<(NodeId, KeepReason)> {
    report.groups.iter().map(|g| (g.keep, g.reason)).collect()
}

/// Nothing promised may exceed what deleting every other copy frees.
fn check_recoverable(tree: &Tree, report: &Report) {
    let mut doomed = vec![false; tree.id_limit()];
    let mut stack: Vec<NodeId> = report
        .groups
        .iter()
        .flat_map(|g| g.members.iter().copied().filter(|&m| m != g.keep))
        .collect();
    let mut freed = 0;
    while let Some(node) = stack.pop() {
        if std::mem::replace(&mut doomed[node.0 as usize], true) {
            continue;
        }
        if tree.nodes_of(tree.file_id(node)).len() == 1 {
            freed += tree.own(node).allocated;
        }
        stack.extend(tree.children(node));
    }
    let sum: u64 = report.groups.iter().map(|g| g.recoverable).sum();
    assert_eq!(report.recoverable, sum);
    assert!(sum <= freed, "{sum} promised, {freed} freed");
}

#[test]
fn identical_folders_are_one_group_whatever_their_own_name_and_date() {
    let mut world = World::default();
    let a = world.copy(TOP, "a");
    let b = world.dated_dir(TOP, "b", 50);
    world.file(b, "small", &plain(SMALL));
    world.file(b, "big", &plain(LARGE));
    let (_, report) = report(world);
    assert_eq!(members(&report), [vec![a, b]]);
    let group = &report.groups[0];
    assert_eq!(group.kind, Kind::Folders);
    assert_eq!(group.recoverable, (LARGE + SMALL) as u64);
    assert_eq!(report.recoverable, group.recoverable);
}

#[test]
fn a_difference_in_one_small_file_separates_folders() {
    let mut world = World::default();
    for (name, seed) in [("a", 1), ("b", 2)] {
        let dir = world.dir(TOP, name);
        world.file(dir, "big", &plain(LARGE));
        world.file(dir, "small", &[seed; SMALL]);
    }
    let (tree, disk) = world.finish();
    let large_only = Options {
        min_size: 2 * SMALL as u64,
        ..options(1)
    };
    let report = find(&tree, &disk, &large_only, &[], &Progress::default()).unwrap();
    assert!(folders(&report).is_empty());
    assert_eq!(report.groups.len(), 1);
}

#[test]
fn another_name_or_one_more_empty_entry_separates_folders() {
    for change in ["name", "file", "folder"] {
        let mut world = World::default();
        world.copy(TOP, "a");
        let b = world.dir(TOP, "b");
        let big = if change == "name" { "large" } else { "big" };
        world.file(b, big, &plain(LARGE));
        world.file(b, "small", &plain(SMALL));
        match change {
            "file" => {
                world.file(b, "empty", b"");
            }
            "folder" => {
                world.dir(b, "empty");
            }
            _ => {}
        }
        let (_, report) = report(world);
        assert!(folders(&report).is_empty(), "{change}");
        assert_eq!(report.groups.len(), 2, "{change}");
    }
}

#[test]
fn empty_files_are_part_of_a_folder_and_never_read() {
    let mut world = World::default();
    let pair = ["a", "b"].map(|name| {
        let dir = world.copy(TOP, name);
        world.file(dir, "empty", b"");
        let hollow = world.dir(dir, "hollow");
        world.dir(hollow, "deeper");
        dir
    });
    let empty: Vec<NodeId> = world.files.iter().copied().skip(2).step_by(3).collect();
    let (tree, disk) = world.finish();
    let report = run(&tree, &disk, &[]);
    assert_eq!(members(&report), [pair.to_vec()]);
    assert!(empty.iter().all(|&node| disk.opens(node) == 0));
}

#[test]
fn a_folder_is_never_equal_to_a_file() {
    let mut world = World::default();
    let a = world.dir(TOP, "a");
    world.file(a, "f", &plain(SMALL));
    let b = world.dir(TOP, "b");
    let inner = world.dir(b, "f");
    world.file(inner, "f", &plain(SMALL));
    let (_, report) = report(world);
    assert!(folders(&report).iter().all(|g| !g.contains(&b)));
}

#[test]
fn only_the_outermost_identical_folders_are_counted() {
    let mut world = World::default();
    let pair = ["a", "b"].map(|name| {
        let dir = world.dir(TOP, name);
        world.copy(dir, "inner");
        dir
    });
    let (_, report) = report(world);
    assert_eq!(members(&report), [pair.to_vec()]);
    assert_eq!(report.recoverable, (LARGE + SMALL) as u64);
}

#[test]
fn a_third_copy_is_compared_with_the_one_in_the_kept_folder() {
    let mut world = World::default();
    let pair = ["a", "b"].map(|name| {
        let dir = world.dir(TOP, name);
        let inner = world.copy(dir, "inner");
        world.file(dir, "other", b"other");
        (dir, inner)
    });
    let third = world.copy(TOP, "third");
    let (_, report) = report(world);
    let [(a, inner), (b, _)] = pair;
    assert_eq!(members(&report), [vec![a, b], vec![inner, third]]);
    assert_eq!(
        kept(&report),
        [
            (a, KeepReason::ShortestPath),
            (inner, KeepReason::InsideKept)
        ]
    );
}

#[test]
fn equal_folders_inside_a_folder_that_has_a_twin_are_compared_in_the_kept_one() {
    let mut world = World::default();
    let pair = ["a", "b"].map(|name| {
        let dir = world.dir(TOP, name);
        let inner = ["s", "t"].map(|name| world.copy(dir, name));
        (dir, inner)
    });
    let (_, report) = report(world);
    let [(a, inner), (b, _)] = pair;
    assert_eq!(members(&report), [vec![a, b], inner.to_vec()]);
    assert_eq!(report.recoverable, 3 * (LARGE + SMALL) as u64);
}

#[test]
fn outer_folders_come_first_then_the_most_recoverable_and_files_last() {
    let mut world = World::default();
    let small = ["a", "b"].map(|name| {
        let dir = world.dir(TOP, name);
        world.file(dir, "s", &plain(SMALL));
        dir
    });
    let tall = ["c", "d"].map(|name| {
        let dir = world.dir(TOP, name);
        let inner = world.dir(dir, "inner");
        world.file(inner, "t", &[1; 10]);
        dir
    });
    let medium = ["e", "f"].map(|name| {
        let dir = world.dir(TOP, name);
        world.file(dir, "m", &plain(2 * SMALL));
        dir
    });
    let loose = ["x", "y"].map(|name| world.file(TOP, name, &plain(LARGE)));
    let (_, report) = report(world);
    let expected = [tall, medium, small, loose].map(|pair| pair.to_vec());
    assert_eq!(members(&report), expected);
}

#[test]
fn a_file_with_several_names_is_the_copy_to_keep() {
    let mut world = World::default();
    let plain_file = world.file(TOP, "a", &plain(SMALL));
    let dir = world.dir(TOP, "d");
    let linked = world.name_of(dir, 50, "b", &plain(SMALL), 9);
    world.name_of(TOP, 50, "e", &plain(SMALL), 9);
    let (_, report) = report(world);
    assert_eq!(members(&report), [vec![plain_file, linked]]);
    assert_eq!(kept(&report), [(linked, KeepReason::SeveralNames)]);
    assert_eq!(report.recoverable, SMALL as u64);
}

#[test]
fn files_that_only_have_several_names_are_not_reported() {
    let mut world = World::default();
    for (file_id, name) in [(50, "a"), (50, "b"), (60, "c"), (60, "d")] {
        world.name_of(TOP, file_id, name, &plain(SMALL), 0);
    }
    let (_, report) = report(world);
    assert!(report.groups.is_empty());
}

#[test]
fn a_folder_with_a_file_of_several_names_is_not_compared_but_its_files_are() {
    let mut world = World::default();
    let a = world.dir(TOP, "a");
    let linked = world.name_of(a, 50, "f", &plain(SMALL), 0);
    let b = world.dir(TOP, "b");
    let other = world.file(b, "f", &plain(SMALL));
    world.name_of(TOP, 50, "elsewhere", &plain(SMALL), 0);
    let (_, report) = report(world);
    assert_eq!(members(&report), [vec![linked, other]]);
    assert_eq!(report.groups[0].kind, Kind::Files);
}

#[test]
fn a_copy_outside_the_transient_places_is_kept() {
    let mut world = World::default();
    let downloads = world.dir(TOP, "downloads");
    let downloaded = world.copy(downloads, "a");
    let docs = world.dir(TOP, "documents");
    let filed = world.copy(docs, "a");
    world.file(docs, "other", b"other");
    let (tree, disk) = world.finish();
    let transient = [downloads, NodeId(u32::MAX)];
    let options = Options {
        transient: &transient,
        ..options(1)
    };
    let report = find(&tree, &disk, &options, &[], &Progress::default()).unwrap();
    assert_eq!(members(&report), [vec![downloaded, filed]]);
    assert_eq!(kept(&report), [(filed, KeepReason::OutsideTransient)]);
}

#[test]
fn the_oldest_copy_is_kept_and_an_unknown_date_never_wins() {
    let mut world = World::default();
    let content = plain(SMALL);
    world.name_of(TOP, 10, "a", &content, i64::MIN);
    world.name_of(TOP, 11, "b", &content, 200);
    let oldest = world.name_of(TOP, 12, "c", &content, 100);
    let (_, report) = report(world);
    assert_eq!(kept(&report), [(oldest, KeepReason::Oldest)]);
}

#[test]
fn a_folder_is_as_old_as_its_newest_entry() {
    let mut world = World::default();
    let [_, older] = [("a", 200), ("b", 100)].map(|(name, modified)| {
        let dir = world.dir(TOP, name);
        let file_id = world.fixture().next_file_id();
        world.name_of(dir, file_id, "f", &plain(SMALL), modified);
        dir
    });
    let (_, report) = report(world);
    assert_eq!(kept(&report), [(older, KeepReason::Oldest)]);
}

#[test]
fn the_shortest_path_is_kept_then_the_first_by_name() {
    let mut world = World::default();
    let content = plain(SMALL);
    let z = world.dir(TOP, "z");
    let b = world.dir(TOP, "b");
    world.file(z, "f", &content);
    let deeper = world.dir(b, "a");
    world.file(deeper, "f", &content);
    let shallow = world.file(TOP, "f", &content);
    let first = [world.file(z, "g", b"one"), world.file(b, "g", b"one")];
    let same = [
        world.file(TOP, "h", b"other"),
        world.file(TOP, "h", b"other"),
    ];
    let (_, report) = report(world);
    let reason = KeepReason::ShortestPath;
    assert_eq!(
        kept(&report),
        [(shallow, reason), (same[0], reason), (first[1], reason)]
    );
}

#[test]
fn at_the_same_depth_the_shorter_name_is_kept() {
    let mut world = World::default();
    // By order of names a space comes before a dot, which would keep the second copy.
    let content = plain(SMALL);
    world.file(TOP, "setup (1).exe", &content);
    world.file(TOP, "setup - Copy.exe", &content);
    let plain_name = world.file(TOP, "setup.exe", &content);
    // Characters count, not bytes: this one has three in six bytes.
    world.file(TOP, "abcd", b"one");
    let accented = world.file(TOP, "\u{e8}\u{e8}\u{e8}", b"one");
    // The name of the copy itself counts, not those of the folders above it.
    let long = world.dir(TOP, "a");
    let short = world.dir(TOP, "bbbbbbbb");
    world.file(long, "report (1).txt", b"other");
    let in_short = world.file(short, "report.txt", b"other");
    let (_, report) = report(world);
    let mut found = kept(&report);
    found.sort_unstable_by_key(|(node, _)| node.0);
    let reason = KeepReason::ShortestPath;
    assert_eq!(
        found,
        [(plain_name, reason), (accented, reason), (in_short, reason)]
    );
}

#[test]
fn of_two_equal_folders_the_shorter_name_is_kept() {
    let mut world = World::default();
    world.copy(TOP, "Copy of photos");
    let photos = world.copy(TOP, "photos");
    let (_, report) = report(world);
    assert_eq!(kept(&report), [(photos, KeepReason::ShortestPath)]);
}

#[test]
fn a_folder_with_an_unread_file_is_not_compared() {
    let mut world = World::default();
    let pair = ["a", "b"].map(|name| world.copy(TOP, name));
    world.copy(TOP, "c");
    let broken = world.files[5];
    let (tree, disk) = world.finish();
    let faults = Faults {
        no_open: true,
        ..Faults::default()
    };
    disk.set_faults(broken, faults);
    let report = run(&tree, &disk, &[]);
    assert_eq!(folders(&report), [pair.to_vec()]);
    assert_eq!(report.unread.len(), 1);
}

#[test]
fn within_limits_the_folders_compared() {
    let mut world = World::default();
    let inside = world.dir(TOP, "inside");
    let pair = ["a", "b"].map(|name| world.copy(inside, name));
    world.copy(TOP, "outside");
    let (tree, disk) = world.finish();
    let options = Options {
        within: Some(inside),
        ..options(1)
    };
    let report = find(&tree, &disk, &options, &[], &Progress::default()).unwrap();
    assert_eq!(members(&report), [pair.to_vec()]);
}

#[test]
fn cancelling_while_folders_are_read_keeps_the_fingerprints() {
    let mut world = World::default();
    for name in ["a", "b"] {
        world.copy(TOP, name);
    }
    let first = world.files[0];
    let (tree, disk) = world.finish();
    // No file is large enough to be compared by itself.
    let options = Options {
        min_size: (LARGE + SMALL) as u64,
        ..options(1)
    };
    let progress = Arc::new(Progress::default());
    disk.cancel_after(1, &progress);
    let cancelled = find(&tree, &disk, &options, &[], &progress).expect_err("cancelled");
    assert!(cancelled.fingerprints.is_empty());
    let progress = Arc::new(Progress::default());
    disk.cancel_after(LARGE as u64, &progress);
    let cancelled = find(&tree, &disk, &options, &[], &progress).expect_err("cancelled");
    let digested: Vec<(u64, bool)> = cancelled
        .fingerprints
        .iter()
        .map(|p| (p.file_id, p.full.is_some()))
        .collect();
    // Every file has its ends; the small ones and the first large one are done.
    let id = tree.file_id(first);
    let expected = [(id, true), (id + 1, true), (id + 3, false), (id + 4, true)];
    assert_eq!(digested, expected);
}

#[test]
fn very_deep_identical_folders_form_one_group() {
    let mut world = World::default();
    let pair = ["a", "b"].map(|name| {
        let top = world.dir(TOP, name);
        let mut dir = top;
        for _ in 0..100_000 {
            dir = world.dir(dir, "d");
        }
        world.file(dir, "f", &plain(SMALL));
        top
    });
    let (_, report) = report(world);
    assert_eq!(members(&report), [pair.to_vec()]);
}

/// A folder whose own entry takes `own` bytes, as directories do on NTFS.
fn sized_dir(world: &mut World, name: &str, own: u64) -> NodeId {
    let fixture = world.fixture();
    let file_id = fixture.next_file_id();
    fixture.sized(
        TOP,
        file_id,
        name.as_bytes(),
        (own, own),
        0,
        Flags::DIRECTORY,
    )
}

/// A file that takes `allocated` bytes on the disk, as a compressed one does.
fn packed(world: &mut World, parent: NodeId, name: &str, len: usize, allocated: u64) -> NodeId {
    let fixture = world.fixture();
    let file_id = fixture.next_file_id();
    let sizes = (len as u64, allocated);
    let node = fixture.sized(parent, file_id, name.as_bytes(), sizes, 0, Flags::default());
    world.disk.put(node, plain(len));
    node
}

#[test]
fn the_own_size_of_a_folder_does_not_count() {
    let mut world = World::default();
    let pair = [("a", 4096), ("b", 8192)].map(|(name, own)| {
        let dir = sized_dir(&mut world, name, own);
        world.file(dir, "f", &plain(SMALL));
        dir
    });
    let (tree, disk) = world.finish();
    let exact = Options {
        min_size: SMALL as u64,
        ..options(1)
    };
    let report = find(&tree, &disk, &exact, &[], &Progress::default()).unwrap();
    assert_eq!(members(&report), [pair.to_vec()]);
    let above = Options {
        min_size: SMALL as u64 + 1,
        ..options(1)
    };
    let report = find(&tree, &disk, &above, &[], &Progress::default()).unwrap();
    assert!(report.groups.is_empty());
}

#[test]
fn folders_whose_ends_differ_are_not_read_in_full() {
    let mut world = World::default();
    for (name, seed) in [("a", 1), ("b", 2)] {
        let dir = world.dir(TOP, name);
        let mut big = plain(LARGE);
        big[0] = seed;
        world.file(dir, "big", &big);
        world.file(dir, "other", &plain(LARGE + 1));
    }
    let files = world.files.clone();
    let (tree, disk) = world.finish();
    // No file is large enough to be compared by itself.
    let folders_only = Options {
        min_size: 2 * LARGE as u64,
        ..options(1)
    };
    let report = find(&tree, &disk, &folders_only, &[], &Progress::default()).unwrap();
    assert!(report.groups.is_empty());
    for node in files {
        assert_eq!(disk.served(node), 128 << 10);
    }
}

#[test]
fn a_folder_not_listed_completely_is_never_identical() {
    let mut world = World::default();
    let pairs = ["a", "b"].map(|name| {
        let dir = world.dir(TOP, name);
        let inner = world.copy(dir, "inner");
        (dir, inner)
    });
    let [(a, inner_a), (b, inner_b)] = pairs;
    let locked = world.dir(inner_a, "locked");
    world.dir(inner_b, "locked");
    let (tree, disk) = world.finish();
    let unreadable = [locked, NodeId(u32::MAX)];
    let options = Options {
        unreadable: &unreadable,
        ..options(1)
    };
    let report = find(&tree, &disk, &options, &[], &Progress::default()).unwrap();
    assert!(
        folders(&report)
            .iter()
            .all(|g| !g.contains(&a) && !g.contains(&inner_a))
    );
    assert!(
        folders(&report)
            .iter()
            .all(|g| !g.contains(&b) || !g.contains(&a))
    );
    // Their files still take part.
    assert_eq!(report.groups.len(), 2);
}

#[test]
fn what_is_recovered_is_counted_in_bytes_on_the_disk() {
    let mut world = World::default();
    let pair = [("a", 4096), ("b", 4096)].map(|(name, own)| {
        let dir = sized_dir(&mut world, name, own);
        packed(&mut world, dir, "big", LARGE, 100);
        packed(&mut world, dir, "small", SMALL, 10);
        dir
    });
    let loose = ["x", "y"].map(|name| packed(&mut world, TOP, name, 2 * SMALL, 7));
    let (_, report) = report(world);
    assert_eq!(members(&report), [pair.to_vec(), loose.to_vec()]);
    let recoverable: Vec<u64> = report.groups.iter().map(|g| g.recoverable).collect();
    assert_eq!(recoverable, [4096 + 100 + 10, 7]);
    assert_eq!(report.recoverable, 4096 + 100 + 10 + 7);
}
