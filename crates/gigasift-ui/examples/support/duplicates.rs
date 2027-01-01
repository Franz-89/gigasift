//! Invented duplicates, of files, folders and pictures, on invented items.

use std::{
    thread,
    time::{Duration, Instant},
};

use gigasift_app::{
    duplicates::{CopyFile, Finder, Picture, Previewer, SearchNotes, Sought},
    host::{HostError, OpenedScan},
    settings::Limits,
};
use gigasift_core::{
    record::{Flags, Link, Record},
    scan::Progress,
    tree::{NodeId, Tree, TreeBuilder},
};
use gigasift_dupes::{Group, KeepReason, Kind, Report};

const FOLDER: u64 = 2_100_000;
const MIB: u64 = 1 << 20;

/// The id, the folder, the name and the size. Those without a size are folders.
const ITEMS: [(u64, u64, &str, u64); 21] = [
    (FOLDER, 1, "Duplicate samples", 0),
    (FOLDER + 1, FOLDER, "Harbour at dusk.png", 48 * MIB),
    (FOLDER + 2, FOLDER, "Received", 0),
    (FOLDER + 3, FOLDER + 2, "Harbour at dusk (1).png", 48 * MIB),
    (FOLDER + 4, FOLDER + 2, "Harbour at dusk (2).png", 48 * MIB),
    (FOLDER + 5, FOLDER, "Long rehearsal.mp4", 3400 * MIB),
    (
        FOLDER + 6,
        FOLDER + 2,
        "Long rehearsal - copy.mp4",
        3400 * MIB,
    ),
    (FOLDER + 7, FOLDER, "Exhibition", 0),
    (FOLDER + 8, FOLDER + 7, "Floor plan.pdf", 420 * MIB),
    (FOLDER + 9, FOLDER + 7, "Posters.jpg", 260 * MIB),
    (FOLDER + 10, FOLDER, "Exhibition backup", 0),
    (FOLDER + 11, FOLDER + 10, "Floor plan.pdf", 420 * MIB),
    (FOLDER + 12, FOLDER + 10, "Posters.jpg", 260 * MIB),
    (
        FOLDER + 13,
        FOLDER + 2,
        "Floor plan to print.pdf",
        420 * MIB,
    ),
    (FOLDER + 14, FOLDER, "Meadow.jpg", 12 * MIB),
    (FOLDER + 15, FOLDER + 2, "Meadow.jpg", 12 * MIB),
    (FOLDER + 16, FOLDER, "Sound library.zip", 900 * MIB),
    (FOLDER + 17, FOLDER + 2, "Sound library.zip", 900 * MIB),
    (FOLDER + 18, FOLDER + 2, "Sound library (1).zip", 900 * MIB),
    (FOLDER + 19, FOLDER, "Notes", 2 * MIB),
    (FOLDER + 20, FOLDER + 2, "Notes", 2 * MIB),
];

pub fn add_items(builder: &mut TreeBuilder) {
    for (file_id, parent_id, name, size) in ITEMS {
        builder.add(&Record {
            file_id,
            links: &[Link {
                parent_id,
                name: name.as_bytes(),
            }],
            logical: size,
            allocated: size,
            modified: 1_589_448_600,
            flags: if size == 0 {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
        });
    }
}

/// Takes `step` for each part of a search, so that it can be watched and stopped.
pub struct Demo {
    pub step: Duration,
}

const PARTS: u64 = 12;

impl Finder for Demo {
    fn find(
        &self,
        scan: &OpenedScan,
        within: Option<NodeId>,
        limits: &Limits,
        progress: &Progress,
    ) -> Result<Sought, HostError> {
        for part in 0..PARTS {
            let end = Instant::now() + self.step;
            while Instant::now() < end && !progress.is_cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
            if progress.is_cancelled() {
                return Ok(Sought {
                    kept: true,
                    ..Sought::default()
                });
            }
            if part == 1 {
                progress.set_bytes_total(PARTS * 700 * MIB);
            }
            if part > 0 {
                progress.add_bytes(700 * MIB);
                progress.add_items(2);
            }
        }
        let tree = &scan.outcome.as_ref().expect("demo scan").tree;
        let inside = |node: NodeId| {
            let mut above = std::iter::successors(Some(node), |&node| tree.parent(node));
            within.is_none_or(|folder| above.any(|node| node == folder))
        };
        let groups: Vec<Group> = groups(tree)
            .into_iter()
            .filter(|group| {
                let large = tree.totals(group.keep).logical >= limits.duplicate_bytes;
                let mut members = group.members.iter();
                large && members.all(|&node| inside(node) && !limits.ignored.contains(&node))
            })
            .collect();
        Ok(Sought {
            report: Some(Report {
                recoverable: groups.iter().map(|group| group.recoverable).sum(),
                groups,
                unread: Vec::new(),
                fingerprints: Vec::new(),
            }),
            kept: true,
            notes: SearchNotes {
                internals_left_out: within.is_none(),
                ..SearchNotes::default()
            },
        })
    }
}

/// The folders overlap the files of the group after them.
fn groups(tree: &Tree) -> Vec<Group> {
    use KeepReason::{Oldest, OutsideTransient, ShortestPath};
    use Kind::{Files, Folders};
    let groups: [(Kind, KeepReason, &[u64]); 7] = [
        (Folders, Oldest, &[7, 10]),
        (Files, OutsideTransient, &[8, 13]),
        (Files, OutsideTransient, &[5, 6]),
        (Files, ShortestPath, &[16, 17, 18]),
        (Files, Oldest, &[1, 3, 4]),
        (Files, OutsideTransient, &[14, 15]),
        (Files, ShortestPath, &[19, 20]),
    ];
    let found = groups.into_iter().filter_map(|(kind, reason, offsets)| {
        let node = |offset: &u64| tree.nodes_of(FOLDER + offset).into_iter().next();
        let mut members: Vec<NodeId> = offsets.iter().map(node).collect::<Option<_>>()?;
        let keep = members[0];
        members.sort_unstable_by_key(|node| node.0);
        let others = members.iter().filter(|&&node| node != keep);
        Some(Group {
            tree: tree.number(),
            kind,
            reason,
            keep,
            seen: vec![0; members.len()],
            recoverable: others.map(|&node| tree.totals(node).allocated).sum(),
            digest: [0; 32],
            members,
        })
    });
    found.collect()
}

pub struct Pictures;

impl Previewer for Pictures {
    fn preview(&self, file: &CopyFile, width: u32, height: u32) -> Option<Picture> {
        let name = String::from_utf8_lossy(file.parts.last()?).into_owned();
        let sky: [u8; 3] = if name.starts_with("Harbour") {
            [150, 90, 60]
        } else if name.starts_with("Meadow") {
            [235, 190, 120]
        } else {
            return None;
        };
        // Three by two, as a photo.
        let width = width.min(height * 3 / 2);
        let height = width * 2 / 3;
        let (sun_x, sun_y) = (f64::from(width) * 0.68, f64::from(height) * 0.42);
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let down = f64::from(y) / f64::from(height);
                let hill = 0.68 + 0.07 * (f64::from(x) / f64::from(width) * 7.0).sin();
                let sun = (f64::from(x) - sun_x).hypot(f64::from(y) - sun_y);
                let color = if down > hill {
                    [60, 110, 50]
                } else if sun < f64::from(height) * 0.11 {
                    [150, 225, 255]
                } else {
                    sky.map(|part| (f64::from(part) * (1.0 - down * 0.35)) as u8)
                };
                pixels.extend(color);
                pixels.push(255);
            }
        }
        Some(Picture {
            width,
            height,
            pixels,
        })
    }
}
