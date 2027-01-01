use std::cell::Cell;
use std::path::MAIN_SEPARATOR_STR;

use gigasift_actions::PlaceKind;
use gigasift_core::record::{Link, Record};
use gigasift_core::tree::TreeBuilder;

use super::*;

const GIB: u64 = 1 << 30;

/// Files by their path with `/` under `root`, each with its size and what it takes.
fn built(files: &[(&str, u64, u64)]) -> Tree {
    let mut builder = TreeBuilder::new(1, b"root");
    let mut known = vec![(String::new(), 1)];
    for &(path, logical, allocated) in files {
        let mut parent = 1;
        for (end, _) in path.match_indices('/').chain([(path.len(), "")]) {
            let so_far = &path[..end];
            if let Some((_, id)) = known.iter().find(|(known, _)| known == so_far) {
                parent = *id;
                continue;
            }
            let id = known.len() as u64 + 1;
            let is_file = end == path.len();
            let size = |bytes| if is_file { bytes } else { 0 };
            builder.add(&Record {
                file_id: id,
                links: &[Link {
                    parent_id: parent,
                    name: so_far.rsplit('/').next().unwrap().as_bytes(),
                }],
                logical: size(logical),
                allocated: size(allocated),
                modified: 0,
                flags: if is_file {
                    Flags::default()
                } else {
                    Flags::DIRECTORY
                },
            });
            known.push((so_far.to_owned(), id));
            parent = id;
        }
    }
    builder.finish()
}

fn node(tree: &Tree, path: &str) -> NodeId {
    path.split('/').fold(tree.root(), |folder, name| {
        let mut children = tree.children(folder);
        let child = children.find(|&child| tree.name(child) == name.as_bytes());
        child.unwrap_or_else(|| panic!("no {path}"))
    })
}

fn full(path: &str) -> String {
    format!("root/{path}").replace('/', MAIN_SEPARATOR_STR)
}

fn names(tree: &Tree, nodes: impl IntoIterator<Item = NodeId>) -> Vec<String> {
    let name = |node| String::from_utf8(tree.name(node).to_vec()).unwrap();
    nodes.into_iter().map(name).collect()
}

/// The names of the folders that are proposed, if everything saves `percent`.
fn proposed(tree: &Tree, within: &Within<'_>, percent: u64) -> Vec<String> {
    let mut found = Vec::new();
    let left = advise(
        tree,
        within,
        Least::default(),
        |_, item| Some(item.allocated / 100 * (100 - percent)),
        |step| {
            if let Step::Found(advised) = step {
                found.push(advised.node);
            }
        },
        Instant::now,
    );
    assert_eq!(left, Ok(0));
    names(tree, found)
}

#[test]
fn a_folder_has_to_be_large_and_to_save_enough() {
    let tree = built(&[
        ("Programs/Large/a", GIB, GIB),
        ("Programs/Larger/a", 2 * GIB, 2 * GIB),
        ("Programs/Small/a", GIB - 1, GIB - 1),
        ("Programs/loose", 4 * GIB, 4 * GIB),
        ("Elsewhere/Large/a", 3 * GIB, 3 * GIB),
    ]);
    let folders = [full("Programs")];
    let within = Within {
        program_folders: &folders,
        ..Within::default()
    };
    assert_eq!(proposed(&tree, &within, 16), ["Larger", "Large"]);
    assert!(proposed(&tree, &within, 14).is_empty());
    assert!(proposed(&tree, &Within::default(), 50).is_empty());
}

#[test]
fn a_program_that_is_installed_anywhere_is_looked_at_once() {
    let tree = built(&[
        ("Programs/Kite/a", GIB, GIB),
        ("Work/Atelier/a", 2 * GIB, 2 * GIB),
    ]);
    let folders = [full("Programs")];
    let programs = ["Programs/Kite", "Work/Atelier"].map(|path| node(&tree, path));
    let within = Within {
        program_folders: &folders,
        programs: &programs,
        ..Within::default()
    };
    assert_eq!(proposed(&tree, &within, 50), ["Atelier", "Kite"]);
}

#[test]
fn what_lies_in_another_is_counted_once() {
    let tree = built(&[
        // A store, with more in its games than beside them.
        ("Programs/Steam/client", GIB, GIB),
        ("Programs/Steam/steamapps/common/Kites/a", 2 * GIB, 2 * GIB),
        ("Programs/Steam/steamapps/common/Boats/a", 3 * GIB, 3 * GIB),
        // A program, with a small part that is listed apart.
        ("Programs/Atelier/a", 5 * GIB, 5 * GIB),
        ("Programs/Atelier/Brushes/a", GIB, GIB),
        ("Library/SteamApps/Common/Trains/a", GIB, GIB),
        ("Games/Epic Games/Planes/a", GIB, GIB),
    ]);
    let folders = [full("Programs")];
    let programs = [node(&tree, "Programs/Atelier/Brushes")];
    let within = Within {
        program_folders: &folders,
        programs: &programs,
        ..Within::default()
    };
    let mut found = proposed(&tree, &within, 50);
    assert_eq!(found[0], "Atelier");
    found.sort();
    assert_eq!(found, ["Atelier", "Boats", "Kites", "Planes", "Trains"]);
}

#[test]
fn what_is_compressed_already_is_not_proposed_again() {
    let tree = built(&[
        ("Programs/Done/a", 4 * GIB, 2 * GIB),
        ("Programs/Done/b", GIB, GIB),
        ("Programs/Half/a", 4 * GIB, 2 * GIB),
        ("Programs/Half/b", 2 * GIB, 2 * GIB),
    ]);
    let folders = [full("Programs")];
    let within = Within {
        program_folders: &folders,
        ..Within::default()
    };
    let mut found = Vec::new();
    // Only what is not compressed gets smaller, by a fifth.
    let expected = |plan: &InPlacePlan<'_>, item: &InPlaceItem| {
        let files = item.files.iter().map(|&file| plan.tree().own(file));
        let sizes = files.map(|own| {
            if own.allocated < own.logical {
                own.allocated
            } else {
                own.allocated / 10 * 6
            }
        });
        Some(sizes.sum())
    };
    let least = Least {
        percent: 15,
        ..Least::default()
    };
    let tell = |step| {
        if let Step::Found(advised) = step {
            found.push(advised.node);
        }
    };
    advise(&tree, &within, least, expected, tell, Instant::now).unwrap();
    assert_eq!(names(&tree, found), ["Half"]);
}

#[test]
fn nothing_that_is_ignored_or_protected_is_proposed() {
    let tree = built(&[
        ("Programs/Ignored/a", GIB, GIB),
        ("Programs/Holds/inner/a", GIB, GIB),
        ("Programs/Locked/a", GIB, GIB),
        ("Programs/Cloud/a", GIB, GIB),
        ("Programs/Installed/a", GIB, GIB),
    ]);
    let folders = [full("Programs")];
    let ignored = ["Programs/Ignored", "Programs/Holds/inner"].map(|path| node(&tree, path));
    let place = |path, kind| Place {
        node: node(&tree, path),
        kind,
    };
    let places = [
        place("Programs", PlaceKind::RootOnly),
        place("Programs/Locked", PlaceKind::Locked),
        place("Programs/Cloud", PlaceKind::Synced),
        place("Programs/Installed", PlaceKind::Program),
    ];
    // One that says it is installed in the folder of them all does not hide the others.
    let programs = [node(&tree, "Programs")];
    let within = Within {
        places: &places,
        program_folders: &folders,
        programs: &programs,
        ignored: &ignored,
    };
    assert_eq!(proposed(&tree, &within, 50), ["Installed"]);
}

#[test]
fn past_its_time_or_stopped_it_tells_how_many_are_left() {
    let tree = built(&[
        ("Programs/A/a", 3 * GIB, 3 * GIB),
        ("Programs/B/a", 2 * GIB, 2 * GIB),
        ("Programs/C/a", GIB, GIB),
    ]);
    let folders = [full("Programs")];
    let within = Within {
        program_folders: &folders,
        ..Within::default()
    };
    let begun = Instant::now();
    let gone = Cell::new(Duration::ZERO);
    let steps = Cell::new(0);
    let mut told = Vec::new();
    let slow = |_: &InPlacePlan<'_>, _: &InPlaceItem| {
        steps.set(steps.get() + 1);
        gone.set(gone.get() + TIME / 2);
        Some(1)
    };
    let now = || begun + gone.get();
    let left = advise(
        &tree,
        &within,
        Least::default(),
        slow,
        |step| told.push(step),
        now,
    );
    assert_eq!((left, steps.get()), (Ok(1), 2));
    assert_eq!(told[0], Step::Estimating { number: 1, of: 3 });
    assert!(matches!(&told[1], Step::Found(advised) if advised.before == 3 * GIB));

    let stopped = |_: &InPlacePlan<'_>, item: &InPlaceItem| {
        (item.allocated > 2 * GIB).then_some(item.allocated)
    };
    let left = advise(
        &tree,
        &within,
        Least::default(),
        stopped,
        |_| {},
        Instant::now,
    );
    assert_eq!(left, Ok(2));
}
