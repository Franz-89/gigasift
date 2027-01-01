//! A folder with something of every kind, for the map.

use gigasift_core::{
    record::{Flags, Link, Record},
    tree::TreeBuilder,
};

const MIB: u64 = 1 << 20;
/// Above those of the other samples.
const FIRST: u64 = 900_000;

pub fn add_items(builder: &mut TreeBuilder) {
    let mut id = FIRST;
    let mut add = |parent, name: &str, mib| {
        id += 1;
        builder.add(&Record {
            file_id: id,
            flags: if mib == 0 {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
            logical: mib * MIB,
            allocated: mib * MIB,
            modified: 1_735_689_600,
            links: &[Link {
                parent_id: parent,
                name: name.as_bytes(),
            }],
        });
        id
    };
    let home = add(1, "Winter 2026", 0);
    let films = add(home, "Films of the workshop", 0);
    for (name, size) in [
        ("opening night.mkv", 5200),
        ("interviews.mp4", 3100),
        ("rehearsal.mov", 1900),
        ("teaser.webm", 420),
    ] {
        add(films, name, size);
    }
    let pictures = add(home, "Pictures", 0);
    for index in 0..40 {
        add(pictures, &format!("DSC_{index:04}.nef"), 36 + index * 3);
    }
    for index in 0..300 {
        add(pictures, &format!("thumbnail {index:03}.jpg"), 1);
    }
    let raw = add(pictures, "To be sorted", 0);
    add(raw, "panorama.tif", 1400);
    let music = add(home, "Music", 0);
    add(music, "recordings.flac", 1700);
    add(music, "theme.mp3", 240);
    add(home, "backup of the site.zip", 2600);
    add(home, "virtual machine.vhdx", 3900);
    add(home, "setup of the editor.exe", 1100);
    add(home, "catalogue.pdf", 760);
    add(home, "database", 1500);
    for index in 0..60 {
        add(home, &format!("note {index:02}.txt"), 1);
    }
}
