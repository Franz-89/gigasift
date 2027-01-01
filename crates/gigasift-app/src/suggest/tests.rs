use std::cell::{Cell, RefCell};

use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::TreeBuilder;
use gigasift_rules::{Facts, Place, PlaceKind, Thresholds, suggest};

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

fn temporary(tree: &Tree) -> [Place; 1] {
    [Place {
        node: node(tree, "Temp"),
        kind: PlaceKind::Temp,
    }]
}

/// Says of each that nobody uses it.
fn free(nodes: &[NodeId], _: Instant) -> Vec<Answer> {
    nodes
        .iter()
        .map(|&node| Answer::InUse(node, false))
        .collect()
}

fn outcome(questions: Vec<Question>) -> Outcome {
    Outcome {
        suggestions: Vec::new(),
        questions,
    }
}

#[test]
fn use_is_asked_at_once_of_the_most_bytes_for_each_entry_first() {
    let tree = built(&[
        (r"Temp\job\a", 2 * MIB, 30),
        (r"Temp\job\b", 2 * MIB, 30),
        (r"Temp\job\c", 2 * MIB, 30),
        (r"Temp\large", 3 * MIB, 30),
        (r"Temp\small", MIB, 30),
    ]);
    let places = temporary(&tree);
    let asked = RefCell::new(Vec::new());
    let start = Instant::now();

    settle(
        &tree,
        rules(&tree, &places),
        |nodes, until| {
            asked.borrow_mut().push((nodes.to_vec(), until));
            free(nodes, until)
        },
        |question, _| panic!("{question:?}"),
        || start,
        || false,
    )
    .unwrap();

    // 3 MiB for one entry, then less than 2 MiB for each of the folder, then 1 MiB.
    let order = [r"Temp\large", r"Temp\job", r"Temp\small"].map(|path| node(&tree, path));
    assert_eq!(*asked.borrow(), [(order.to_vec(), start + IN_USE_TIME)]);
}

#[test]
fn use_that_comes_up_past_the_time_is_still_put_to_what_reads_the_disk() {
    let tree = built(&[("a", MIB, 30), ("b", MIB, 30)]);
    let [a, b] = ["a", "b"].map(|name| node(&tree, name));
    let asked = RefCell::new(Vec::new());
    let start = Instant::now();
    let now = Cell::new(start);

    settle(
        &tree,
        |answers| match answers.len() {
            0 => outcome(vec![Question::InUse(a)]),
            _ => outcome(vec![Question::InUse(b)]),
        },
        |nodes, until| {
            asked.borrow_mut().push((nodes.to_vec(), until));
            now.set(now.get() + IN_USE_TIME * 2);
            free(nodes, until)
        },
        |question, _| panic!("{question:?}"),
        || now.get(),
        || false,
    )
    .unwrap();

    // Only it can tell what is late from what can never be answered.
    let until = start + IN_USE_TIME;
    assert_eq!(*asked.borrow(), [(vec![a], until), (vec![b], until)]);
}

#[test]
fn git_is_asked_before_the_time_for_use_begins() {
    let tree = built(&[("a", 2 * MIB, 30), ("b", MIB, 30)]);
    let [a, b] = ["a", "b"].map(|name| node(&tree, name));
    let questions = vec![Question::InUse(a), Question::Versioned(b)];
    let start = Instant::now();
    let now = Cell::new(start);
    let asked = RefCell::new(Vec::new());

    settle(
        &tree,
        |_| outcome(questions.clone()),
        |_, until| {
            asked.borrow_mut().push("use");
            assert_eq!(until, start + IN_USE_TIME * 2);
            Vec::new()
        },
        |_, _| {
            asked.borrow_mut().push("git");
            now.set(start + IN_USE_TIME);
            None
        },
        || now.get(),
        || false,
    )
    .unwrap();

    assert_eq!(*asked.borrow(), ["git", "use"]);
}

#[test]
fn once_stopped_the_rules_are_not_run_again() {
    let tree = built(&[("a", MIB, 30)]);
    let a = node(&tree, "a");
    let runs = Cell::new(0);
    let stop = Cell::new(false);

    let settled = settle(
        &tree,
        |_| {
            runs.set(runs.get() + 1);
            outcome(vec![Question::InUse(a)])
        },
        |nodes, until| {
            stop.set(true);
            free(nodes, until)
        },
        |question, _| panic!("{question:?}"),
        Instant::now,
        || stop.get(),
    );

    assert!(settled.is_none());
    assert_eq!(runs.get(), 1);
}

#[test]
fn a_zip_without_an_answer_is_counted_once() {
    let zip = |folder| Question::ZipSaving {
        folder: NodeId(folder),
        without: Vec::new(),
    };
    let mut count = ZipCount::default();

    count.seen(&[zip(1), zip(2), Question::InUse(NodeId(3))]);
    assert_eq!(count.begin(), (1, 2));
    // The one that got no answer is asked for again by the rules.
    count.seen(&[zip(1), zip(2)]);
    assert_eq!(count.begin(), (2, 2));
}

#[test]
fn a_question_without_an_answer_is_not_asked_again_and_the_asking_ends() {
    let tree = built(&[(r"Temp\a", MIB, 30), (r"Temp\b", MIB, 30)]);
    let places = temporary(&tree);
    let asked = Cell::new(0);

    let settled = settle(
        &tree,
        rules(&tree, &places),
        |nodes, _| {
            asked.set(asked.get() + nodes.len());
            assert!(asked.get() <= 2, "asked again");
            Vec::new()
        },
        |question, _| panic!("{question:?}"),
        Instant::now,
        || false,
    )
    .unwrap();

    assert_eq!(asked.get(), 2);
    assert!(settled.outcome.suggestions.is_empty());
}

#[test]
fn zips_are_estimated_last_largest_first_and_not_past_their_time() {
    let tree = built(&[
        (r"one\f", MIB, 400),
        (r"two\f", 3 * MIB, 400),
        (r"three\f", 2 * MIB, 400),
        (r"other\f", MIB, 400),
    ]);
    let zip = |path| Question::ZipSaving {
        folder: node(&tree, path),
        without: Vec::new(),
    };
    let versioned = Question::Versioned(node(&tree, "other"));
    let questions = vec![zip("one"), zip("two"), versioned.clone(), zip("three")];
    let asked = RefCell::new(Vec::new());
    let start = Instant::now();
    let time = Cell::new(start);

    let settled = settle(
        &tree,
        |_| outcome(questions.clone()),
        |nodes, _| panic!("{nodes:?}"),
        |question, until| {
            asked.borrow_mut().push(question.clone());
            // Two estimates fit in the time of the zips. Each answers, the last one just then.
            let &Question::ZipSaving { folder, .. } = question else {
                return None;
            };
            assert_eq!(until, Some(start + ZIP_TIME));
            time.set(time.get() + ZIP_TIME / 2);
            Some(Answer::ZipRefused(folder))
        },
        || time.get(),
        || false,
    )
    .unwrap();

    assert_eq!(*asked.borrow(), [versioned, zip("two"), zip("three")]);
    assert_eq!(settled.not_estimated, 1);
}

#[test]
fn nothing_is_asked_once_stopped() {
    let tree = built(&[(r"Temp\a", MIB, 30)]);
    let places = temporary(&tree);

    let settled = settle(
        &tree,
        rules(&tree, &places),
        |_, _| panic!("asked"),
        |_, _| panic!("asked"),
        Instant::now,
        || true,
    );

    assert!(settled.is_none());
}

#[test]
fn an_estimate_cut_short_at_the_time_is_counted() {
    let tree = built(&[(r"one\a", MIB, 500)]);
    let question = Question::ZipSaving {
        folder: node(&tree, "one"),
        without: Vec::new(),
    };
    let start = Instant::now();
    let time = Cell::new(start);

    let settled = settle(
        &tree,
        |_| outcome(vec![question.clone()]),
        free,
        |_, until| {
            assert_eq!(until, Some(start + ZIP_TIME));
            time.set(start + ZIP_TIME);
            None
        },
        || time.get(),
        || false,
    )
    .unwrap();

    assert_eq!(settled.not_estimated, 1);
}
