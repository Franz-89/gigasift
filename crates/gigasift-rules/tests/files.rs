//! Downloads, phone backups, the recycle bin, system files, virtual disks and
//! large files.

mod common;

use common::{DAY, Fixture, NOW, Scene};
use gigasift_core::record::Flags;
use gigasift_rules::{Action, Answer, Level, PlaceKind, RuleId, Suggestion};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

fn of(scene: &Scene, rule: RuleId) -> Vec<Suggestion> {
    let mut suggestions = scene.suggest().suggestions;
    suggestions.retain(|s| s.rule == rule);
    suggestions
}

/// No node of any suggestion is another one or lies below it.
fn assert_disjoint(scene: &Scene) {
    let paths: Vec<String> = scene
        .suggest()
        .suggestions
        .iter()
        .flat_map(|s| scene.paths(s))
        .collect();
    for (i, a) in paths.iter().enumerate() {
        for (j, b) in paths.iter().enumerate() {
            assert!(
                i == j || (a != b && !b.starts_with(&format!("{a}/"))),
                "{a} {b}"
            );
        }
    }
}

#[test]
fn installers_are_first_level_files_older_than_thirty_days() {
    let mut fixture = Fixture::new();
    for name in [
        "a.exe",
        "b.MSI",
        "c.iso",
        "d.msix",
        "e.appx",
        "f.msixbundle",
    ] {
        fixture.file(&format!("Downloads/{name}"), 10, 31);
    }
    fixture
        .file("Downloads/recent.exe", 10, 30)
        .file("Downloads/noext", 10, 31)
        .file("Downloads/exe", 10, 31)
        .file("Downloads/folder.exe/f", 10, 31)
        .file("Downloads/sub/g.exe", 10, 31);
    let mut scene = fixture.build();
    scene.place("Downloads", PlaceKind::Downloads);
    let found = of(&scene, RuleId::Installers);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].level, Level::Review);
    assert_eq!(found[0].action, Action::Delete);
    assert_eq!(found[0].bytes, 60);
    assert_eq!(found[0].nodes.len(), 6);
    assert_eq!(scene.suggest().suggestions.len(), 1);
}

#[test]
fn old_downloads_need_180_days_and_50_mib_all_through() {
    let mut fixture = Fixture::new();
    fixture
        .file("Downloads/old.zip", 50 * MIB, 180)
        .file("Downloads/young.zip", 50 * MIB, 179)
        .file("Downloads/small.zip", 50 * MIB - 1, 400)
        .file("Downloads/old.exe", 60 * MIB, 400)
        .file("Downloads/folder/a", 30 * MIB, 400)
        .file("Downloads/folder/b", 30 * MIB, 180)
        .file("Downloads/mixed/a", 60 * MIB, 400)
        .file("Downloads/mixed/b", 1, 10)
        .entry("Downloads/fresh", Flags::DIRECTORY, 0, NOW - 10 * DAY)
        .file("Downloads/fresh/a", 60 * MIB, 400)
        .file("Downloads/partial/a", 60 * MIB, 400)
        .dir("Downloads/partial/locked");
    let mut scene = fixture.build();
    scene.place("Downloads", PlaceKind::Downloads);
    scene.unreadable = vec![scene.node("Downloads/partial/locked")];
    assert_eq!(
        scene.proposed(RuleId::OldDownloads),
        ["Downloads/folder", "Downloads/old.zip"]
    );
    assert_eq!(scene.proposed(RuleId::Installers), ["Downloads/old.exe"]);
    assert_eq!(of(&scene, RuleId::OldDownloads)[0].level, Level::Review);
    assert_disjoint(&scene);
}

#[test]
fn each_phone_backup_is_its_own_suggestion() {
    let hex40 = "0123456789abcdef0123456789ABCDEF01234567";
    let short = "00008030-001A2B3C4D5E6F70";
    let ids = [
        format!("Roaming/Apple Computer/MobileSync/Backup/{hex40}"),
        format!("Roaming/Apple Computer/MobileSync/Backup/{hex40}-20250101-123456"),
        format!("me/Apple/MobileSync/Backup/{short}"),
        format!("me/Apple/MobileSync/Backup/{short}-20250101-123456"),
    ];
    let others = [
        "Roaming/Apple Computer/MobileSync/Backup/notes".to_owned(),
        format!("Roaming/Apple Computer/MobileSync/Backup/{}", &hex40[1..]),
        format!("Roaming/Apple Computer/MobileSync/Backup/{hex40}-copy"),
        format!("me/Apple/MobileSync/Backup/{short}x"),
        format!("me/Apple Computer/MobileSync/Backup/{hex40}"),
    ];
    let mut fixture = Fixture::new();
    for folder in ids.iter().chain(&others) {
        fixture.file(&format!("{folder}/Info.plist"), 10, 3);
    }
    let file = format!("me/Apple/MobileSync/Backup/{}", "f".repeat(40));
    fixture.file(&file, 10, 3);
    let mut scene = fixture.build();
    scene
        .place("Roaming", PlaceKind::RoamingData)
        .place("me", PlaceKind::Profile);
    let found = of(&scene, RuleId::PhoneBackup);
    assert_eq!(found.len(), 4);
    for backup in &found {
        assert_eq!(backup.nodes.len(), 1);
        assert_eq!(backup.level, Level::Review);
        assert_eq!(backup.evidence.days_still, Some(3));
    }
    let mut expected = ids.to_vec();
    expected.sort();
    assert_eq!(scene.proposed(RuleId::PhoneBackup), expected);
}

#[test]
fn a_recycle_bin_with_content_can_be_emptied() {
    let mut fixture = Fixture::new();
    fixture
        .file("bin/S-1/desktop.ini", 4, 1)
        .file("bin/S-1/$R1", 100, 1)
        .file("bin/S-1/$R2.vhdx", 2 * GIB, 900)
        .file("empty/S-1/Desktop.INI", 4, 1)
        .dir("none");
    let mut scene = fixture.build();
    scene
        .place("bin/S-1", PlaceKind::RecycleBin)
        .place("empty/S-1", PlaceKind::RecycleBin)
        .place("none", PlaceKind::RecycleBin);
    let outcome = scene.suggest();
    assert_eq!(outcome.suggestions.len(), 1);
    let bin = &outcome.suggestions[0];
    assert_eq!(bin.rule, RuleId::RecycleBin);
    assert_eq!(bin.level, Level::Review);
    assert_eq!(bin.action, Action::EmptyRecycleBin);
    assert_eq!(scene.paths(bin), ["bin/S-1"]);
    assert_eq!(bin.bytes, 2 * GIB + 104);

    scene.ignored = vec![scene.node("bin/S-1/$R1")];
    assert!(of(&scene, RuleId::RecycleBin).is_empty());
}

#[test]
fn large_system_files_are_explained() {
    let mut fixture = Fixture::new();
    let system = Flags::SYSTEM | Flags::HIDDEN;
    fixture
        .entry("pagefile.sys", system, 10, NOW)
        .entry("SwapFile.sys", system, 11, NOW)
        .entry("hiberfil.sys", system, 12, NOW)
        .file("Windows.old/Windows/x.dll", 13, 400)
        .file("Windows/WinSxS/a/own.dll", 14, 400)
        .file("Windows/WinSxS/a/shared.dll", 100, 400)
        .hard_link(
            "Windows/WinSxS/a/shared.dll",
            "Windows/System32/shared.dll",
            100,
        )
        .file("Windows/SoftwareDistribution/Download/u.cab", 15, 1)
        .file("Windows/SoftwareDistribution/DataStore/db", 16, 1)
        .file("deeper/pagefile.sys", 17, 1);
    let mut scene = fixture.build();
    assert_eq!(
        scene.proposed(RuleId::VirtualMemory),
        ["pagefile.sys"],
        "without Windows only the page file is known"
    );
    assert_eq!(scene.suggest().suggestions.len(), 1);
    scene.place("Windows", PlaceKind::Windows);
    let found: Vec<_> = scene
        .suggest()
        .suggestions
        .iter()
        .map(|s| (s.rule, s.level, s.action, scene.paths(s), s.bytes))
        .collect();
    let info = |rule, paths: &[&str], bytes| {
        let paths = paths.iter().map(|&p| p.to_owned()).collect();
        (rule, Level::Info, Action::Explain, paths, bytes)
    };
    assert_eq!(
        found,
        [
            info(RuleId::VirtualMemory, &["pagefile.sys", "SwapFile.sys"], 21),
            info(RuleId::Hibernation, &["hiberfil.sys"], 12),
            info(RuleId::PreviousWindows, &["Windows.old"], 13),
            info(RuleId::WindowsComponents, &["Windows/WinSxS"], 14),
            info(
                RuleId::WindowsUpdates,
                &["Windows/SoftwareDistribution/Download"],
                15
            ),
        ]
    );
    scene.ignored = vec![scene.node("pagefile.sys"), scene.node("Windows/WinSxS/a")];
    assert_eq!(scene.proposed(RuleId::VirtualMemory), ["SwapFile.sys"]);
    assert!(of(&scene, RuleId::WindowsComponents).is_empty());
}

#[test]
fn virtual_disks_are_explained_and_never_proposed_for_deletion() {
    let mut fixture = Fixture::new();
    fixture
        .file("Local/Docker/wsl/data/ext4.vhdx", GIB, 900)
        .file("Local/Packages/Ubuntu/LocalState/ext4.vhdx", GIB, 900)
        .file("Local/wsl/x/ext4.vhdx", GIB, 900)
        .file("Local/Packages/Ubuntu/LocalState/other.vhd", GIB, 900)
        .file("Downloads/old/machine.VMDK", GIB, 900)
        .file("Downloads/disk.qcow2", GIB, 900)
        .file("vm/disk.vdi", GIB, 900)
        .file("vm/small.vdi", GIB - 1, 900)
        .file("other/disk.vhdx", GIB, 900)
        .file("Temp/fresh.vhdx", GIB, 0);
    let mut scene = fixture.build();
    scene
        .place("Local", PlaceKind::LocalData)
        .place("Downloads", PlaceKind::Downloads)
        .place("other", PlaceKind::OtherProfile)
        .place("Temp", PlaceKind::Temp);
    let found: Vec<_> = of(&scene, RuleId::VirtualDisk)
        .iter()
        .map(|s| (scene.paths(s).join(","), s.evidence.app))
        .collect();
    let disk = |path: &str, app| (path.to_owned(), app);
    assert_eq!(
        found,
        [
            disk("Local/Docker/wsl/data/ext4.vhdx", Some("Docker")),
            disk("Local/Packages/Ubuntu/LocalState/ext4.vhdx", Some("WSL")),
            disk("Local/wsl/x/ext4.vhdx", Some("WSL")),
            disk("Local/Packages/Ubuntu/LocalState/other.vhd", None),
            disk("Downloads/old/machine.VMDK", None),
            disk("Downloads/disk.qcow2", None),
            disk("vm/disk.vdi", None),
            disk("Temp/fresh.vhdx", None),
        ]
    );
    for suggestion in of(&scene, RuleId::VirtualDisk) {
        assert_eq!(suggestion.level, Level::Info);
        assert_eq!(suggestion.action, Action::Explain);
    }
    // Neither the old folder holding a disk nor the disks as large files.
    assert_eq!(scene.suggest().suggestions.len(), 8);
    assert_disjoint(&scene);
}

#[test]
fn large_still_files_are_the_users_choice() {
    let mut fixture = Fixture::new();
    fixture
        .hidden_root()
        .file("videos/a.mp4", GIB, 366)
        .file("videos/b.mp4", 3 * GIB, 366)
        .file("videos/year.mp4", GIB, 365)
        .file("videos/small.mp4", GIB - 1, 900)
        .file("Desktop/c.bin", 2 * GIB, 900)
        .file("Personal/d.bin", GIB, 900)
        .file("me/e.bin", GIB, 900)
        .file("me/.cache/f.bin", GIB, 900)
        .file("me/AppData/LocalLow/g.bin", GIB, 900)
        .file("me/.big", GIB, 900)
        .file("Programs/h.bin", GIB, 900)
        .file("Shared/i.bin", GIB, 900)
        .file("Windows/j.bin", GIB, 900)
        .file("Local/k.bin", GIB, 900)
        .file("other/l.bin", GIB, 900);
    let mut scene = fixture.build();
    scene
        .place("Desktop", PlaceKind::Desktop)
        .place("Personal", PlaceKind::Personal)
        .place("me", PlaceKind::Profile)
        .place("Programs", PlaceKind::Programs)
        .place("Shared", PlaceKind::SharedData)
        .place("Windows", PlaceKind::Windows)
        .place("Local", PlaceKind::LocalData)
        .place("other", PlaceKind::OtherProfile);
    let found = of(&scene, RuleId::LargeFiles);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].level, Level::Review);
    assert_eq!(found[0].action, Action::Choose);
    // Largest first, then in the order of the tree.
    assert_eq!(
        scene.paths(&found[0]),
        [
            "videos/b.mp4",
            "Desktop/c.bin",
            "videos/a.mp4",
            "Personal/d.bin",
            "me/e.bin",
            "me/.big",
        ]
    );
    assert_eq!(found[0].bytes, 9 * GIB);
}

#[test]
fn large_files_of_programs_and_hidden_things_are_left_alone() {
    let mut fixture = Fixture::new();
    fixture
        .file("Games/g/game.exe", 1, 900)
        .file("Games/g/data/world.pak", GIB, 900)
        .file("Games/h/core.DLL", 1, 900)
        .file("Games/h/h.pak", GIB, 900)
        .file("Downloads/setup.exe", 1, 1)
        .file("Downloads/movie.mkv", GIB, 900)
        .file("Synced/tool.exe", 1, 900)
        .file("Synced/s.mkv", GIB, 900)
        .file("root.exe", 1, 900)
        .file("free.mkv", GIB, 900)
        .entry(
            "hidden",
            Flags::DIRECTORY | Flags::HIDDEN,
            0,
            NOW - 900 * DAY,
        )
        .file("hidden/deep/a.mkv", GIB, 900)
        .entry(
            "system",
            Flags::DIRECTORY | Flags::SYSTEM,
            0,
            NOW - 900 * DAY,
        )
        .file("system/b.mkv", GIB, 900)
        .entry("h.mkv", Flags::HIDDEN, GIB, NOW - 900 * DAY)
        .entry("s.mkv", Flags::SYSTEM, GIB, NOW - 900 * DAY);
    let mut scene = fixture.build();
    scene
        .place("Downloads", PlaceKind::Downloads)
        .place("Synced", PlaceKind::Synced);
    // The download is taken by the earlier rule.
    assert_eq!(
        scene.proposed(RuleId::OldDownloads),
        ["Downloads/movie.mkv"]
    );
    assert_eq!(
        scene.proposed(RuleId::LargeFiles),
        ["Synced/s.mkv", "free.mkv"]
    );
    assert_disjoint(&scene);
}

#[test]
fn a_virtual_disk_is_never_deleted_with_temporary_files() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/dev.vhdx", GIB, 900)
        .file("Temp/dir/dev.vhdx", GIB, 900)
        .file("Temp/dir/other", 10, 900);
    let mut scene = fixture.build();
    scene
        .place("Temp", PlaceKind::Temp)
        .unused("Temp/dev.vhdx")
        .unused("Temp/dir");
    assert!(of(&scene, RuleId::TempFiles).is_empty());
    assert_eq!(of(&scene, RuleId::VirtualDisk).len(), 2);
}

#[test]
fn a_recycle_bin_not_read_completely_is_not_emptied() {
    let mut fixture = Fixture::new();
    fixture.file("bin/locked/f", 10, 1);
    let mut scene = fixture.build();
    scene.place("bin", PlaceKind::RecycleBin);
    for unreadable in ["bin", "bin/locked"] {
        scene.unreadable = vec![scene.node(unreadable)];
        assert_eq!(scene.suggest(), Default::default(), "{unreadable}");
    }
}

#[test]
fn what_is_only_explained_may_be_open() {
    let mut fixture = Fixture::new();
    fixture
        .file("pagefile.sys", 10, 1)
        .file("vm/disk.vhdx", GIB, 1);
    let mut scene = fixture.build();
    for path in ["pagefile.sys", "vm/disk.vhdx"] {
        let node = scene.node(path);
        scene.answers.push(Answer::InUse(node, true));
    }
    assert_eq!(scene.proposed(RuleId::VirtualMemory), ["pagefile.sys"]);
    assert_eq!(scene.proposed(RuleId::VirtualDisk), ["vm/disk.vhdx"]);
}

#[test]
fn a_binaries_folder_makes_the_folders_above_it_a_program() {
    let mut fixture = Fixture::new();
    fixture
        .file("a/Game/bin/game.exe", 1, 900)
        .file("a/Game/content/world.pak", GIB, 900)
        .file("b/Game/Binaries/Win64/g.exe", 1, 900)
        .file("b/Game/Content/world.pak", GIB, 900)
        .file("c/Game/X86/g.dll", 1, 900)
        .file("c/Game/content/world.pak", GIB, 900)
        // Another name, or too deep, says nothing.
        .file("d/Game/tools/g.exe", 1, 900)
        .file("d/Game/world.pak", GIB, 900)
        .file("e/Game/one/two/bin/g.exe", 1, 900)
        .file("e/Game/world.pak", GIB, 900)
        // Neither the root nor a place, nor anything above one.
        .file("bin/root.exe", 1, 900)
        .file("root.pak", GIB, 900)
        .file("Downloads/bin/g.exe", 1, 900)
        .file("Downloads/movie.pak", GIB, 400)
        .file("Users/me/bin/g.exe", 1, 900)
        .file("Users/shared.pak", GIB, 900);
    let mut scene = fixture.build();
    scene
        .place("Downloads", PlaceKind::Downloads)
        .place("Users/me", PlaceKind::Profile);
    let mut found = scene.proposed(RuleId::LargeFiles);
    found.extend(scene.proposed(RuleId::OldDownloads));
    assert_eq!(
        found,
        [
            "Users/shared.pak",
            "d/Game/world.pak",
            "e/Game/world.pak",
            "root.pak",
            "Downloads/movie.pak",
        ]
    );
}

#[test]
fn an_old_windows_that_cannot_be_explained_is_left_whole() {
    let mut fixture = Fixture::new();
    fixture
        .file("Windows.old/Users/a/movie.mkv", GIB, 900)
        .file("Windows.old/disk.vhdx", GIB, 900)
        .file("Windows.old/Temp/t", 10, 900)
        .file("Windows.old/keep", 10, 900)
        .dir("Windows");
    let mut scene = fixture.build();
    scene
        .place("Windows", PlaceKind::Windows)
        .place("Windows.old/Temp", PlaceKind::Temp)
        .unused("Windows.old/Temp/t");
    scene.ignored = vec![scene.node("Windows.old/keep")];
    assert_eq!(scene.suggest(), Default::default());
}
