use std::collections::HashSet;

use gigasift_core::change::Change;
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};

use crate::display::display_name;
use crate::host::{
    Host, HostError, LocalDateTime, OpenedScan, ScanSignals, ScanTarget, VolumeListing,
};
use crate::rows::{FolderRows, Page, RowKey, SortColumn, SortOrder, Viewport};
use crate::text::{Locale, TextKey, text};

const GENERATION: u64 = 8;
const COLUMNS: [SortColumn; 5] = [
    SortColumn::Name,
    SortColumn::Allocated,
    SortColumn::Share,
    SortColumn::Files,
    SortColumn::Modified,
];

struct DateHost;

impl Host for DateHost {
    fn volumes(&mut self) -> VolumeListing {
        unreachable!()
    }

    fn is_elevated(&self) -> bool {
        unreachable!()
    }

    fn open_scan(&mut self, _: &ScanTarget, _: ScanSignals) -> Result<OpenedScan, HostError> {
        unreachable!()
    }

    fn refresh_scan(
        &mut self,
        _: &ScanTarget,
        _: &mut OpenedScan,
        _: ScanSignals,
    ) -> Result<(), HostError> {
        unreachable!()
    }

    fn save_scan(&mut self, _: &mut OpenedScan) -> Result<(), HostError> {
        unreachable!()
    }

    fn display_path(&self, _: &[Vec<u8>]) -> String {
        unreachable!()
    }

    fn local_date(&self, time: i64) -> Option<LocalDateTime> {
        assert_ne!(time, i64::MIN);
        Some(LocalDateTime {
            year: 2026,
            month: 12,
            day: 29,
            hour: 19,
            minute: 35,
        })
    }
}

fn add(
    builder: &mut TreeBuilder,
    id: u64,
    parent: u64,
    name: &[u8],
    dir: bool,
    bytes: u64,
    date: i64,
) {
    builder.add(&Record {
        file_id: id,
        links: &[Link {
            parent_id: parent,
            name,
        }],
        logical: bytes * 2,
        allocated: bytes,
        modified: date,
        flags: if dir {
            Flags::DIRECTORY
        } else {
            Flags::default()
        },
    });
}

fn key(slot: u32) -> RowKey {
    RowKey {
        generation: GENERATION,
        slot,
    }
}

fn page(rows: &FolderRows, tree: &Tree, first: u64, limit: u16) -> Page {
    rows.page(tree, Viewport { first, limit }, &DateHost, Locale::En)
}

#[test]
fn restoring_many_paths_reads_each_folder_listing_once() {
    let mut builder = TreeBuilder::new(1, b"root");
    add(&mut builder, 2, 1, b"wide", true, 0, 0);
    for i in 0..300_000 {
        let directory = i < 2048;
        add(
            &mut builder,
            i + 3,
            2,
            format!("f{i:06}").as_bytes(),
            directory,
            0,
            0,
        );
        if directory {
            add(&mut builder, i + 300_003, i + 3, b"\xff", false, 1, 0);
        }
    }
    let tree = builder.finish();
    let row = |file_id| RowKey {
        generation: 7,
        slot: tree.nodes_of(file_id)[0].0,
    };
    let mut old = FolderRows::new(7, SortOrder::default());
    assert!(old.set_open(&tree, row(2), true));
    for id in 3..2051 {
        assert!(old.set_open(&tree, row(id), true));
    }
    assert!(old.set_current(&tree, row(300_003)));
    let memory = old.remember(&tree);
    let mut new = FolderRows::new(8, SortOrder::default());
    new.restore(&tree, memory);
    assert_eq!(new.restored_listings, 2050);
    assert_eq!(new.current(&tree), Some(key(row(300_003).slot)));
    assert_eq!(page(&new, &tree, 0, 3).total, 302_049);
    assert!(!new.set_open(&tree, row(3), false));
}

#[test]
fn a_wide_folder_pages_without_resorting_or_walking_the_prefix() {
    let mut builder = TreeBuilder::new(1, b"root");
    add(&mut builder, 2, 1, b"wide", true, 0, i64::MIN);
    for i in 0..300_000 {
        add(
            &mut builder,
            i + 3,
            2,
            format!("f{i:06}").as_bytes(),
            false,
            1,
            i64::MIN,
        );
    }
    let tree = builder.finish();
    let mut rows = FolderRows::new(GENERATION, SortOrder::default());
    assert!(rows.set_open(&tree, key(1), true));

    let end = page(&rows, &tree, 299_997, 4);
    assert_eq!(end.total, 300_001);
    assert_eq!(end.rows.len(), 4);
    assert_eq!(end.rows[0].cells.name, "f299996");
    assert_eq!(end.rows[3].cells.name, "f299999");
    assert_eq!(page(&rows, &tree, 0, u16::MAX).rows.len(), 256);

    rows.visits.set(0);
    rows.formatted.set(0);
    for i in 0..1000 {
        let first = 299_937 - i * 271;
        assert_eq!(page(&rows, &tree, first, 64).rows.len(), 64);
    }
    assert_eq!(rows.formatted.get(), 64_000);
    assert!(rows.visits.get() < 160_000, "{}", rows.visits.get());

    assert!(rows.set_open(&tree, key(1), false));
    assert_eq!(page(&rows, &tree, 0, 1).total, 1);
    assert!(rows.set_open(&tree, key(1), true));
    assert_eq!(page(&rows, &tree, 299_997, 4).rows, end.rows);
    assert_eq!(rows.folders.borrow()[&NodeId(1)].sorts, 1);

    assert!(rows.set_open(&tree, key(1), false));
    rows.set_sort(SortOrder {
        column: SortColumn::Name,
        descending: true,
    });
    assert_eq!(rows.folders.borrow()[&NodeId(1)].sorts, 1);
    assert!(rows.set_open(&tree, key(1), true));
    assert_eq!(page(&rows, &tree, 1, 1).rows[0].cells.name, "f299999");
    rows.set_sort(SortOrder {
        column: SortColumn::Name,
        descending: false,
    });
    assert_eq!(page(&rows, &tree, 1, 1).rows[0].cells.name, "f000000");
    rows.set_sort(SortOrder::default());
    assert_eq!(rows.folders.borrow()[&NodeId(1)].sorts, 2);
}

#[test]
fn folder_cells_use_branch_totals_and_display_names() {
    let mut builder = TreeBuilder::new(1, b"root");
    add(&mut builder, 2, 1, b"a\x1b\xed\xa0\x80", true, 0, i64::MIN);
    add(&mut builder, 3, 2, b"file", false, 4096, 89);
    add(&mut builder, 4, 1, b"b", false, 12288, i64::MIN);
    let tree = builder.finish();
    let rows = FolderRows::new(GENERATION, SortOrder::default());
    let p = rows.page(
        &tree,
        Viewport { first: 0, limit: 2 },
        &DateHost,
        Locale::It,
    );
    let [file, folder] = p.rows.as_slice() else {
        panic!("expected two rows")
    };
    assert_eq!(folder.cells.name, "a<U+001B><U+D800>");
    assert_eq!(folder.allocated, 4096);
    assert_eq!(folder.share, Some(2500));
    assert_eq!(folder.files, 1);
    assert_eq!(folder.modified, Some(89));
    assert_eq!(folder.cells.allocated, "4,0 KiB");
    assert_eq!(folder.cells.share, "25,00%");
    assert_eq!(folder.cells.files, "1");
    assert_eq!(folder.cells.modified, "29/12/2026 19:35");
    assert_eq!(file.cells.modified, "—");
    assert_eq!(page(&rows, &tree, 1, 1).rows[0].cells.share, "25.00%");
    assert_eq!(text(Locale::It, TextKey::Allocated), "Spazio su disco");
    assert_eq!(text(Locale::En, TextKey::Modified), "Modified");
}

#[test]
fn shares_inside_a_folder_are_of_the_whole_scan() {
    let mut builder = TreeBuilder::new(1, b"root");
    add(&mut builder, 2, 1, b"folder", true, 0, i64::MIN);
    add(&mut builder, 3, 2, b"file", false, 25_000, i64::MIN);
    add(&mut builder, 4, 2, b"tiny", false, 1, i64::MIN);
    add(&mut builder, 5, 2, b"empty", false, 0, i64::MIN);
    add(&mut builder, 6, 1, b"other", false, 74_999, i64::MIN);
    let tree = builder.finish();
    let mut rows = FolderRows::new(GENERATION, SortOrder::default());
    assert!(rows.set_open(&tree, key(1), true));
    let shown = page(&rows, &tree, 0, 9).rows;
    let shares: Vec<_> = shown.iter().map(|row| row.cells.share.as_str()).collect();
    assert_eq!(shares, ["74.99%", "25.00%", "25.00%", "<0.01%", "0.00%"]);
}

#[test]
fn only_visible_branches_of_this_generation_can_change() {
    let mut builder = TreeBuilder::new(1, b"root");
    add(&mut builder, 2, 1, b"outer", true, 0, i64::MIN);
    add(&mut builder, 3, 2, b"inner", true, 0, i64::MIN);
    add(&mut builder, 4, 3, b"file", false, 0, i64::MIN);
    add(&mut builder, 5, 1, b"empty", true, 0, i64::MIN);
    let tree = builder.finish();
    let mut rows = FolderRows::new(GENERATION, SortOrder::default());
    let initial = page(&rows, &tree, 0, 256);
    assert_eq!(initial.generation, GENERATION);
    assert_eq!(initial.rows[0].cells.share, "—");
    assert!(!initial.rows[0].expandable);
    for bad in [
        key(0),
        key(2),
        key(3),
        key(4),
        key(u32::MAX),
        RowKey {
            generation: GENERATION - 1,
            slot: 1,
        },
    ] {
        assert!(!rows.set_open(&tree, bad, true));
    }
    assert_eq!(page(&rows, &tree, 0, 256), initial);
    assert!(rows.set_open(&tree, key(1), true));
    assert!(rows.set_open(&tree, key(2), true));
    assert!(!rows.set_open(&tree, key(3), true));
    let opened = page(&rows, &tree, 0, 256);
    assert!(opened.revision > initial.revision);
    assert!(rows.folders.borrow()[&NodeId(1)].layout.is_some());
    assert!(rows.set_open(&tree, key(1), false));
    assert!(rows.folders.borrow()[&NodeId(1)].layout.is_none());
    assert!(!rows.set_open(&tree, key(2), false));
    assert!(rows.set_open(&tree, key(1), true));
    assert!(rows.folders.borrow()[&NodeId(1)].layout.is_some());
    assert_eq!(rows.folders.borrow()[&NodeId(1)].sorts, 1);
    assert!(!rows.set_open(&tree, key(1), true));
    let reopened = page(&rows, &tree, 0, 256);
    assert_eq!(reopened.rows, opened.rows);
    assert!(reopened.revision > opened.revision);
    rows.set_sort(SortOrder::default());
    assert_eq!(page(&rows, &tree, 0, 256), reopened);
    for first in [4, u64::MAX] {
        let beyond = page(&rows, &tree, first, u16::MAX);
        assert_eq!((beyond.first, beyond.total), (first, 4));
        assert!(beyond.rows.is_empty());
    }
    assert!(page(&rows, &tree, 0, 0).rows.is_empty());

    let empty = TreeBuilder::new(1, b"empty").finish();
    let empty_rows = FolderRows::new(GENERATION, SortOrder::default());
    let empty_page = page(&empty_rows, &empty, 0, 256);
    assert_eq!(empty_page.total, 0);
    assert!(empty_page.rows.is_empty());
}

#[test]
fn a_tree_with_a_freed_slot_projects_only_live_nodes() {
    let mut builder = TreeBuilder::new(0, b"root");
    add(&mut builder, 1, 0, b"gone", true, 0, 0);
    add(&mut builder, 2, 0, b"kept", true, 0, 0);
    add(&mut builder, 3, 2, b"file", false, 1, 0);
    let mut tree = builder.finish();
    tree.apply(&[Change::Remove { file_id: 1 }]);
    assert!(!tree.contains(NodeId(1)));
    assert_eq!(tree.id_limit(), 4);

    let mut rows = FolderRows::new(GENERATION, SortOrder::default());
    let closed = page(&rows, &tree, 0, 4);
    assert_eq!(closed.total, 1);
    assert_eq!(closed.rows[0].key, key(2));
    assert!(!rows.set_open(&tree, key(1), true));
    assert_eq!(page(&rows, &tree, 0, 4), closed);
    assert!(rows.set_open(&tree, key(2), true));
    let child = page(&rows, &tree, 1, 4);
    assert_eq!(child.total, 2);
    assert_eq!((child.rows[0].key, child.rows[0].depth), (key(3), 1));
}

#[test]
fn a_deep_branch_is_walked_without_recursion() {
    const DEPTH: u32 = 4096;
    let mut builder = TreeBuilder::new(0, b"root");
    for i in 1..=DEPTH {
        add(
            &mut builder,
            i.into(),
            (i - 1).into(),
            b"next",
            i < DEPTH,
            1,
            0,
        );
    }
    add(
        &mut builder,
        u64::from(DEPTH + 1),
        0,
        b"sibling",
        false,
        1,
        -1,
    );
    let tree = builder.finish();
    let mut rows = FolderRows::new(GENERATION, SortOrder::default());
    for i in 1..DEPTH {
        assert!(rows.set_open(&tree, key(i), true));
    }
    let last = page(&rows, &tree, u64::from(DEPTH - 3), 64);
    assert_eq!(last.total, u64::from(DEPTH + 1));
    assert_eq!(last.rows.len(), 4);
    assert_eq!(last.rows[2].depth, DEPTH - 1);
    assert_eq!((last.rows[3].key, last.rows[3].depth), (key(DEPTH + 1), 0));
    rows.set_sort(SortOrder {
        column: SortColumn::Modified,
        descending: true,
    });
    assert!(rows.set_open(&tree, key(1), false));
    assert_eq!(page(&rows, &tree, 0, 64).total, 2);
    assert!(rows.set_open(&tree, key(1), true));
    assert_eq!(page(&rows, &tree, u64::from(DEPTH - 3), 64).rows, last.rows);
}

#[test]
fn thousands_of_open_siblings_keep_rank_and_updates_indexed() {
    const WIDE: u32 = 300_000;
    const STEP: u32 = 32;
    let mut builder = TreeBuilder::new(0, b"root");
    for i in 1..=WIDE {
        add(
            &mut builder,
            i.into(),
            0,
            format!("f{i:06}").as_bytes(),
            i % STEP == 0,
            1,
            0,
        );
    }
    for i in (STEP..=WIDE).step_by(STEP as usize) {
        add(
            &mut builder,
            u64::from(WIDE + i),
            i.into(),
            b"child",
            false,
            1,
            0,
        );
    }
    let tree = builder.finish();
    let mut rows = FolderRows::new(
        GENERATION,
        SortOrder {
            column: SortColumn::Name,
            descending: false,
        },
    );
    assert_eq!(page(&rows, &tree, 0, 1).total, u64::from(WIDE));
    for i in (STEP..=WIDE).step_by(STEP as usize) {
        assert!(rows.set_open(&tree, key(i), true));
    }
    let total = u64::from(WIDE + WIDE / STEP);
    let end = page(&rows, &tree, total - 4, 4);
    assert_eq!(end.total, total);
    assert_eq!(
        end.rows
            .iter()
            .map(|r| r.cells.name.as_str())
            .collect::<Vec<_>>(),
        ["f299998", "f299999", "f300000", "child"]
    );

    rows.visits.set(0);
    for i in 0..1000 {
        assert_eq!(page(&rows, &tree, total - 64 - i * 277, 64).rows.len(), 64);
    }
    assert!(rows.visits.get() < 160_000, "{}", rows.visits.get());

    let updates = |rows: &FolderRows| {
        rows.folders.borrow()[&tree.root()]
            .layout
            .as_ref()
            .unwrap()
            .extras
            .updates
    };
    let before = updates(&rows);
    assert!(rows.set_open(&tree, key(STEP), false));
    assert_eq!(page(&rows, &tree, total - 5, 4).rows, end.rows);
    assert!(rows.set_open(&tree, key(STEP), true));
    assert!(updates(&rows) - before <= 2 * 19);

    let sorts = |rows: &FolderRows| {
        rows.folders
            .borrow()
            .values()
            .map(|f| f.sorts)
            .sum::<usize>()
    };
    let before = sorts(&rows);
    rows.set_sort(SortOrder::default());
    assert_eq!(sorts(&rows), before);
    assert!(page(&rows, &tree, total, 4).rows.is_empty());
    assert_eq!(sorts(&rows), before);
    assert_eq!(page(&rows, &tree, 0, 1).rows[0].key, key(STEP));
    assert_eq!(sorts(&rows), before + 1);
    let first = page(&rows, &tree, 0, 4);
    assert_eq!(first.rows[2].key, key(2 * STEP));
    assert_eq!(first.rows[3].depth, 1);
    assert_eq!(sorts(&rows), before + 3);

    rows.set_sort(SortOrder {
        column: SortColumn::Modified,
        descending: true,
    });
    assert_eq!(sorts(&rows), before + 3);
    assert_eq!(page(&rows, &tree, total - 4, 4).rows, end.rows);
    assert_eq!(sorts(&rows), before + 5);
}

fn flatten(tree: &Tree, opened: &HashSet<NodeId>, sort: SortOrder, out: &mut Vec<(NodeId, u32)>) {
    let mut pending = Vec::new();
    pending.extend(
        sorted_children(tree, tree.root(), sort)
            .into_iter()
            .rev()
            .map(|node| (node, 0)),
    );
    while let Some((node, depth)) = pending.pop() {
        out.push((node, depth));
        if opened.contains(&node) {
            let children = sorted_children(tree, node, sort);
            pending.extend(children.into_iter().rev().map(|child| (child, depth + 1)));
        }
    }
}

fn sorted_children(tree: &Tree, parent: NodeId, sort: SortOrder) -> Vec<NodeId> {
    let mut children: Vec<_> = tree.children(parent).collect();
    children.sort_by(|&a, &b| {
        let left = tree.totals(a);
        let right = tree.totals(b);
        let by_name = tree.name(a).cmp(tree.name(b));
        let order = match sort.column {
            SortColumn::Name => by_name,
            SortColumn::Allocated | SortColumn::Share => left.allocated.cmp(&right.allocated),
            SortColumn::Files => left.files.cmp(&right.files),
            SortColumn::Modified => left.newest.cmp(&right.newest),
        };
        (if sort.descending {
            order.reverse()
        } else {
            order
        })
        .then(by_name)
        .then(a.0.cmp(&b.0))
    });
    children
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

#[test]
fn random_pages_match_a_plain_flattening() {
    let mut rng = Random(0x971c_8f27_6e94_12a3);
    let mut batches = 0;
    let names: &[&[u8]] = &[
        b"same",
        b"same",
        b"a",
        b"Z",
        b"a\x1b",
        b"\xfe",
        b"\xff",
        b"\xed\xa0\x80",
    ];
    for _ in 0..300 {
        let mut builder = TreeBuilder::new(0, b"root");
        let mut parents = vec![0];
        let count = rng.below(140) + 1;
        for i in 1..=count as u64 {
            let parent = parents[rng.below(parents.len())];
            let dir = rng.below(4) == 0;
            add(
                &mut builder,
                i,
                parent,
                names[rng.below(names.len())],
                dir,
                [0, 1, 2, 16_384][rng.below(4)],
                [i64::MIN, 0, 5][rng.below(3)],
            );
            if dir {
                parents.push(i);
            }
        }
        let tree = builder.finish();
        let mut sort = SortOrder::default();
        let mut rows = FolderRows::new(GENERATION, sort);
        let mut opened = HashSet::new();
        let mut flat = Vec::new();
        for step in 0..40 {
            flat.clear();
            flatten(&tree, &opened, sort, &mut flat);
            let limit = (rng.below(17) + 1) as u16;
            for first in (0..=flat.len()).step_by(limit.into()).chain([flat.len()]) {
                let p = page(&rows, &tree, first as u64, limit);
                let expected = &flat[first..(first + usize::from(limit)).min(flat.len())];
                assert_eq!(p.total, flat.len() as u64);
                assert_eq!(p.rows.len(), expected.len());
                for (row, &(node, depth)) in p.rows.iter().zip(expected) {
                    assert_eq!((row.key, row.depth), (key(node.0), depth));
                    assert_eq!(row.open, opened.contains(&node));
                    assert_eq!(row.expandable, tree.children(node).next().is_some());
                    assert_eq!(row.cells.name, display_name(tree.name(node)));
                }
            }
            if step % 4 == 0 {
                let nested = flat.iter().find_map(|&(inner, _)| {
                    let outer = tree.parent(inner)?;
                    (opened.contains(&outer) && opened.contains(&inner)).then_some((outer, inner))
                });
                if let Some((outer, _)) = nested {
                    assert!(rows.set_open(&tree, key(outer.0), false));
                }
                sort = SortOrder {
                    column: COLUMNS[rng.below(COLUMNS.len())],
                    descending: rng.below(2) == 0,
                };
                rows.set_sort(sort);
                if let Some((outer, inner)) = nested {
                    assert!(rows.set_open(&tree, key(outer.0), true));
                    assert!(rows.set_open(&tree, key(inner.0), false));
                    assert!(opened.remove(&inner));
                    batches += 1;
                }
            } else {
                let (node, _) = flat[rng.below(flat.len())];
                let open = rng.below(2) == 0;
                let changed = tree.children(node).next().is_some()
                    && if open {
                        opened.insert(node)
                    } else {
                        opened.remove(&node)
                    };
                assert_eq!(rows.set_open(&tree, key(node.0), open), changed);
            }
        }
    }
    assert!(batches > 0);
}
