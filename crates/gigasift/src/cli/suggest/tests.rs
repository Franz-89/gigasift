use std::time::Duration;

use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::TreeBuilder;
use gigasift_rules::{Action, Answer, Evidence, Facts, Outcome, Place, PlaceKind, RuleId};

use super::*;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const MIB: u64 = 1 << 20;

/// A tree built from paths with `\`, under the root `T:\`. A file has a size and an age in days.
fn built(files: &[(&str, u64, i64)]) -> Tree {
    let mut builder = TreeBuilder::new(1, b"T:\\");
    let mut folders: Vec<(String, u64)> = Vec::new();
    let mut next = 2;
    for &(path, bytes, age) in files {
        let mut parent = 1;
        let mut names = path.split('\\').peekable();
        let mut so_far = String::new();
        while let Some(name) = names.next() {
            so_far.push('\\');
            so_far.push_str(name);
            let last = names.peek().is_none();
            if let Some(&(_, id)) = folders.iter().find(|(known, _)| *known == so_far) {
                parent = id;
                continue;
            }
            next += 1;
            builder.add(&Record {
                file_id: next,
                links: &[Link {
                    parent_id: parent,
                    name: name.as_bytes(),
                }],
                logical: if last { bytes } else { 0 },
                allocated: if last { bytes } else { 0 },
                modified: NOW - age * DAY,
                flags: if last {
                    Flags::default()
                } else {
                    Flags::DIRECTORY
                },
            });
            if !last {
                folders.push((so_far.clone(), next));
            }
            parent = next;
        }
    }
    builder.finish()
}

fn node(tree: &Tree, path: &str) -> NodeId {
    path.split('\\').fold(tree.root(), |folder, name| {
        tree.children(folder)
            .find(|&child| tree.name(child) == name.as_bytes())
            .unwrap_or_else(|| panic!("{path} is not in the tree"))
    })
}

fn rules<'a>(tree: &'a Tree, places: &'a [Place]) -> impl Fn(&[Answer]) -> Outcome + 'a {
    move |answers| {
        suggest(
            tree,
            &Facts {
                now: NOW,
                thresholds: Thresholds::default(),
                cloud_drive: false,
                places,
                running: Some(&[]),
                ignored: &[],
                kept: &[],
                answers,
                unreadable: &[],
                whole_volume: true,
            },
        )
    }
}

/// Says of each that nobody uses it.
fn free(nodes: &[NodeId], _: Instant) -> Vec<Answer> {
    nodes
        .iter()
        .map(|&node| Answer::InUse(node, false))
        .collect()
}

fn suggestion(rule: RuleId, level: Level, bytes: u64, nodes: Vec<NodeId>) -> Suggestion {
    Suggestion {
        rule,
        level,
        action: Action::Delete,
        nodes,
        bytes,
        after: Vec::new(),
        evidence: Evidence {
            app: None,
            days_still: Some(40),
            use_unchecked: false,
        },
        synced: false,
    }
}

fn report<'a>(tree: &'a Tree, settled: &'a Settled) -> Report<'a> {
    static NOTHING: Compress = Compress {
        found: Vec::new(),
        not_estimated: 0,
    };
    Report {
        tree,
        settled,
        compress: &NOTHING,
        unreadable: 0,
        elevated: true,
        cloud_drive: false,
        whole_volume: true,
        top: 5,
    }
}

fn text(report: &Report<'_>) -> String {
    let mut out = Vec::new();
    write_text(report, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

fn said(suggestions: Vec<Suggestion>) -> Settled {
    Settled {
        outcome: Outcome {
            suggestions,
            questions: Vec::new(),
        },
        not_estimated: 0,
    }
}

fn places_in(text: &str, parts: &[&str]) {
    let at: Vec<_> = parts
        .iter()
        .map(|part| {
            text.find(part)
                .unwrap_or_else(|| panic!("no {part}:\n{text}"))
        })
        .collect();
    assert!(at.is_sorted(), "{at:?}:\n{text}");
}

#[test]
fn three_parts_each_with_its_sum_and_information_is_never_added() {
    let tree = built(&[("a", MIB, 30), ("b", MIB, 30), ("c", MIB, 30), ("d", 1, 30)]);
    let one = |name| vec![node(&tree, name)];
    let settled = said(vec![
        suggestion(RuleId::TempFiles, Level::Safe, 3 * MIB, one("a")),
        suggestion(RuleId::Installers, Level::Review, 5 * MIB, one("b")),
        suggestion(RuleId::Thumbnails, Level::Safe, 4 * MIB, one("d")),
        suggestion(RuleId::Hibernation, Level::Info, 9 * MIB, one("c")),
    ]);
    let text = text(&report(&tree, &settled));

    places_in(
        &text,
        &[
            "Safe to delete: 7.0 MiB",
            "temporary files, 3.0 MiB",
            r"T:\a",
            "thumbnails, 4.0 MiB",
            "For you to judge: 5.0 MiB",
            "downloaded installers, 5.0 MiB",
            "For your information",
            "hibernation file, 9.0 MiB",
            "gigasift delete <path>",
            "gigasift duplicates <drive or folder>",
        ],
    );
    assert!(
        !text.contains("21.0 MiB") && !text.contains("16.0 MiB"),
        "{text}"
    );
    for suggestion in &settled.outcome.suggestions {
        let why = words::why(suggestion, &Thresholds::default(), size);
        assert!(text.contains(&why), "{text}");
        assert!(text.contains(&words::what_happens(suggestion)), "{text}");
    }
}

#[test]
fn five_paths_the_largest_first_and_the_rest_counted() {
    let names = ["n1", "n2", "n3", "n4", "n5", "n6", "n7"];
    let files: Vec<_> = (1..)
        .zip(names)
        .map(|(n, name)| (name, n * MIB, 30))
        .collect();
    let tree = built(&files);
    let nodes = names.map(|name| node(&tree, name)).to_vec();
    let settled = said(vec![suggestion(RuleId::TempFiles, Level::Safe, MIB, nodes)]);

    let shown = text(&report(&tree, &settled));
    places_in(&shown, &["n7", "n6", "n5", "n4", "n3", "and 2 more"]);
    assert!(!shown.contains(r"T:\n2"), "{shown}");

    let mut two = report(&tree, &settled);
    two.top = 2;
    let shown = text(&two);
    places_in(&shown, &["n7", "n6", "and 5 more"]);
    assert!(!shown.contains(r"T:\n5"), "{shown}");
}

#[test]
fn what_is_to_be_removed_before_a_zip_is_said_before_it() {
    let tree = built(&[(r"project\target\f", MIB, 400), (r"project\f", MIB, 400)]);
    let mut zip = suggestion(
        RuleId::StillFolders,
        Level::Review,
        MIB,
        vec![node(&tree, "project")],
    );
    zip.action = Action::Zip;
    zip.after = vec![node(&tree, r"project\target")];
    zip.synced = true;
    let settled = said(vec![zip]);

    let text = text(&report(&tree, &settled));

    places_in(
        &text,
        &[
            words::REMOVE_FIRST,
            r"T:\project\target",
            "then zip these:\n      T:\\project\n",
        ],
    );
    assert!(text.contains("on your other devices too"), "{text}");
}

#[test]
fn names_from_the_disk_cannot_steer_the_terminal() {
    let tree = built(&[("a\u{1b}[2J", MIB, 30)]);
    let nodes = vec![node(&tree, "a\u{1b}[2J")];
    let settled = said(vec![suggestion(RuleId::TempFiles, Level::Safe, MIB, nodes)]);

    let text = text(&report(&tree, &settled));

    assert!(!text.contains('\u{1b}'), "{text:?}");
    assert!(text.contains(r"T:\a<U+001B>[2J"), "{text}");
}

#[test]
fn the_last_lines_follow_what_was_suggested() {
    let tree = built(&[("a", MIB, 30)]);
    let of = |action| {
        let mut one = suggestion(
            RuleId::StillFolders,
            Level::Review,
            MIB,
            vec![node(&tree, "a")],
        );
        one.action = action;
        text(&report(&tree, &said(vec![one])))
    };

    for action in [Action::Delete, Action::Choose] {
        let shown = of(action);
        assert!(shown.contains("gigasift delete <path>"), "{shown}");
        assert!(!shown.contains("gigasift zip"), "{shown}");
    }
    let shown = of(Action::Zip);
    assert!(shown.contains("gigasift zip <path>"), "{shown}");
    assert!(!shown.contains("gigasift delete"), "{shown}");
    let shown = of(Action::EmptyRecycleBin);
    assert!(!shown.contains("gigasift delete"), "{shown}");
    assert!(!shown.contains("gigasift zip"), "{shown}");
    assert!(shown.contains("Nothing was removed."), "{shown}");
}

#[test]
fn a_folder_alone_is_told_at_the_top_and_in_json() {
    let tree = built(&[("a", MIB, 30)]);
    let settled = said(Vec::new());
    let whole = report(&tree, &settled);
    assert!(!text(&whole).contains(words::ONLY_A_FOLDER));

    let mut folder = report(&tree, &settled);
    folder.whole_volume = false;
    places_in(
        &text(&folder),
        &[words::ONLY_A_FOLDER, words::NOTHING_SUGGESTED],
    );
    for (shown, expected) in [(&whole, true), (&folder, false)] {
        let mut out = Vec::new();
        write_json(shown, &mut out).unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["whole_volume"], expected);
    }
}

#[test]
fn no_path_is_named_with_top_0_and_none_is_counted() {
    let tree = built(&[(r"project\target\f", MIB, 400), (r"project\f", MIB, 400)]);
    let mut zip = suggestion(
        RuleId::StillFolders,
        Level::Review,
        MIB,
        vec![node(&tree, "project")],
    );
    zip.action = Action::Zip;
    zip.after = vec![node(&tree, r"project\target")];
    let settled = said(vec![zip]);
    let mut none = report(&tree, &settled);
    none.top = 0;

    let shown = text(&none);

    assert!(!shown.contains(r"T:\"), "{shown}");
    // Paths and their count are indented further than what is said of them.
    assert!(
        !shown.lines().any(|line| line.starts_with("      ")),
        "{shown}"
    );
    assert!(!shown.contains(words::REMOVE_FIRST), "{shown}");
}

#[test]
fn what_could_not_be_seen_or_estimated_is_said() {
    let tree = built(&[("a", MIB, 30)]);
    let mut settled = said(Vec::new());
    let shown = text(&report(&tree, &settled));
    assert!(shown.contains(words::NOTHING_SUGGESTED), "{shown}");
    assert!(!shown.contains("gigasift delete"), "{shown}");

    settled.not_estimated = 2;
    let mut partial = report(&tree, &settled);
    partial.unreadable = 3;
    partial.elevated = false;
    let shown = text(&partial);
    places_in(&shown, &["3 places", "administrator"]);
    assert!(shown.contains("2 folders"), "{shown}");

    let mut cloud = report(&tree, &settled);
    cloud.cloud_drive = true;
    let shown = text(&cloud);
    assert!(shown.contains(words::CLOUD_DRIVE), "{shown}");
    assert!(!shown.contains(words::NOTHING_SUGGESTED), "{shown}");
}

#[test]
fn json_has_every_path_and_the_sums() {
    let tree = built(&[("a", MIB, 30), ("b", 2 * MIB, 30), ("c", MIB, 30)]);
    let at = |name| node(&tree, name);
    let mut review = suggestion(
        RuleId::TempFiles,
        Level::Review,
        3 * MIB,
        vec![at("a"), at("b")],
    );
    review.evidence.use_unchecked = true;
    let information = suggestion(RuleId::Hibernation, Level::Info, MIB, vec![at("c")]);
    let settled = said(vec![review, information]);
    let mut shown = report(&tree, &settled);
    shown.top = 1;

    let mut out = Vec::new();
    write_json(&shown, &mut out).unwrap();
    let value: Value = serde_json::from_slice(&out).unwrap();

    assert_eq!(value["format"], 1);
    assert_eq!(value["command"], "suggest");
    assert_eq!(value["sums"], json!({ "safe": 0, "review": 3 * MIB }));
    assert_eq!(value["not_estimated"], 0);
    assert_eq!(value["unreadable"], 0);
    assert_eq!(value["cloud_drive"], false);
    let first = &value["suggestions"][0];
    assert_eq!(first["rule"], "temp_files");
    assert_eq!(first["level"], "review");
    assert_eq!(first["app"], Value::Null);
    assert_eq!(first["action"], "recycle");
    assert_eq!(first["bytes"], 3 * MIB);
    assert_eq!(first["paths"], json!([r"T:\b", r"T:\a"]));
    assert_eq!(first["after"], json!([]));
    assert_eq!(first["synced"], false);
    assert_eq!(first["days_still"], 40);
    assert_eq!(first["use_unchecked"], true);
    for field in ["why", "what_happens"] {
        assert!(first[field].as_str().unwrap().len() > 10, "{field}");
    }
}

#[test]
fn what_lies_inside_something_suggested_is_not_counted_again() {
    let tree = built(&[(r"Temp\job\inner\f", 2 * MIB, 30), (r"Temp\job\g", MIB, 30)]);
    // A temporary folder inside another one.
    let places = [
        Place {
            node: node(&tree, "Temp"),
            kind: PlaceKind::Temp,
        },
        Place {
            node: node(&tree, r"Temp\job"),
            kind: PlaceKind::Temp,
        },
    ];

    let settled = settle(
        &tree,
        rules(&tree, &places),
        free,
        |_, _| None,
        Instant::now,
        || false,
    )
    .unwrap();

    let shown = text(&report(&tree, &settled));
    assert!(shown.contains("Safe to delete: 3.0 MiB"), "{shown}");
    let listed: Vec<_> = settled
        .outcome
        .suggestions
        .iter()
        .flat_map(|suggestion| &suggestion.nodes)
        .map(|&node| PathBuf::from(full_path(&tree, node)))
        .collect();
    for path in &listed {
        let holders = listed
            .iter()
            .filter(|other| path.starts_with(other))
            .count();
        assert_eq!(holders, 1, "{listed:?}");
    }
}

#[test]
fn the_line_on_the_screen_moves() {
    let start = Instant::now();
    let looking = Doing::Looking(start);
    let at = |seconds| looking.line(start + Duration::from_secs(seconds));
    assert_eq!(at(0), "Looking for what could be removed: 0 s");
    assert_eq!(at(12), "Looking for what could be removed: 12 s");

    let counted = Arc::new(Progress::default());
    let doing = Doing::Estimating {
        number: 2,
        of: 5,
        counted: Arc::clone(&counted),
    };
    counted.add_items(1);
    assert_eq!(
        doing.line(start),
        "Estimating zips: 2 of 5, 1 entry looked at"
    );
    counted.set_bytes_total(4 * MIB);
    counted.add_bytes(MIB);
    assert_eq!(
        doing.line(start),
        "Estimating zips: 2 of 5, 1.0 MiB of 4.0 MiB read"
    );
}

#[test]
fn programs_worth_compressing_come_last_with_their_command_and_in_no_sum() {
    let tree = built(&[
        (r"Games\Kites\data", 3000 * MIB, 1),
        (r"Games\Boats\data", 2000 * MIB, 1),
    ]);
    let advised = |path, before, expected| Advised {
        node: node(&tree, path),
        files: 1,
        before: before * MIB,
        expected: expected * MIB,
        left: Default::default(),
    };
    let compress = Compress {
        found: vec![
            advised(r"Games\Kites", 3000, 1976),
            advised(r"Games\Boats", 2000, 976),
        ],
        not_estimated: 2,
    };
    let settled = said(Vec::new());
    let mut report = report(&tree, &settled);
    assert!(text(&report).contains(words::NOTHING_SUGGESTED));
    report.compress = &compress;
    let told = text(&report);
    places_in(
        &told,
        &[
            "There was no time to estimate what compressing 2 folders would save.",
            "Programs worth compressing where they are: about 2.0 GiB less",
            r"T:\Games\Kites, 2.9 GiB now, about 1.9 GiB once compressed",
            r"T:\Games\Boats, ",
            words::NOTHING_REMOVED,
            "  gigasift compress <path>",
        ],
    );
    assert!(!told.contains(words::NOTHING_SUGGESTED));
    report.top = 1;
    let told = text(&report);
    assert!(told.contains("and 1 more") && !told.contains("Boats"));

    let mut out = Vec::new();
    write_json(&report, &mut out).unwrap();
    let told: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(told["suggestions"], json!([]));
    assert_eq!(told["sums"], json!({ "safe": 0, "review": 0 }));
    assert_eq!(told["compress_not_estimated"], 2);
    assert_eq!(told["compress"].as_array().unwrap().len(), 2);
    assert_eq!(
        told["compress"][1],
        json!({
            "path": r"T:\Games\Boats",
            "files": 1,
            "bytes": 2000 * MIB,
            "expected": 976 * MIB,
            "saving": 1024 * MIB,
        })
    );
}
