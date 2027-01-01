//! Folders nothing has changed in for a year, worth zipping.

mod common;

use common::{DAY, Fixture, NOW, Scene};
use gigasift_core::record::Flags;
use gigasift_rules::{Action, Answer, Level, PlaceKind, Question, RuleId, Suggestion};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The folders asked about, with what must be left out of each.
fn asked(scene: &Scene) -> Vec<(String, Vec<String>)> {
    let name = |n| {
        let parts = scene.tree.path(n);
        String::from_utf8_lossy(&parts[1..].join(&b'/')).into_owned()
    };
    scene
        .suggest()
        .questions
        .into_iter()
        .filter_map(|q| match q {
            Question::ZipSaving { folder, without } => {
                Some((name(folder), without.into_iter().map(name).collect()))
            }
            _ => None,
        })
        .collect()
}

fn folders(scene: &Scene) -> Vec<String> {
    let mut found: Vec<String> = asked(scene).into_iter().map(|(f, _)| f).collect();
    found.sort();
    found
}

fn zips(scene: &Scene) -> Vec<Suggestion> {
    let mut suggestions = scene.suggest().suggestions;
    suggestions.retain(|s| s.rule == RuleId::StillFolders);
    suggestions
}

fn answer(scene: &mut Scene, folder: &str, archive_bytes: u64) {
    let folder = scene.node(folder);
    scene.answers.push(Answer::ZipSaving {
        folder,
        archive_bytes,
    });
}

#[test]
fn the_highest_still_folder_is_asked_and_zipped() {
    let mut fixture = Fixture::new();
    fixture
        .file("work/old/a", 60 * MIB, 366)
        .file("work/old/deep/b", 40 * MIB, 500)
        .file("work/active/c", 200 * MIB, 365)
        .file("work/small/d", 100 * MIB - 1, 500);
    let mut scene = fixture.build();
    assert_eq!(folders(&scene), ["work/old"]);
    assert!(zips(&scene).is_empty());

    answer(&mut scene, "work/old", 70 * MIB);
    let found = zips(&scene);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].level, Level::Review);
    assert_eq!(found[0].action, Action::Zip);
    assert_eq!(scene.paths(&found[0]), ["work/old"]);
    assert_eq!(found[0].bytes, 30 * MIB);
    assert_eq!(found[0].evidence.days_still, Some(366));
    assert!(found[0].after.is_empty());
    assert!(asked(&scene).is_empty());
}

#[test]
fn a_saving_below_thirty_percent_is_not_worth_it() {
    let mut fixture = Fixture::new();
    fixture.file("old/big.bin", GIB, 500);
    let mut scene = fixture.build();
    // Asked: the large file waits, so that the list does not jump.
    assert_eq!(folders(&scene), ["old"]);
    assert!(scene.proposed(RuleId::LargeFiles).is_empty());

    answer(&mut scene, "old", GIB * 7 / 10 + 1);
    assert!(zips(&scene).is_empty());
    assert_eq!(scene.proposed(RuleId::LargeFiles), ["old/big.bin"]);

    scene.answers.clear();
    answer(&mut scene, "old", GIB * 7 / 10);
    assert_eq!(zips(&scene).len(), 1);
    assert!(scene.proposed(RuleId::LargeFiles).is_empty());
    // Of two answers the one saving less holds.
    answer(&mut scene, "old", 2 * GIB);
    assert!(zips(&scene).is_empty());
}

#[test]
fn what_an_archive_would_refuse_or_break_keeps_a_folder_out() {
    let mut fixture = Fixture::new();
    for name in [
        "link", "cloud", "twice", "system", "undated", "future", "program", "library", "unread",
        "ignored", "used", "fresh", "disk", "git", "hidden",
    ] {
        fixture.file(&format!("{name}/sub/data"), 200 * MIB, 500);
    }
    fixture
        .entry("link/sub/l", Flags::LINK, 0, NOW - 500 * DAY)
        .entry("cloud/sub/c", Flags::CLOUD, 1, NOW - 500 * DAY)
        .file("elsewhere", 1, 500)
        .hard_link("elsewhere", "twice/sub/again", 1)
        .entry("system/sub/s", Flags::SYSTEM, 1, NOW - 500 * DAY)
        .entry("undated/sub/u", Flags::default(), 1, i64::MIN)
        .entry("future/sub/f", Flags::default(), 1, NOW + DAY)
        .file("program/sub/a.exe", 1, 500)
        .file("library/sub/deeper/a.DLL", 1, 500)
        .dir("unread/sub/locked")
        .entry("fresh/sub/new", Flags::DIRECTORY, 0, NOW - 10 * DAY)
        .file("disk/sub/d.vhdx", GIB, 500)
        .file("git/.git/pack", 1, 500)
        .entry("hidden/sub/h", Flags::HIDDEN, 1, NOW - 500 * DAY);
    let mut scene = fixture.build();
    scene.unreadable = vec![scene.node("unread/sub/locked")];
    scene.ignored = vec![scene.node("ignored/sub/data")];
    let used = scene.node("used/sub/data");
    scene.answers.push(Answer::InUse(used, true));
    // Folders below a refused one may still qualify on their own.
    let found = folders(&scene);
    assert!(found.contains(&"git".to_owned()));
    assert!(found.contains(&"hidden".to_owned()));
    for name in [
        "link", "cloud", "twice", "system", "undated", "future", "program", "library", "unread",
        "ignored", "used", "fresh", "disk",
    ] {
        assert!(!found.contains(&name.to_owned()), "{name}");
    }
}

#[test]
fn places_protected_areas_and_private_folders_are_never_zipped() {
    let kinds = [
        ("Programs", PlaceKind::Programs),
        ("Windows", PlaceKind::Windows),
        ("Local", PlaceKind::LocalData),
        ("Roaming", PlaceKind::RoamingData),
        ("Shared", PlaceKind::SharedData),
        ("other", PlaceKind::OtherProfile),
        ("Temp", PlaceKind::Temp),
        ("Bin", PlaceKind::RecycleBin),
        ("Docs", PlaceKind::Personal),
        ("Users/me", PlaceKind::Profile),
        ("cloud/Synced", PlaceKind::Synced),
    ];
    let mut fixture = Fixture::new();
    for (path, _) in kinds {
        fixture.file(&format!("{path}/x/data"), 200 * MIB, 500);
    }
    fixture
        .file("Users/me/.config/x/data", 200 * MIB, 500)
        .file("Users/me/AppData/LocalLow/data", 200 * MIB, 500);
    let mut scene = fixture.build();
    for (path, kind) in kinds {
        scene.place(path, kind);
    }
    assert_eq!(folders(&scene), ["Docs/x", "Users/me/x", "cloud/Synced/x"]);
}

#[test]
fn a_still_project_loses_its_rebuildable_folders_first() {
    let mut fixture = Fixture::new();
    fixture
        .file("p/package.json", MIB, 500)
        .file("p/assets", 200 * MIB, 500)
        // Neither the age nor the size of these counts.
        .file("p/node_modules/x", GIB, 1)
        .entry("p/node_modules/l", Flags::LINK, 0, NOW);
    let mut scene = fixture.build();
    assert_eq!(
        asked(&scene),
        [("p".to_owned(), vec!["p/node_modules".to_owned()])]
    );
    answer(&mut scene, "p", 100 * MIB);
    let found = zips(&scene);
    assert_eq!(found[0].bytes, 101 * MIB);
    assert_eq!(found[0].after, [scene.node("p/node_modules")]);
    let total: u64 = scene.suggest().suggestions.iter().map(|s| s.bytes).sum();
    assert_eq!(total, GIB + 101 * MIB);
}

#[test]
fn a_rebuildable_folder_that_stays_keeps_the_project_out() {
    let mut fixture = Fixture::new();
    fixture
        .file("p/package.json", MIB, 500)
        .file("p/assets", 200 * MIB, 500)
        .file("p/node_modules/x", MIB, 500);
    let mut scene = fixture.build();
    scene.whole_volume = false;
    assert!(folders(&scene).is_empty());
    let modules = scene.node("p/node_modules");
    scene.answers.push(Answer::Versioned(modules, true));
    assert!(folders(&scene).is_empty());
}

#[test]
fn only_the_two_hundred_largest_are_asked() {
    let mut fixture = Fixture::new();
    for n in 0..201 {
        fixture.file(&format!("f{n}/data"), GIB + n * MIB, 500);
    }
    let mut scene = fixture.build();
    let found = folders(&scene);
    assert_eq!(found.len(), 200);
    assert!(!found.contains(&"f0".to_owned()));
    // What is not asked about is free for the next rule.
    assert_eq!(scene.proposed(RuleId::LargeFiles), ["f0/data"]);
    // The limit is on open questions: an answer makes room for one more.
    answer(&mut scene, "f200", 0);
    assert!(folders(&scene).contains(&"f0".to_owned()));
    assert_eq!(zips(&scene).len(), 1);
}

#[test]
fn files_explorer_makes_do_not_keep_a_folder_out() {
    let system = Flags::SYSTEM | Flags::HIDDEN;
    let mut fixture = Fixture::new();
    fixture
        .file("photos/a.jpg", 200 * MIB, 500)
        // Windows rewrites these two on its own.
        .entry("photos/DESKTOP.ini", system, 1, NOW)
        .entry("photos/sub/thumbs.DB", system, 1, i64::MIN)
        .entry("photos/Folder.jpg", system, 1, NOW - 500 * DAY)
        .file("covers/a", 200 * MIB, 500)
        .entry("covers/folder.jpg", system, 1, NOW - 10 * DAY)
        .file("other/a", 200 * MIB, 500)
        .entry("other/desktop.ini/x", system, 1, NOW - 500 * DAY);
    assert_eq!(folders(&fixture.build()), ["photos"]);
}

#[test]
fn folders_that_may_hold_data_are_never_removed_for_a_zip() {
    let mut fixture = Fixture::new();
    fixture
        .file("cs/app.csproj", 1, 500)
        .file("cs/obj/project.assets.json", 1, 500)
        .file("cs/bin/Debug/dev.db", MIB, 500)
        .file("cs/assets/a", 200 * MIB, 500)
        .file("mvn/pom.xml", 1, 500)
        .file("mvn/target/classes/A.class", MIB, 500)
        .file("mvn/docs/a", 200 * MIB, 500)
        // A folder that stays is not to be zipped from the inside either.
        .file("js/package.json", 1, 500)
        .file("js/node_modules/dep/a", 200 * MIB, 500);
    let mut scene = fixture.build();
    let modules = scene.node("js/node_modules");
    scene.answers.push(Answer::Versioned(modules, true));
    assert_eq!(folders(&scene), ["cs/assets", "mvn/docs"]);
}

#[test]
fn a_refused_folder_is_looked_into_and_left_to_other_rules() {
    let mut fixture = Fixture::new();
    fixture
        .file("old/loose.bin", 2 * GIB, 500)
        .file("old/a/data", 200 * MIB, 500)
        .file("old/b/data", 300 * MIB, 500);
    let mut scene = fixture.build();
    assert_eq!(folders(&scene), ["old"]);
    let old = scene.node("old");
    scene.answers.push(Answer::ZipRefused(old));
    // Refusing holds over any size.
    answer(&mut scene, "old", 0);
    assert_eq!(folders(&scene), ["old/a", "old/b"]);
    assert!(zips(&scene).is_empty());
    assert_eq!(scene.proposed(RuleId::LargeFiles), ["old/loose.bin"]);
}

#[test]
fn a_folder_saving_too_little_is_looked_into() {
    let mut fixture = Fixture::new();
    fixture
        .file("old/videos/v", GIB, 500)
        .file("old/text/t", 200 * MIB, 500);
    let mut scene = fixture.build();
    answer(&mut scene, "old", GIB);
    assert_eq!(folders(&scene), ["old/text", "old/videos"]);
    answer(&mut scene, "old/text", 10 * MIB);
    assert_eq!(scene.proposed(RuleId::StillFolders), ["old/text"]);
    assert_eq!(folders(&scene), ["old/videos"]);
}

#[test]
fn programs_a_tool_built_do_not_make_a_project_a_program() {
    let mut fixture = Fixture::new();
    fixture
        .file("rs/Cargo.toml", 1, 500)
        .file("rs/target/CACHEDIR.TAG", 1, 500)
        .file("rs/target/bin/tool.exe", 1, 500)
        .file("rs/assets", 200 * MIB, 500)
        .file("rs/notes/movie", 2 * GIB, 500);
    let mut scene = fixture.build();
    assert_eq!(folders(&scene), ["rs"]);
    let rs = scene.node("rs");
    scene.answers.push(Answer::ZipRefused(rs));
    assert_eq!(folders(&scene), ["rs/notes"]);
    let notes = scene.node("rs/notes");
    scene.answers.push(Answer::ZipRefused(notes));
    assert_eq!(scene.proposed(RuleId::LargeFiles), ["rs/notes/movie"]);
}

#[test]
fn a_place_nested_in_a_closed_area_opens_nothing() {
    use PlaceKind::*;
    let closed = [
        Windows,
        Programs,
        SharedData,
        LocalData,
        RoamingData,
        Temp,
        RecycleBin,
        OtherProfile,
    ];
    for outer in closed {
        for inner in [Personal, Desktop, Downloads] {
            let mut fixture = Fixture::new();
            fixture
                .file("outer/inner/x/data", 2 * GIB, 500)
                .file("outer/inner/big", 2 * GIB, 500);
            let mut scene = fixture.build();
            scene.place("outer", outer).place("outer/inner", inner);
            assert!(folders(&scene).is_empty(), "{outer:?} {inner:?}");
            assert!(
                scene.proposed(RuleId::LargeFiles).is_empty(),
                "{outer:?} {inner:?}"
            );
        }
    }
}

#[test]
fn a_folder_whose_zip_is_there_or_that_is_to_be_kept_is_not_asked_about() {
    let mut fixture = Fixture::new();
    fixture
        .file("work/zipped/deep/a", 200 * MIB, 500)
        .file("work/Zipped.ZIP", 1, 500)
        .file("work/kept/deep/b", 200 * MIB, 500)
        // Keeps the folder around them from being the highest one.
        .file("work/active", 1, 1);
    let mut scene = fixture.build();
    scene.kept = vec![scene.node("work/kept")];

    // What is inside them is still looked at.
    assert_eq!(folders(&scene), ["work/kept/deep", "work/zipped/deep"]);
}
