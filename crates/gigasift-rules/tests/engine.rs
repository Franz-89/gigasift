//! Places, protected zones, claims and what is never proposed.

mod common;

use common::{DAY, Fixture, NOW, Scene};
use gigasift_core::change::{Change, OwnedLink, OwnedRecord};
use gigasift_core::record::Flags;
use gigasift_core::tree::NodeId;
use gigasift_rules::{Answer, Level, Place, PlaceKind, Question, RuleId};

fn temp(fixture: &mut Fixture, elements: &[&str]) -> Scene {
    let mut scene = fixture.build();
    scene.place("Temp", PlaceKind::Temp);
    for element in elements {
        scene.unused(element);
    }
    scene
}

#[test]
fn a_cloud_drive_gets_nothing() {
    let mut scene = temp(Fixture::new().file("Temp/a", 10, 30), &["Temp/a"]);
    assert_eq!(scene.suggest().suggestions.len(), 1);
    scene.cloud_drive = true;
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn places_out_of_range_or_repeated_are_tolerated() {
    let mut scene = temp(Fixture::new().file("Temp/a", 10, 30), &["Temp/a"]);
    scene.place("Temp", PlaceKind::Temp);
    scene.places.push(Place {
        node: NodeId(u32::MAX),
        kind: PlaceKind::Temp,
    });
    scene.ignored.push(NodeId(1000));
    let outcome = scene.suggest();
    assert_eq!(outcome.suggestions.len(), 1);
    assert_eq!(outcome.suggestions[0].bytes, 10);
    assert_eq!(outcome.suggestions[0].nodes.len(), 1);
}

#[test]
fn a_place_that_is_a_link_is_ignored() {
    let mut fixture = Fixture::new();
    fixture.entry("Temp", Flags::DIRECTORY | Flags::LINK, 0, 0);
    let mut scene = fixture.build();
    scene.place("Temp", PlaceKind::Temp);
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn links_cloud_files_and_further_names_are_never_proposed() {
    let mut fixture = Fixture::new();
    fixture
        .entry("Temp/link", Flags::LINK, 10, NOW - 30 * DAY)
        .entry("Temp/cloud", Flags::CLOUD, 10, NOW - 30 * DAY)
        .file("Temp/holds/placeholder", 10, 30)
        .entry("Temp/holds/away", Flags::CLOUD, 10, NOW - 30 * DAY)
        .file("Temp/twice", 10, 30)
        .hard_link("Temp/twice", "Temp/again", 10);
    let scene = temp(&mut fixture, &[]);
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn a_folder_counts_neither_files_with_several_names_nor_stops_at_links() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/dir/own", 10, 30)
        .file("Temp/dir/shared", 100, 100)
        .hard_link("Temp/dir/shared", "other/shared", 100)
        .entry("Temp/dir/link", Flags::LINK, 0, NOW - 30 * DAY);
    let scene = temp(&mut fixture, &["Temp/dir"]);
    let outcome = scene.suggest();
    assert_eq!(outcome.suggestions[0].bytes, 10);
}

#[test]
fn unplaced_nodes_are_never_proposed() {
    let mut scene = temp(Fixture::new().file("Temp/a", 10, 30), &["Temp/a"]);
    let mut builder = gigasift_core::tree::TreeBuilder::new(1, b"C:");
    builder.add(&gigasift_core::record::Record {
        file_id: 3,
        links: &[gigasift_core::record::Link {
            parent_id: 99,
            name: b"a",
        }],
        logical: 10,
        allocated: 10,
        modified: NOW - 30 * DAY,
        flags: Flags::default(),
    });
    scene.tree = builder.finish();
    let orphans = scene.tree.orphans().unwrap();
    scene.places = vec![Place {
        node: orphans,
        kind: PlaceKind::Temp,
    }];
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn another_users_profile_gets_nothing() {
    let mut fixture = Fixture::new();
    fixture.file("other/Temp/a", 10, 30);
    let mut scene = fixture.build();
    scene
        .place("other", PlaceKind::OtherProfile)
        .place("other/Temp", PlaceKind::Temp);
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn a_rule_proposes_only_where_its_place_is_the_closest() {
    let mut fixture = Fixture::new();
    fixture
        .file("Windows/Temp/a", 10, 30)
        .file("Local/D3DSCache/f", 10, 30)
        .file("Local/CrashDumps/a.dmp", 10, 31);
    let mut scene = fixture.build();
    scene
        .place("Windows", PlaceKind::Windows)
        .place("Windows/Temp", PlaceKind::Temp)
        .place("Local", PlaceKind::LocalData)
        .unused("Windows/Temp/a");
    assert_eq!(scene.proposed(RuleId::TempFiles), ["Windows/Temp/a"]);
    assert_eq!(scene.suggest().suggestions.len(), 3);
    for kind in [
        PlaceKind::Personal,
        PlaceKind::Desktop,
        PlaceKind::Downloads,
    ] {
        scene.place("Local/CrashDumps", kind);
        assert_eq!(scene.proposed(RuleId::CrashReports), Vec::<String>::new());
        scene.places.pop();
    }
}

#[test]
fn a_node_that_is_a_place_is_never_proposed() {
    for kind in [PlaceKind::Temp, PlaceKind::Synced] {
        let mut fixture = Fixture::new();
        fixture
            .file("Temp/inner/a", 10, 30)
            .file("Local/D3DSCache/f", 10, 30);
        let mut scene = temp(&mut fixture, &["Temp/inner"]);
        scene
            .place("Local", PlaceKind::LocalData)
            .place("Temp/inner", kind)
            .place("Local/D3DSCache", kind);
        assert!(
            !scene
                .proposed(RuleId::TempFiles)
                .contains(&"Temp/inner".to_owned())
        );
        assert_eq!(scene.proposed(RuleId::GraphicsCache), Vec::<String>::new());
    }
}

#[test]
fn a_temp_folder_with_another_role_is_not_temporary() {
    use PlaceKind::*;
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/a", 10, 30)
        .file("Temp/deep/place/f", 10, 30);
    let mut scene = temp(&mut fixture, &["Temp/a", "Temp/deep"]);
    for kind in [
        Profile,
        Personal,
        Desktop,
        Downloads,
        Windows,
        Programs,
        LocalData,
        RoamingData,
        SharedData,
        OtherProfile,
        RecycleBin,
    ] {
        for path in ["Temp", "Temp/deep/place"] {
            scene.place(path, kind);
            let found = scene.proposed(RuleId::TempFiles);
            assert!(found.is_empty(), "{kind:?} at {path}");
            scene.places.pop();
        }
    }
    assert_eq!(scene.proposed(RuleId::TempFiles).len(), 2);
}

#[test]
fn use_anywhere_inside_vetoes_the_folder() {
    let mut scene = temp(Fixture::new().file("Temp/dir/sub/a", 10, 30), &["Temp/dir"]);
    let a = scene.node("Temp/dir/sub/a");
    scene.answers.push(Answer::InUse(a, true));
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn an_age_cannot_be_proven_for_what_was_not_read() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/dir/locked/a", 10, 30)
        .file("Temp/b", 10, 30)
        .file("Local/D3DSCache/locked/f", 10, 30)
        .file(
            "Local/Microsoft/Windows/WER/ReportQueue/AppCrash_x/sub/f",
            10,
            31,
        );
    let mut scene = temp(&mut fixture, &["Temp/dir", "Temp/b"]);
    scene.place("Local", PlaceKind::LocalData);
    scene.unreadable = vec![
        scene.node("Temp/dir/locked"),
        scene.node("Local/D3DSCache/locked"),
        scene.node("Local/Microsoft/Windows/WER/ReportQueue/AppCrash_x"),
        NodeId(u32::MAX),
    ];
    assert_eq!(scene.proposed(RuleId::TempFiles), ["Temp/b"]);
    assert_eq!(scene.proposed(RuleId::CrashReports), Vec::<String>::new());
    assert_eq!(scene.proposed(RuleId::GraphicsCache), Vec::<String>::new());
}

/// Files extracted today keep their old dates; the folder's own date protects them.
#[test]
fn a_folders_own_date_counts_in_its_age() {
    let mut fixture = Fixture::new();
    fixture
        .entry("Temp/extracted", Flags::DIRECTORY, 0, NOW)
        .file("Temp/extracted/old", 10, 300);
    let scene = temp(&mut fixture, &["Temp/extracted"]);
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn nothing_ignored_is_deleted_with_its_folder() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/dir/keep/a", 10, 30)
        .file("Temp/dir/b", 10, 30)
        .file("Temp/c", 10, 30);
    let mut scene = temp(&mut fixture, &["Temp/dir", "Temp/c"]);
    scene.ignored.push(scene.node("Temp/dir/keep"));
    assert_eq!(scene.proposed(RuleId::TempFiles), ["Temp/c"]);
    scene.ignored = vec![scene.node("Temp")];
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn synced_marks_what_is_or_holds_a_synced_folder() {
    let mut fixture = Fixture::new();
    fixture.file("Temp/dir/cloud/a", 10, 30);
    let mut scene = temp(&mut fixture, &["Temp/dir"]);
    assert!(!scene.suggest().suggestions[0].synced);
    scene.place("Temp/dir/cloud", PlaceKind::Synced);
    assert!(scene.suggest().suggestions[0].synced);
    scene.places.pop();
    scene.place("Temp", PlaceKind::Synced);
    assert!(scene.suggest().suggestions[0].synced);
}

#[test]
fn nested_temp_folders_never_overlap() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/x/inner/a", 10, 30)
        .file("Temp/x/inner/b", 5, 30);
    let mut scene = temp(
        &mut fixture,
        &["Temp/x", "Temp/x/inner/a", "Temp/x/inner/b"],
    );
    // The inner place is listed first: the outer one still goes first.
    scene.places.clear();
    scene
        .place("Temp/x/inner", PlaceKind::Temp)
        .place("Temp", PlaceKind::Temp);
    assert_eq!(scene.proposed(RuleId::TempFiles), ["Temp/x"]);
    assert_eq!(scene.suggest().suggestions[0].bytes, 15);
    scene.answers.remove(0);
    assert_eq!(
        scene.proposed(RuleId::TempFiles),
        ["Temp/x/inner/a", "Temp/x/inner/b"]
    );
}

#[test]
fn a_folder_holding_something_proposed_is_left_out() {
    let mut fixture = Fixture::new();
    fixture
        .file("Local/D3DSCache/t/a", 10, 30)
        .file("Local/D3DSCache/b", 10, 30);
    let mut scene = fixture.build();
    scene
        .place("Local", PlaceKind::LocalData)
        .place("Local/D3DSCache/t", PlaceKind::Temp)
        .unused("Local/D3DSCache/t/a");
    assert_eq!(scene.proposed(RuleId::TempFiles), ["Local/D3DSCache/t/a"]);
    assert_eq!(scene.proposed(RuleId::GraphicsCache), Vec::<String>::new());
}

#[test]
fn a_question_is_asked_once_and_answers_of_use_win() {
    let mut scene = temp(Fixture::new().file("Temp/a", 10, 30), &[]);
    scene.place("Temp", PlaceKind::Temp);
    let a = scene.node("Temp/a");
    assert_eq!(scene.suggest().questions, [Question::InUse(a)]);
    scene.answers = vec![Answer::InUse(a, false), Answer::InUse(a, true)];
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn a_very_deep_tree_is_walked_without_recursion() {
    let mut builder = gigasift_core::tree::TreeBuilder::new(1, b"C:");
    for id in 2..100_002 {
        builder.add(&gigasift_core::record::Record {
            file_id: id,
            links: &[gigasift_core::record::Link {
                parent_id: id - 1,
                name: b"d",
            }],
            logical: 1,
            allocated: 1,
            modified: NOW - 30 * DAY,
            flags: Flags::DIRECTORY,
        });
    }
    let mut scene = Fixture::new().build();
    scene.tree = builder.finish();
    // Places all the way down: each element lies inside the outermost one.
    scene.places = (1..100_001)
        .step_by(2)
        .map(|n| Place {
            node: NodeId(n),
            kind: PlaceKind::Temp,
        })
        .collect();
    scene.answers = (1..100_001)
        .map(|n| Answer::InUse(NodeId(n), false))
        .collect();
    let outcome = scene.suggest();
    assert_eq!(outcome.suggestions[0].nodes, [NodeId(2)]);
    assert_eq!(outcome.suggestions[0].bytes, 99_999);
}

#[test]
fn the_same_input_gives_the_same_order() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/z", 10, 3)
        .file("Temp/b", 10, 30)
        .file("Temp/a", 10, 30);
    let scene = temp(&mut fixture, &["Temp/z", "Temp/b", "Temp/a"]);
    let first = scene.suggest();
    assert_eq!(first, scene.suggest());
    let paths: Vec<_> = first.suggestions.iter().map(|s| scene.paths(s)).collect();
    assert_eq!(paths, [vec!["Temp/b", "Temp/a"], vec!["Temp/z"]]);
}

/// What a scene suggests, free of node ids and of their order.
fn described(scene: &Scene) -> Vec<String> {
    let mut found: Vec<String> = scene
        .suggest()
        .suggestions
        .iter()
        .map(|s| {
            let mut paths = scene.paths(s);
            paths.sort();
            format!(
                "{:?} {:?} {paths:?} {} {:?}",
                s.rule, s.level, s.bytes, s.evidence
            )
        })
        .collect();
    found.sort();
    found
}

#[test]
fn a_changed_tree_suggests_what_one_built_afresh_does() {
    let kept = [
        ("Temp/a", 10),
        ("proj/package.json", 10),
        ("proj/node_modules/f", 20),
        ("Downloads/old.zip", 100 << 20),
        ("free.mkv", 2 << 30),
        ("swapfile.sys", 10),
    ];
    let gone = ["Temp/gone/x", "Temp/gone/y", "Temp/gone", "big.mkv"];
    let build = |files: &[(&str, u64)]| {
        let mut fixture = Fixture::new();
        fixture.dir("Temp").dir("Downloads");
        for &(path, size) in files {
            fixture.file(path, size, 400);
        }
        fixture.build()
    };
    let places = |scene: &mut Scene| {
        scene
            .place("Temp", PlaceKind::Temp)
            .place("Downloads", PlaceKind::Downloads)
            .unused("Temp/a");
    };

    let mut before = kept.to_vec();
    before.extend([("Temp/gone/x", 1), ("Temp/gone/y", 1), ("big.mkv", 3 << 30)]);
    let mut changed = build(&before);
    let removed: Vec<NodeId> = gone.iter().map(|path| changed.node(path)).collect();
    let mut changes: Vec<Change> = gone
        .iter()
        .map(|path| Change::Remove {
            file_id: changed.file_id(path),
        })
        .collect();
    changes.push(Change::Set(OwnedRecord {
        file_id: 1000,
        links: vec![OwnedLink {
            parent_id: changed.file_id("Temp"),
            name: b"new".to_vec(),
        }],
        logical: 5,
        allocated: 5,
        modified: NOW - 400 * DAY,
        flags: Flags::default(),
    }));
    changed.apply(&changes);

    let mut after = kept.to_vec();
    after.push(("Temp/new", 5));
    let mut fresh = build(&after);
    for scene in [&mut changed, &mut fresh] {
        places(scene);
        scene.unused("Temp/new");
    }
    assert!(changed.tree.id_limit() > changed.tree.len());
    assert_eq!(described(&changed), described(&fresh));
    assert_eq!(described(&fresh).len(), 4);

    let dead: Vec<NodeId> = removed
        .into_iter()
        .filter(|&n| !changed.tree.contains(n))
        .collect();
    assert!(!dead.is_empty());
    for node in dead {
        for kind in [PlaceKind::Temp, PlaceKind::Windows] {
            changed.places.push(Place { node, kind });
        }
        changed.ignored.push(node);
        changed.unreadable.push(node);
        changed.answers.push(Answer::InUse(node, true));
        changed.answers.push(Answer::Versioned(node, true));
    }
    // A Windows place that is gone must not pass for Windows being installed.
    assert_eq!(described(&changed), described(&fresh));
    assert!(
        changed
            .suggest()
            .suggestions
            .iter()
            .all(|s| s.rule != RuleId::VirtualMemory)
    );
}

#[test]
fn nothing_synced_is_safe_or_shares_a_suggestion_with_what_is_not() {
    let mut fixture = Fixture::new();
    fixture.file("cloud/old", 10, 30).file("local/old", 10, 30);
    let mut scene = fixture.build();
    for folder in ["cloud", "local"] {
        scene.place(folder, PlaceKind::Temp);
    }
    scene.place("cloud", PlaceKind::Synced);
    for file in ["cloud/old", "local/old"] {
        scene.unused(file);
    }

    let mut told: Vec<_> = scene
        .suggest()
        .suggestions
        .iter()
        .map(|s| (scene.paths(s), s.level, s.synced))
        .collect();
    told.sort();

    assert_eq!(
        told,
        [
            (vec!["cloud/old".to_string()], Level::Review, true),
            (vec!["local/old".to_string()], Level::Safe, false),
        ]
    );
}

#[test]
fn what_is_to_be_kept_is_not_proposed_and_keeps_nothing_else() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/holder/inside", 10, 30)
        .file("Temp/free", 10, 30);
    let mut scene = temp(&mut fixture, &["Temp/holder", "Temp/free"]);
    assert_eq!(
        scene.proposed(RuleId::TempFiles),
        ["Temp/free", "Temp/holder"]
    );

    scene.kept = vec![scene.node("Temp/holder")];

    assert_eq!(scene.proposed(RuleId::TempFiles), ["Temp/free"]);
}
