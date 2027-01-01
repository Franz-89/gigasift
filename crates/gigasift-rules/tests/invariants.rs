//! What must hold for any tree, checked on many made at random.

mod common;

use std::collections::HashSet;

use common::{DAY, Fixture, NOW, Scene};
use gigasift_core::record::Flags;
use gigasift_core::tree::NodeId;
use gigasift_rules::{Answer, Level, Outcome, Place, PlaceKind, Question, RuleId};

/// Xorshift: the same trees on every run.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn one<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len())]
    }
}

const FOLDERS: &[&str] = &[
    "Temp",
    "Downloads",
    "me",
    "AppData",
    ".cache",
    "work",
    "old",
    "p",
    "node_modules",
    "target",
    "bin",
    "obj",
    ".git",
    "Windows.old",
    "Windows",
    "WinSxS",
    "D3DSCache",
    "Explorer",
    "locked",
];
const FILES: &[&str] = &[
    "package.json",
    "yarn.lock",
    "Cargo.toml",
    "Cargo.lock",
    "CACHEDIR.TAG",
    "app.csproj",
    "project.assets.json",
    "data",
    "movie.mkv",
    "setup.exe",
    "disk.vhdx",
    "pagefile.sys",
    "thumbcache_1.db",
    "a.dmp",
    "desktop.ini",
];
const KINDS: &[PlaceKind] = &[
    PlaceKind::Temp,
    PlaceKind::Downloads,
    PlaceKind::Desktop,
    PlaceKind::Personal,
    PlaceKind::Profile,
    PlaceKind::LocalData,
    PlaceKind::RoamingData,
    PlaceKind::SharedData,
    PlaceKind::Windows,
    PlaceKind::Programs,
    PlaceKind::OtherProfile,
    PlaceKind::Synced,
    PlaceKind::RecycleBin,
];

struct Case {
    scene: Scene,
    paths: Vec<String>,
}

fn case(seed: u64) -> Case {
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut fixture = Fixture::new();
    let mut folders = vec![String::new()];
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..20 + random.below(60) {
        let parent = random.one(&[0, 1]) * random.below(folders.len());
        let is_folder = random.below(3) == 0;
        let name = if is_folder {
            random.one(FOLDERS)
        } else {
            random.one(FILES)
        };
        let path = match folders[parent].as_str() {
            "" => name.to_owned(),
            above => format!("{above}/{name}"),
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let rare = match random.below(40) {
            0 => Flags::LINK,
            1 => Flags::CLOUD,
            2 => Flags::SYSTEM,
            3 => Flags::HIDDEN,
            _ => Flags::default(),
        };
        let age = random.one(&[0, 3, 40, 200, 400, 400, 900, 900]);
        let modified = match random.below(40) {
            0 => i64::MIN,
            1 => NOW + DAY,
            _ => NOW - age * DAY,
        };
        if is_folder {
            fixture.entry(&path, Flags::DIRECTORY | rare, 0, modified);
            folders.push(path.clone());
        } else {
            let size = random.one(&[0, 10, 60 << 20, 200 << 20, 2 << 30]);
            fixture.entry(&path, rare, size, modified);
        }
        paths.push(path);
    }
    // Chance alone seldom builds a still project, and rules meet there.
    if random.below(2) == 0 {
        let above = &folders[random.below(folders.len())];
        for name in ["kept/package.json", "kept/data", "kept/node_modules/data"] {
            let path = match above.as_str() {
                "" => name.to_owned(),
                above => format!("{above}/{name}"),
            };
            fixture.file(&path, 200 << 20, 900);
            paths.push(path);
        }
    }
    let mut scene = fixture.build();
    for _ in 0..random.below(5) {
        let path = &folders[random.below(folders.len())];
        if !path.is_empty() {
            let kind = random.one(KINDS);
            scene.place(&path.clone(), kind);
        }
    }
    for path in &paths {
        let node = scene.node(path);
        match random.below(40) {
            0 => scene.ignored.push(node),
            1 => scene.unreadable.push(node),
            2 => scene.answers.push(Answer::InUse(node, true)),
            _ => {}
        }
    }
    scene.whole_volume = random.below(4) != 0;
    answer(&mut scene, &mut random);
    Case { scene, paths }
}

/// Answers most of what is asked, a few rounds long.
fn answer(scene: &mut Scene, random: &mut Random) {
    for _ in 0..3 {
        for question in scene.suggest().questions {
            if random.below(5) == 0 {
                continue;
            }
            let yes = random.below(5) == 0;
            if let Question::ZipSaving { folder, .. } = question
                && random.below(5) == 0
            {
                scene.answers.push(Answer::ZipRefused(folder));
                continue;
            }
            scene.answers.push(match question {
                Question::InUse(node) => Answer::InUse(node, yes),
                Question::Versioned(node) => Answer::Versioned(node, yes),
                Question::ZipSaving { folder, .. } => Answer::ZipSaving {
                    folder,
                    archive_bytes: random.one(&[0, 1 << 20, 1 << 40]),
                },
            });
        }
    }
}

/// The node and every folder above it.
fn up(scene: &Scene, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(Some(node), |&n| scene.tree.parent(n))
}

fn check(seed: u64, scene: &Scene, outcome: &Outcome) {
    let places = |kind| {
        scene
            .places
            .iter()
            .filter(move |p: &&Place| p.kind == kind)
            .filter(|p| !scene.tree.flags(p.node).contains(Flags::LINK))
            .map(|p| p.node)
    };
    let all_places: HashSet<NodeId> = KINDS.iter().flat_map(|&k| places(k)).collect();
    let others: HashSet<NodeId> = places(PlaceKind::OtherProfile).collect();
    let chosen: Vec<(usize, NodeId)> = outcome
        .suggestions
        .iter()
        .enumerate()
        .flat_map(|(at, s)| s.nodes.iter().map(move |&n| (at, n)))
        .collect();

    for (i, &(at, node)) in chosen.iter().enumerate() {
        let suggestion = &outcome.suggestions[at];
        let rule = suggestion.rule;
        if rule == RuleId::StillFolders {
            let allocated = |n| scene.tree.totals(n).allocated;
            let archive = scene.answers.iter().filter_map(|a| match *a {
                Answer::ZipSaving {
                    folder,
                    archive_bytes,
                } if folder == node => Some(archive_bytes),
                _ => None,
            });
            let removed: u64 = suggestion.after.iter().map(|&n| allocated(n)).sum();
            assert_eq!(
                suggestion.bytes,
                allocated(node) - removed - archive.max().unwrap(),
                "{seed}: zip bytes"
            );
            assert!(!scene.answers.contains(&Answer::ZipRefused(node)), "{seed}");
        }
        assert!(
            up(scene, node).all(|n| !others.contains(&n) && !scene.ignored.contains(&n)),
            "{seed}: {rule:?} in another profile or ignored"
        );
        assert!(
            scene
                .ignored
                .iter()
                .all(|&n| up(scene, n).all(|a| a != node)),
            "{seed}: {rule:?} holds something ignored"
        );
        assert_eq!(
            all_places.contains(&node),
            rule == RuleId::RecycleBin,
            "{seed}: {rule:?} and a place"
        );
        for (j, &(other, below)) in chosen.iter().enumerate() {
            if i == j || up(scene, below).all(|n| n != node) {
                continue;
            }
            let inner = &outcome.suggestions[other];
            assert!(
                rule == RuleId::StillFolders
                    && inner.rule == RuleId::Regenerable
                    && suggestion.after.contains(&below),
                "{seed}: {:?} below {rule:?}",
                inner.rule
            );
        }
        let unproven = |n: NodeId| {
            up(scene, n).any(|a| a == node)
                && (scene.unreadable.contains(&n) || scene.tree.own(n).modified == i64::MIN)
        };
        let by_age = matches!(rule, RuleId::TempFiles | RuleId::CrashReports);
        if suggestion.level == Level::Safe && by_age {
            let mut ids = (0..scene.tree.id_limit() as u32).map(NodeId);
            assert!(!ids.any(unproven), "{seed}: {rule:?} unproven");
        }
        if suggestion.level == Level::Safe {
            assert!(
                scene
                    .unreadable
                    .iter()
                    .all(|&n| up(scene, n).all(|a| a != node)),
                "{seed}: {rule:?} unread"
            );
        }
    }
    let freed = outcome
        .suggestions
        .iter()
        .filter(|s| s.level != Level::Info)
        .fold(0u64, |sum, s| sum.saturating_add(s.bytes));
    let total = scene.tree.totals(scene.tree.root()).allocated;
    assert!(freed <= total, "{seed}: {freed} of {total}");
}

#[test]
fn random_trees_keep_the_promises() {
    let mut seen = HashSet::new();
    for seed in 0..600 {
        let Case { scene, paths } = case(seed);
        let outcome = scene.suggest();
        assert_eq!(outcome, scene.suggest(), "{seed}: {paths:?}");
        check(seed, &scene, &outcome);
        seen.extend(outcome.suggestions.iter().map(|s| format!("{:?}", s.rule)));
        if outcome.suggestions.iter().any(|s| !s.after.is_empty()) {
            seen.insert("zip after a removal".to_owned());
        }
    }
    // The trees are varied enough to reach the rules that interact.
    for rule in [
        RuleId::TempFiles,
        RuleId::Regenerable,
        RuleId::StillFolders,
        RuleId::LargeFiles,
        RuleId::OldDownloads,
        RuleId::VirtualDisk,
        RuleId::RecycleBin,
    ] {
        assert!(seen.contains(&format!("{rule:?}")), "{rule:?}: {seen:?}");
    }
    assert!(seen.contains("zip after a removal"), "{seen:?}");
}
