use std::time::{Duration, Instant};

use gigasift_core::record::{Link, Record};
use gigasift_core::tree::TreeBuilder;

use super::layout::{Placed, What, place};
use super::*;

const SIZE: (f32, f32) = (900.0, 600.0);

fn build(root: &[u8], entries: &[(u64, u64, &[u8], bool, u64)]) -> Tree {
    let mut builder = TreeBuilder::new(1, root);
    for &(file_id, parent_id, name, directory, allocated) in entries {
        builder.add(&Record {
            file_id,
            flags: if directory {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
            logical: allocated,
            allocated,
            modified: 0,
            links: &[Link { parent_id, name }],
        });
    }
    builder.finish()
}

fn node(tree: &Tree, name: &str) -> NodeId {
    let all = (2..).map_while(|id| tree.nodes_of(id).first().copied());
    all.into_iter()
        .find(|&node| tree.name(node) == name.as_bytes())
        .unwrap()
}

fn whole(tree: &Tree) -> Vec<Placed> {
    place(tree, tree.root(), SIZE.0, SIZE.1)
}

fn surface(placed: &Placed) -> f32 {
    placed.area.width() * placed.area.height()
}

#[test]
fn names_tell_what_a_file_is() {
    let tree = build(
        b"C:",
        &[
            (2, 1, b"Film.MKV", false, 1),
            (3, 1, b"archive.tar.gz", false, 1),
            (4, 1, b".png", false, 1),
            (5, 1, b"plain", false, 1),
            (6, 1, b"ends.", false, 1),
            (7, 1, b"PageFile.sys", false, 1),
            (8, 1, b"Windows", true, 0),
            (9, 8, b"System32", true, 0),
            (10, 9, b"picture.png", false, 1),
            (11, 1, b"Games", true, 0),
            (12, 11, b"pagefile.sys", false, 1),
            (13, 11, b"Windows", true, 0),
            (14, 13, b"setup.exe", false, 1),
        ],
    );
    let kind = |name| {
        let node = node(&tree, name);
        kind_of(&tree, node, is_of_system(&tree, tree.parent(node).unwrap()))
    };
    for (name, expected) in [
        ("Film.MKV", FileKind::Video),
        ("archive.tar.gz", FileKind::Archive),
        (".png", FileKind::Other),
        ("plain", FileKind::Other),
        ("ends.", FileKind::Other),
        ("PageFile.sys", FileKind::System),
        ("picture.png", FileKind::System),
        ("pagefile.sys", FileKind::Other),
        ("setup.exe", FileKind::Program),
    ] {
        assert_eq!(kind(name), expected, "{name}");
    }
}

#[test]
fn a_scanned_folder_has_no_files_of_the_system() {
    let tree = build(
        b"D:\\Backup",
        &[(2, 1, b"Windows", true, 0), (3, 2, b"a.png", false, 1)],
    );
    let file = node(&tree, "a.png");
    assert!(!is_of_system(&tree, tree.parent(file).unwrap()));
}

#[test]
fn small_items_are_put_together_and_empty_ones_left_out() {
    let mut names = Vec::new();
    for index in 0..1000 {
        names.push(format!("small {index:04}"));
    }
    let mut entries: Vec<(u64, u64, &[u8], bool, u64)> = vec![
        (2, 1, b"large", false, 1 << 30),
        (3, 1, b"half", false, 1 << 29),
        (4, 1, b"nothing", false, 0),
    ];
    for (index, name) in names.iter().enumerate() {
        entries.push((5 + index as u64, 1, name.as_bytes(), false, 4096));
    }
    let tree = build(b"root", &entries);
    let placed = whole(&tree);
    assert_eq!(placed.len(), 3);
    assert_eq!(placed[2].what, What::Others(1000));
    assert_eq!(placed[2].bytes, 1000 * 4096);
    let total: u64 = placed.iter().map(|placed| placed.bytes).sum();
    assert_eq!(total, tree.totals(tree.root()).allocated);
}

#[test]
fn the_number_of_rectangles_has_a_limit() {
    let names: Vec<_> = (0..90_000).map(|index| format!("{index:05}")).collect();
    let mut entries: Vec<(u64, u64, &[u8], bool, u64)> = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let folder = index < 300;
        let parent = if folder { 1 } else { 2 + index as u64 % 300 };
        let bytes = if folder { 0 } else { 1 << 20 };
        entries.push((2 + index as u64, parent, name.as_bytes(), folder, bytes));
    }
    let tree = build(b"root", &entries);
    let placed = place(&tree, tree.root(), 20_000.0, 20_000.0);
    assert!(placed.len() <= 800, "{}", placed.len());
    let top: Vec<_> = placed.iter().filter(|p| p.inside.is_none()).collect();
    assert_eq!(top.len(), 241);
    let total: u64 = top.iter().map(|placed| placed.bytes).sum();
    assert_eq!(total, tree.totals(tree.root()).allocated);
}

#[test]
fn a_folder_shows_what_it_holds_inside_itself() {
    let tree = build(
        b"root",
        &[
            (2, 1, b"folder", true, 0),
            (3, 2, b"b", false, 2 << 20),
            (4, 2, b"a", false, 2 << 20),
            (5, 2, b"deep", true, 0),
            (6, 5, b"deeper", false, 1 << 20),
            (7, 1, b"file", false, 5 << 20),
            (8, 1, b"empty", true, 0),
        ],
    );
    let placed = whole(&tree);
    let names: Vec<_> = placed
        .iter()
        .map(|placed| match placed.what {
            What::Node(node) => String::from_utf8(tree.name(node).to_vec()).unwrap(),
            What::Others(_) => panic!("nothing is small"),
        })
        .collect();
    // One level only, and the same each time.
    assert_eq!(names, ["file", "folder", "a", "b", "deep"]);
    assert!(placed[1].shows_inside && !placed[4].shows_inside);
    for inner in &placed[2..] {
        assert_eq!(inner.inside, Some(1));
        let (folder, area) = (placed[1].area, inner.area);
        assert!(area.left > folder.left && area.right < folder.right);
        assert!(area.top >= folder.top + LABEL && area.bottom < folder.bottom);
    }
    assert!((surface(&placed[0]) - surface(&placed[1])).abs() < 1.0);
}

#[test]
fn a_map_of_nothing_or_without_room_is_empty() {
    let tree = build(b"root", &[(2, 1, b"nothing", false, 0)]);
    assert!(whole(&tree).is_empty());
    let tree = build(b"root", &[(2, 1, b"a", false, 9)]);
    assert!(place(&tree, tree.root(), 0.0, 400.0).is_empty());
    assert_eq!(whole(&tree).len(), 1);
}

fn tile(left: f32, top: f32, right: f32, bottom: f32, inside: Option<usize>, slot: u32) -> Tile {
    Tile {
        key: (slot != 0).then(|| RowKey::new(1, slot)),
        kind: TileKind::Folder,
        inside,
        area: Area {
            left,
            top,
            right,
            bottom,
        },
        shows_inside: false,
        name: String::new(),
        allocated: String::new(),
        check: CheckState::Unavailable,
    }
}

#[test]
fn arrows_go_to_the_neighbour_and_out_of_a_folder() {
    use Towards::{Down, Left, Right, Up};
    let mut page = MapPage {
        generation: 1,
        path: Vec::new(),
        width: 300.0,
        height: 200.0,
        tiles: vec![
            tile(0.0, 0.0, 100.0, 200.0, None, 1),
            tile(100.0, 0.0, 300.0, 120.0, None, 2),
            tile(100.0, 120.0, 200.0, 200.0, None, 3),
            tile(200.0, 120.0, 300.0, 200.0, None, 0),
            tile(103.0, 20.0, 200.0, 117.0, Some(1), 4),
            tile(200.0, 20.0, 297.0, 117.0, Some(1), 5),
        ],
        current: None,
    };
    assert_eq!(page.next(Right), Some(0));
    let mut go = |slot, towards| {
        page.current = Some((empty_row(slot), TileKind::Folder));
        page.next(towards)
    };
    assert_eq!(go(1, Right), Some(1));
    assert_eq!(go(1, Left), None);
    assert_eq!(go(2, Down), Some(2));
    assert_eq!(go(3, Up), Some(1));
    // What was put together is no place to stop at.
    assert_eq!(go(3, Right), None);
    assert_eq!(go(4, Right), Some(5));
    assert_eq!(go(4, Left), Some(0));
    assert_eq!(go(5, Down), Some(2));
    assert_eq!(page.tile_at(150.0, 50.0), Some(4));
    assert_eq!(page.tile_at(150.0, 10.0), Some(1));
    assert_eq!(page.tile_at(300.0, 10.0), None);
}

fn empty_row(slot: u32) -> Row {
    Row {
        key: RowKey::new(1, slot),
        check: CheckState::Unavailable,
        depth: 0,
        is_directory: false,
        expandable: false,
        open: false,
        folder_path: None,
        program: None,
        allocated: 0,
        share: None,
        files: 0,
        modified: None,
        cells: crate::rows::RowCells {
            name: String::new(),
            allocated: String::new(),
            share: String::new(),
            files: String::new(),
            modified: String::new(),
        },
    }
}

/// The aim is 50 ms. Run with `cargo test --release -- --ignored a_large_folder --nocapture`.
#[test]
#[ignore = "only tells something in a release build"]
fn a_large_folder_is_laid_out_in_time() {
    let mut builder = TreeBuilder::new(1, b"root");
    let mut value = 1_u64;
    for index in 0..300_000_u64 {
        value = value
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        builder.add(&Record {
            file_id: index + 2,
            flags: Flags::default(),
            logical: 0,
            allocated: 4096 * (1 + (value >> 40)),
            modified: 0,
            links: &[Link {
                parent_id: 1,
                name: format!("file {index}.bin").as_bytes(),
            }],
        });
    }
    let tree = builder.finish();
    let mut times: Vec<_> = (0..100)
        .map(|_| {
            let start = Instant::now();
            std::hint::black_box(whole(&tree));
            start.elapsed()
        })
        .collect();
    times.sort_unstable();
    println!("median {:?}, 95th percentile {:?}", times[50], times[95]);
    assert!(times[95] < Duration::from_millis(50));
}
