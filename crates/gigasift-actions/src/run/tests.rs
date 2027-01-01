use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::ops::ControlFlow;
use std::rc::Rc;

use gigasift_core::record::{Flags, Link, Record};

use super::*;
use crate::guard::Guard;
use crate::plan::{Choice, Request};
use crate::platform::Entry;
use crate::testing::Dice;
use crate::testing::sim::{BinEntry, Disk, Op, Sim};

/// A ledger in memory, writing in the log of the disk too.
#[derive(Default)]
pub(crate) struct Memory {
    pub(crate) intents: Vec<(String, Action, u64)>,
    pub(crate) endings: Vec<(u64, Ending)>,
    /// The call, intents and endings counted together, from which it fails.
    pub(crate) broken_from: Option<usize>,
    pub(crate) calls: usize,
    pub(crate) log: Rc<RefCell<Vec<String>>>,
}

impl Memory {
    fn call(&mut self, what: &str) -> io::Result<()> {
        self.calls += 1;
        if self.broken_from.is_some_and(|from| self.calls > from) {
            return Err(io::Error::other("full"));
        }
        self.log.borrow_mut().push(what.to_owned());
        Ok(())
    }
}

impl Ledger for Memory {
    fn intend(&mut self, intent: &Intent<'_>) -> io::Result<Ticket> {
        self.call("intend")?;
        let path = String::from_utf8_lossy(&intent.path[1..].join(&b'/')).into_owned();
        self.intents.push((path, intent.action, intent.size));
        Ok(Ticket(self.intents.len() as u64 - 1))
    }

    fn settle(&mut self, ticket: Ticket, ending: &Ending) -> io::Result<()> {
        self.call("settle")?;
        self.endings.push((ticket.0, ending.clone()));
        Ok(())
    }
}

/// A path as the outcome gives it.
pub(crate) fn path(path: &str) -> Vec<Vec<u8>> {
    let names = std::iter::once("root").chain(path.split('/'));
    names.map(|name| name.as_bytes().to_vec()).collect()
}

pub(crate) const BIN: Choice = Choice::Recycle;
pub(crate) const ZIP: Choice = Choice::Zip { archive: 1 };

/// The node at a path, the root left out.
pub(crate) fn node(tree: &Tree, path: &str) -> NodeId {
    path.split('/').fold(tree.root(), |at, name| {
        let mut children = tree.children(at);
        let found = children.find(|&child| tree.name(child) == name.as_bytes());
        found.expect("not in the tree")
    })
}

pub(crate) fn requests(tree: &Tree, chosen: &[(&str, Choice)]) -> Vec<Request> {
    let request = |&(path, choice)| Request {
        node: node(tree, path),
        choice,
    };
    chosen.iter().map(request).collect()
}

pub(crate) fn no_check(_: &Item) -> Result<Prepared, Box<dyn Error + Send + Sync>> {
    Ok(Prepared::default())
}

fn run_all(
    sim: &Sim<'_>,
    tree: &Tree,
    chosen: &[(&str, Choice)],
    before: &mut Before<'_>,
    ledger: &mut Memory,
    progress: &Progress,
) -> Outcome<u64> {
    let guard = Guard::new(tree, &[]).unwrap();
    let plan = Plan::new(&guard, &requests(tree, chosen));
    assert_eq!(plan.refused(), []);
    run(&plan, sim, before, ledger, progress)
}

fn go(sim: &Sim<'_>, tree: &Tree, chosen: &[(&str, Choice)]) -> Outcome<u64> {
    let mut ledger = Memory::default();
    run_all(
        sim,
        tree,
        chosen,
        &mut no_check,
        &mut ledger,
        &Progress::default(),
    )
}

/// The paths now in the Bin.
fn binned(sim: &Sim<'_>) -> Vec<String> {
    let disk = sim.disk.borrow();
    disk.bin.iter().map(|binned| binned.path.clone()).collect()
}

/// One letter for each result: in the Bin, set aside, skipped, failed, not
/// reached.
pub(crate) fn letters(outcome: &Outcome<u64>) -> String {
    let letter = |done: &Done| match done.status {
        Status::InBin => 'B',
        Status::Deleted => 'D',
        Status::Partial { .. } => 'P',
        Status::SetAside(_) => 'A',
        Status::Skipped(_) => 'S',
        Status::Failed(_) => 'F',
        Status::NotReached => 'N',
    };
    outcome.results.iter().map(letter).collect()
}

fn skip(done: &Done) -> &Skip {
    match &done.status {
        Status::Skipped(skip) => skip,
        other => panic!("not skipped: {other:?}"),
    }
}

/// Every node with all the tree says of it, by path. Ids the scan made up are
/// left out.
pub(crate) fn describe(tree: &Tree) -> Vec<String> {
    let mut lines = Vec::new();
    let mut to_visit = vec![(tree.root(), Vec::new())];
    while let Some((node, path)) = to_visit.pop() {
        let folder = tree.flags(node).contains(Flags::DIRECTORY);
        let id = (!folder).then(|| tree.file_id(node));
        lines.push(format!(
            "{path:?} {:?} {id:?} {:?} {:?}",
            tree.flags(node),
            tree.own(node),
            tree.totals(node),
        ));
        for child in tree.children(node) {
            let mut path = path.clone();
            path.push(String::from_utf8_lossy(tree.name(child)).into_owned());
            to_visit.push((child, path));
        }
    }
    lines.sort();
    lines
}

fn assert_like_a_new_scan(sim: &Sim<'_>, mut tree: Tree, outcome: &Outcome<u64>) {
    tree.apply(&outcome.changes);
    assert_eq!(describe(&tree), describe(&sim.scan()));
}

pub(crate) fn small<'a>() -> Sim<'a> {
    Sim::new(|disk| {
        disk.dir("work");
        disk.dir("work/old");
        disk.file("work/old/a", 10);
        disk.dir("work/old/deep");
        disk.file("work/old/deep/b", 20);
        disk.link("work/old/link");
        disk.file("work/note", 5);
        disk.file("keep", 7);
    })
}

#[test]
fn what_is_chosen_goes_to_the_bin_and_the_tree_then_matches_a_new_scan() {
    let sim = small();
    let tree = sim.scan();
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let chosen = [("work/old", BIN), ("work/note", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut no_check, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "BB");
    assert_eq!(binned(&sim), ["work/old", "work/note"]);
    assert_eq!((outcome.in_bin, outcome.written), (35, 0));
    assert!(outcome.rescan.is_empty() && outcome.stopped.is_none());
    assert_eq!((progress.items(), progress.bytes_done()), (2, 35));
    assert_eq!(
        ledger.intents[1],
        ("work/note".to_owned(), Action::Recycle, 5)
    );
    assert!(matches!(
        ledger.endings[..],
        [(0, Ending::InBin), (1, Ending::InBin)]
    ));
    let first = &outcome.bin.items()[0];
    assert_eq!(first.path(), [&b"root"[..], b"work", b"old"]);
    assert_eq!(first.receipt(), Some(&0));
    assert_like_a_new_scan(&sim, tree, &outcome);
}

#[test]
fn an_item_without_a_receipt_is_still_in_the_bin() {
    let mut sim = small();
    sim.no_receipts = true;
    let tree = sim.scan();

    let outcome = go(&sim, &tree, &[("keep", BIN)]);

    assert_eq!(letters(&outcome), "B");
    assert_eq!(outcome.bin.items()[0].receipt(), None);
}

#[test]
fn what_is_checked_is_what_is_moved_with_nothing_between() {
    let sim = small();
    let tree = sim.scan();
    let mut ledger = Memory {
        log: sim.log.clone(),
        ..Memory::default()
    };
    let log = sim.log.clone();
    let mut before = |_: &Item| {
        log.borrow_mut().push("before".to_owned());
        Ok(Prepared::default())
    };

    let progress = Progress::default();
    let chosen = [("work/old", BIN)];
    run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert_eq!(
        *sim.log.borrow(),
        [
            "intend",
            "before",
            "open 0 work/old",
            "state 0",
            "contents 0",
            "bin_accepts 0",
            "recycle 0",
            "settle",
        ]
    );
}

#[test]
fn a_zip_is_tried_before_the_archive_is_made_and_checked_again_after() {
    let sim = small();
    let tree = sim.scan();
    let log = sim.log.clone();
    let mut before = |_: &Item| {
        log.borrow_mut().push("before".to_owned());
        Ok(Prepared { written: 3 })
    };
    let mut ledger = Memory::default();
    let progress = Progress::default();

    // No link in a folder to zip.
    sim.change(|disk| disk.remove("work/old/link"));
    let tree = {
        drop(tree);
        sim.scan()
    };
    let chosen = [("work/old", ZIP)];
    let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "B");
    assert_eq!(outcome.written, 3);
    assert_eq!(
        sim.log.borrow()[..],
        [
            "open 0 work/old",
            "state 0",
            "contents 0",
            "bin_accepts 0",
            "before",
            "open 1 work/old",
            "state 1",
            "contents 1",
            "bin_accepts 1",
            "recycle 1",
        ]
    );
}

#[test]
fn a_file_written_to_since_the_scan_stays() {
    for change in [
        |disk: &mut Disk| disk.get("keep").logical += 1,
        |disk: &mut Disk| disk.get("keep").modified += 1,
    ] {
        let sim = small();
        let tree = sim.scan();
        sim.change(change);

        let outcome = go(&sim, &tree, &[("keep", BIN)]);

        assert!(matches!(skip(&outcome.results[0]), Skip::Changed));
        assert_eq!(outcome.rescan, [path("keep")]);
        assert!(binned(&sim).is_empty() && outcome.changes.is_empty());
    }
}

#[test]
fn an_item_replaced_by_another_stays() {
    let changes: [fn(&mut Disk); 3] = [
        // Alike in everything but the id.
        |disk| disk.file("keep", 7),
        |disk| disk.dir("keep"),
        |disk| disk.link("keep"),
    ];
    for change in changes {
        let sim = small();
        let tree = sim.scan();
        sim.change(change);

        let outcome = go(&sim, &tree, &[("keep", BIN)]);

        assert!(matches!(skip(&outcome.results[0]), Skip::Replaced));
        assert!(binned(&sim).is_empty());
    }
}

#[test]
fn a_folder_replaced_by_a_link_or_another_folder_stays() {
    let changes: [fn(&mut Disk); 2] = [
        |disk| disk.link("work/old"),
        |disk| {
            disk.rename("work/old", "elsewhere");
            disk.dir("work/old");
        },
    ];
    for change in changes {
        let sim = small();
        let tree = sim.scan();
        sim.change(change);

        let outcome = go(&sim, &tree, &[("work/old", BIN)]);

        assert!(matches!(skip(&outcome.results[0]), Skip::Replaced));
        assert!(binned(&sim).is_empty());
    }
}

#[test]
fn an_item_gone_is_missing_and_to_be_read_again() {
    let changes: [fn(&mut Disk); 2] = [
        |disk| disk.remove("work/note"),
        // Nothing is reached through a link.
        |disk| disk.link("work"),
    ];
    for change in changes {
        let sim = small();
        let tree = sim.scan();
        sim.change(change);

        let outcome = go(&sim, &tree, &[("work/note", BIN)]);

        assert!(matches!(skip(&outcome.results[0]), Skip::Missing));
        assert_eq!(outcome.rescan, [path("work/note")]);
    }
}

#[test]
fn a_folder_holding_something_new_stays() {
    let changes: [fn(&mut Disk); 3] = [
        |disk| disk.file("work/old/new", 1),
        |disk| disk.dir("work/old/deep/new"),
        |disk| disk.rename("work/old/a", "work/old/renamed"),
    ];
    for change in changes {
        let sim = small();
        let tree = sim.scan();
        sim.change(change);

        let outcome = go(&sim, &tree, &[("work/old", BIN)]);

        assert!(matches!(skip(&outcome.results[0]), Skip::Unexpected));
        assert_eq!(outcome.rescan, [path("work/old")]);
        assert!(binned(&sim).is_empty());
    }
}

#[test]
fn a_folder_holding_something_changed_stays() {
    let changes: [fn(&mut Disk); 6] = [
        |disk| disk.get("work/old/deep/b").logical += 1,
        |disk| disk.get("work/old/deep/b").modified += 1,
        |disk| disk.file("work/old/deep/b", 20),
        |disk| disk.dir("work/old/a"),
        |disk| disk.link("work/old/deep"),
        |disk| disk.link("work/old/link"),
    ];
    for change in changes {
        let sim = small();
        let tree = sim.scan();
        sim.change(change);

        let outcome = go(&sim, &tree, &[("work/old", BIN)]);

        assert!(matches!(skip(&outcome.results[0]), Skip::ContentChanged));
        assert!(binned(&sim).is_empty());
    }
}

#[test]
fn a_folder_that_lost_something_goes() {
    let sim = small();
    let tree = sim.scan();
    sim.change(|disk| disk.remove("work/old/deep"));

    let outcome = go(&sim, &tree, &[("work/old", BIN)]);

    assert_eq!(letters(&outcome), "B");
    assert_like_a_new_scan(&sim, tree, &outcome);
}

#[test]
fn the_date_of_a_folder_is_not_compared() {
    let sim = small();
    let tree = sim.scan();
    sim.change(|disk| {
        disk.get("work/old").modified += 1;
        disk.get("work/old/deep").modified += 1;
        disk.get("work/old/link").modified += 1;
    });

    assert_eq!(letters(&go(&sim, &tree, &[("work/old", BIN)])), "B");
}

#[test]
fn ids_the_scan_made_up_are_not_compared() {
    let mut sim = small();
    sim.invented = true;
    let tree = sim.scan();

    let outcome = go(&sim, &tree, &[("work/old", BIN), ("work/note", BIN)]);

    assert_eq!(letters(&outcome), "BB");
    assert_like_a_new_scan(&sim, tree, &outcome);
}

#[test]
fn a_tree_with_two_entries_at_one_path_skips_the_folder() {
    let sim = small();
    let tree = sim.scan_with(|builder| {
        let folder = sim.disk.borrow().find("work/old").unwrap();
        builder.add(&Record {
            file_id: 999,
            links: &[Link {
                parent_id: 100 + folder as u64,
                name: b"a",
            }],
            logical: 10,
            allocated: 10,
            modified: 1,
            flags: Flags::default(),
        });
    });

    let outcome = go(&sim, &tree, &[("work/old", BIN)]);

    assert!(matches!(skip(&outcome.results[0]), Skip::Ambiguous));
    assert!(binned(&sim).is_empty());
}

#[test]
fn a_file_in_use_is_reported_and_the_others_go() {
    let sim = small();
    let tree = sim.scan();
    sim.change(|disk| disk.get("work/old/deep/b").in_use = true);

    let outcome = go(&sim, &tree, &[("work/old", BIN), ("keep", BIN)]);

    assert_eq!(letters(&outcome), "FB");
    assert!(matches!(
        outcome.results[0].status,
        Status::Failed(Failure::InUse)
    ));
    assert_eq!(outcome.rescan, [path("work/old")]);
    assert_eq!(binned(&sim), ["keep"]);
}

#[test]
fn a_failing_call_stops_one_item_only() {
    for op in [Op::Open, Op::State, Op::Contents, Op::Recycle] {
        let mut sim = small();
        sim.fail(op, 0, Failure::Denied);
        let tree = sim.scan();

        let outcome = go(&sim, &tree, &[("work/old", BIN), ("keep", BIN)]);

        match (&outcome.results[0].status, op) {
            (Status::Skipped(Skip::Unreadable(Failure::Denied)), Op::Contents) => {}
            (Status::Failed(Failure::Denied), Op::Open | Op::State | Op::Recycle) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(outcome.rescan, [path("work/old")]);
        assert_eq!(binned(&sim), ["keep"]);
    }
}

#[test]
fn what_the_bin_does_not_take_is_set_aside_and_the_others_go() {
    type Limit = fn(&mut Disk);
    let cases: [(Limit, NoBin); 4] = [
        (|disk| disk.bin_disabled = true, NoBin::Disabled),
        (|disk| disk.max_item = 25, NoBin::TooLarge),
        (|disk| disk.quota = 25, NoBin::Full),
        // "work/old/deep/b" is the longest.
        (|disk| disk.path_limit = Some(14), NoBin::PathTooLong),
    ];
    for (limit, why) in cases {
        let sim = small();
        sim.change(limit);
        let tree = sim.scan();

        let outcome = go(&sim, &tree, &[("work/old", BIN), ("keep", BIN)]);

        let aside = &outcome.set_aside[0];
        assert_eq!(aside.why(), why);
        assert_eq!(aside.path(), [&b"root"[..], b"work", b"old"]);
        assert!(sim.disk.borrow().exists("work/old/deep/b"));
        assert!(outcome.rescan.is_empty());
        let bin_off = why == NoBin::Disabled;
        assert_eq!(letters(&outcome), if bin_off { "AA" } else { "AB" });
        assert_like_a_new_scan(&sim, tree, &outcome);
    }
}

#[test]
fn a_refusal_that_only_the_move_finds_sets_the_item_aside() {
    let sim = small();
    sim.at(Op::Recycle, 0, |disk| disk.bin_disabled = true);
    let tree = sim.scan();

    let outcome = go(&sim, &tree, &[("keep", BIN)]);

    assert_eq!(letters(&outcome), "A");
    assert!(sim.disk.borrow().exists("keep"));
}

#[test]
fn what_was_in_the_bin_before_is_not_touched() {
    let sim = small();
    sim.change(|disk| {
        let inode = disk.inode(Kind::File, 30);
        disk.bin.push(BinEntry {
            receipt: 77,
            path: "keep".to_owned(),
            inode,
            moved: Vec::new(),
        });
        disk.quota = 6;
    });
    let old = sim.disk.borrow().bin[0].clone();
    let tree = sim.scan();

    let outcome = go(&sim, &tree, &[("keep", BIN), ("work/note", BIN)]);

    assert_eq!(letters(&outcome), "AB");
    assert_eq!(sim.disk.borrow().bin[0], old);
}

fn zip_folder() -> Sim<'static> {
    Sim::new(|disk| {
        disk.dir("project");
        disk.file("project/code", 10);
        disk.dir("project/built");
        disk.file("project/built/out", 50);
        disk.file("keep", 7);
    })
}

#[test]
fn a_zip_the_bin_would_not_take_makes_no_archive_and_is_not_set_aside() {
    let sim = zip_folder();
    sim.change(|disk| disk.bin_disabled = true);
    let tree = sim.scan();
    let mut made = 0;
    let mut before = |_: &Item| {
        made += 1;
        Ok(Prepared { written: 3 })
    };
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let chosen = [("project", ZIP)];
    let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert!(matches!(
        skip(&outcome.results[0]),
        Skip::NoBin(NoBin::Disabled)
    ));
    assert_eq!((made, outcome.written), (0, 0));
    assert!(outcome.rescan.is_empty());
}

#[test]
fn a_zip_the_bin_refuses_after_all_keeps_the_original_and_reports_the_archive() {
    for op in [Op::BinAccepts, Op::Recycle] {
        let sim = zip_folder();
        // The second time it is asked, the first being the try.
        let nth = usize::from(op == Op::BinAccepts);
        sim.at(op, nth, |disk| disk.bin_disabled = true);
        let tree = sim.scan();
        let mut before = |_: &Item| Ok(Prepared { written: 3 });
        let mut ledger = Memory::default();
        let progress = Progress::default();

        let chosen = [("project", ZIP)];
        let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

        assert!(matches!(
            skip(&outcome.results[0]),
            Skip::NoBin(NoBin::Disabled)
        ));
        assert_eq!((outcome.results[0].written, outcome.written), (3, 3));
        assert!(sim.disk.borrow().exists("project/code"));
    }
}

#[test]
fn a_check_of_the_caller_that_fails_skips_the_item() {
    let sim = zip_folder();
    let tree = sim.scan();
    let mut before = |item: &Item| match item.action {
        Action::Zip { .. } => Err("not as archived".into()),
        _ => Ok(Prepared::default()),
    };
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let chosen = [("project", ZIP), ("keep", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "BS");
    let Skip::Refused(error) = skip(&outcome.results[1]) else {
        panic!();
    };
    assert_eq!(error.to_string(), "not as archived");
    assert!(outcome.rescan.is_empty());
    assert!(matches!(
        ledger.endings[1].1,
        Ending::Skipped(Skip::Refused(_))
    ));
}

#[test]
fn a_file_swapped_during_the_check_of_the_caller_is_caught() {
    let sim = small();
    let tree = sim.scan();
    let mut before = |_: &Item| {
        sim.change(|disk| disk.file("keep", 7));
        Ok(Prepared::default())
    };
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let chosen = [("keep", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert!(matches!(skip(&outcome.results[0]), Skip::Replaced));
    assert!(binned(&sim).is_empty());
}

#[test]
fn content_that_appears_while_the_archive_is_made_keeps_the_original() {
    let sim = zip_folder();
    let tree = sim.scan();
    let mut before = |_: &Item| {
        sim.change(|disk| disk.file("project/late", 1));
        Ok(Prepared { written: 3 })
    };
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let chosen = [("project", ZIP)];
    let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert!(matches!(skip(&outcome.results[0]), Skip::Unexpected));
    assert_eq!(outcome.written, 3);
    assert!(binned(&sim).is_empty());
}

#[test]
fn a_zip_comes_after_what_is_taken_out_of_it() {
    let sim = zip_folder();
    let tree = sim.scan();

    let outcome = go(&sim, &tree, &[("project", ZIP), ("project/built", BIN)]);

    assert_eq!(letters(&outcome), "BB");
    assert_eq!(binned(&sim), ["project/built", "project"]);
    assert_eq!(outcome.in_bin, 60);
    assert_like_a_new_scan(&sim, tree, &outcome);
}

#[test]
fn a_zip_waits_for_what_is_taken_out_of_it_to_be_gone() {
    let sim = zip_folder();
    let tree = sim.scan();
    sim.change(|disk| disk.get("project/built/out").in_use = true);
    let mut made = 0;
    let mut before = |item: &Item| {
        made += u32::from(item.action != Action::Recycle);
        Ok(Prepared::default())
    };
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let chosen = [("project", ZIP), ("project/built", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert!(matches!(skip(&outcome.results[1]), Skip::NotCleared));
    assert_eq!(made, 0);
    assert_eq!(ledger.intents.len(), 2);
    assert!(matches!(
        ledger.endings[1],
        (1, Ending::Skipped(Skip::NotCleared))
    ));
    assert!(binned(&sim).is_empty());
}

#[test]
fn something_back_where_it_was_taken_out_keeps_the_zipped_folder() {
    let sim = zip_folder();
    let tree = sim.scan();
    let mut before = |item: &Item| {
        if item.action != Action::Recycle {
            sim.change(|disk| disk.dir("project/built"));
        }
        Ok(Prepared { written: 0 })
    };
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let chosen = [("project", ZIP), ("project/built", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "BS");
    assert!(matches!(skip(&outcome.results[1]), Skip::Unexpected));
}

#[test]
fn cancelling_between_two_items_leaves_the_rest() {
    let progress = Progress::default();
    let sim = small();
    sim.at(Op::Recycle, 0, |_| progress.cancel());
    let tree = sim.scan();
    let mut ledger = Memory::default();

    let chosen = [("keep", BIN), ("work/note", BIN), ("work/old", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut no_check, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "BNN");
    assert!(matches!(outcome.stopped, Some(Stop::Cancelled)));
    assert_eq!(ledger.intents.len(), 1);
    assert_eq!(progress.items(), 1);
    assert_like_a_new_scan(&sim, tree, &outcome);
}

#[test]
fn cancelling_while_the_content_is_checked_leaves_the_folder() {
    let progress = Progress::default();
    let sim = small();
    sim.at(Op::Contents, 0, |_| progress.cancel());
    let tree = sim.scan();
    let mut ledger = Memory::default();

    let chosen = [("work/old", BIN), ("keep", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut no_check, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "SN");
    assert!(matches!(skip(&outcome.results[0]), Skip::Cancelled));
    assert!(matches!(outcome.stopped, Some(Stop::Cancelled)));
    assert!(binned(&sim).is_empty() && outcome.rescan.is_empty());
}

#[test]
fn an_intent_that_cannot_be_written_leaves_the_item_and_stops() {
    let sim = small();
    let tree = sim.scan();
    let mut ledger = Memory {
        broken_from: Some(2),
        ..Memory::default()
    };
    let progress = Progress::default();

    let chosen = [("keep", BIN), ("work/note", BIN), ("work/old", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut no_check, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "BNN");
    assert!(matches!(
        outcome.stopped,
        Some(Stop::Ledger {
            unrecorded: false,
            ..
        })
    ));
    assert_eq!(binned(&sim), ["keep"]);
}

#[test]
fn an_ending_that_cannot_be_written_stands_and_stops() {
    let sim = small();
    let tree = sim.scan();
    let mut ledger = Memory {
        broken_from: Some(1),
        ..Memory::default()
    };
    let progress = Progress::default();

    let chosen = [("keep", BIN), ("work/note", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut no_check, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "BN");
    assert!(matches!(
        outcome.stopped,
        Some(Stop::Ledger {
            unrecorded: true,
            ..
        })
    ));
    assert_like_a_new_scan(&sim, tree, &outcome);
}

#[test]
fn a_file_with_several_names_loses_only_those_taken() {
    let build = |disk: &mut Disk| {
        for folder in ["a", "b", "c"] {
            disk.dir(folder);
        }
        // The name with the sizes is the first by path: here "a/one".
        disk.file("a/one", 40);
        disk.name("a/one", "b/two");
        disk.name("a/one", "c/three");
        disk.file("b/pair", 9);
        disk.name("b/pair", "c/pair");
    };
    let cases: [(&[(&str, Choice)], u64); 5] = [
        (&[("a", BIN)], 0),
        (&[("c", BIN)], 0),
        (&[("a", BIN), ("b", BIN)], 0),
        (&[("b", BIN), ("c", BIN)], 9),
        (&[("a", BIN), ("b", BIN), ("c", BIN)], 49),
    ];
    for (chosen, freed) in cases {
        let sim = Sim::new(build);
        let tree = sim.scan();

        let outcome = go(&sim, &tree, chosen);

        assert_eq!(letters(&outcome), "B".repeat(chosen.len()));
        assert_eq!(outcome.in_bin, freed, "{chosen:?}");
        assert_like_a_new_scan(&sim, tree, &outcome);
    }
}

#[test]
fn a_further_name_is_checked_against_the_size_of_the_file() {
    let sim = Sim::new(|disk| {
        disk.dir("a");
        disk.dir("b");
        disk.file("a/one", 40);
        disk.name("a/one", "b/two");
    });
    let tree = sim.scan();

    assert_eq!(letters(&go(&sim, &tree, &[("b/two", BIN)])), "B");
    sim.change(|disk| disk.get("a/one").logical = 41);
    let outcome = go(&sim, &tree, &[("a", BIN)]);
    assert!(matches!(skip(&outcome.results[0]), Skip::ContentChanged));
}

/// Path, kind, size, date and inode of all the disk has.
pub(crate) fn snapshot(disk: &Disk) -> HashMap<String, (Kind, u64, i64, usize)> {
    let mut entries = HashMap::new();
    let mut paths = vec![String::new()];
    disk.below(0, |folder, name, inode| {
        let above = &paths[folder as usize];
        let separator = if above.is_empty() { "" } else { "/" };
        let path = format!("{above}{separator}{}", String::from_utf8_lossy(name));
        let node = &disk.inodes[inode];
        let entry = (node.kind, node.logical, node.modified, inode);
        entries.insert(path.clone(), entry);
        paths.push(path);
        ControlFlow::Continue(())
    });
    entries
}

pub(crate) fn pick(dice: &mut Dice, paths: &[String]) -> String {
    paths[dice.below(paths.len() as u32) as usize].clone()
}

pub(crate) fn paths(disk: &Disk) -> Vec<String> {
    let mut paths: Vec<String> = snapshot(disk).into_keys().collect();
    paths.sort();
    paths
}

fn folder_paths(disk: &Disk) -> Vec<String> {
    let all = snapshot(disk);
    let folders = all.iter().filter(|(_, entry)| entry.0 == Kind::Directory);
    let mut folders: Vec<String> = folders.map(|(path, _)| format!("{path}/")).collect();
    folders.push(String::new());
    folders.sort();
    folders
}

pub(crate) fn random_disk(dice: &mut Dice, disk: &mut Disk) {
    for number in 0..3 + dice.below(30) {
        let path = format!("{}n{number}", pick(dice, &folder_paths(disk)));
        match dice.below(10) {
            0..3 => disk.dir(&path),
            3 => disk.link(&path),
            4 => {
                let all = snapshot(disk);
                let mut files: Vec<&String> =
                    all.keys().filter(|p| all[*p].0 == Kind::File).collect();
                files.sort();
                match files.first() {
                    Some(&of) => disk.name(of, &path),
                    None => disk.file(&path, 1),
                }
            }
            _ => disk.file(&path, u64::from(dice.below(100))),
        }
    }
}

/// One change someone else could make.
pub(crate) fn random_change(seed: u64, disk: &mut Disk) {
    let dice = &mut Dice(seed);
    let all = paths(disk);
    if all.is_empty() {
        return;
    }
    let path = pick(dice, &all);
    let new = format!("{}late{seed}", pick(dice, &folder_paths(disk)));
    match dice.below(7) {
        0 => disk.file(&new, 1),
        1 => disk.get(&path).modified += 1,
        2 => disk.remove(&path),
        3 => disk.file(&path, 1),
        4 => disk.link(&path),
        5 => disk.get(&path).in_use = true,
        // Not into itself.
        _ if !new.starts_with(&format!("{path}/")) => disk.rename(&path, &new),
        _ => disk.dir(&new),
    }
}

#[test]
fn whatever_happens_only_what_was_planned_and_scanned_goes_to_the_bin() {
    for seed in 0..20_000 {
        let dice = &mut Dice(seed);
        let progress = Progress::default();
        let mut sim = Sim::new(|disk| random_disk(dice, disk));
        sim.invented = dice.below(2) == 0;
        let meddled = dice.below(2) == 0;
        let tree = sim.scan();
        let scanned = snapshot(&sim.disk.borrow());
        let all = paths(&sim.disk.borrow());

        if dice.below(3) == 0 {
            let quota = u64::from(dice.below(500));
            let limit = u64::from(dice.below(20));
            sim.change(|disk| {
                disk.quota = quota;
                disk.path_limit = Some(limit);
            });
        }
        let ops = [
            Op::Open,
            Op::State,
            Op::Contents,
            Op::BinAccepts,
            Op::Recycle,
        ];
        for _ in 0..dice.below(3) {
            let op = ops[dice.below(5) as usize];
            sim.fail(op, dice.below(5) as usize, Failure::Denied);
        }
        let old = BinEntry {
            receipt: 0,
            path: "old".to_owned(),
            inode: sim.disk.borrow_mut().inode(Kind::File, 0),
            moved: Vec::new(),
        };
        sim.disk.borrow_mut().bin.push(old.clone());
        if dice.below(5) == 0 {
            let op = ops[dice.below(5) as usize];
            sim.at(op, dice.below(5) as usize, |_| progress.cancel());
        }
        if meddled {
            // Never after the content check of an item: nothing could see it.
            for _ in 0..1 + dice.below(4) {
                let change = u64::from(dice.below(u32::MAX));
                let op = ops[dice.below(3) as usize];
                sim.at(op, dice.below(5) as usize, move |disk| {
                    random_change(change, disk);
                });
            }
            if dice.below(2) == 0 {
                let change = u64::from(dice.below(u32::MAX));
                sim.change(|disk| random_change(change, disk));
            }
        }

        let guard = Guard::new(&tree, &[]).unwrap();
        let chosen: Vec<Request> = (0..1 + dice.below(5))
            .filter(|_| !all.is_empty())
            .map(|_| Request {
                node: node(&tree, &pick(dice, &all)),
                choice: if dice.below(3) == 0 { ZIP } else { BIN },
            })
            .collect();
        let plan = Plan::new(&guard, &chosen);
        let mut before = |_: &Item| match Dice(seed).below(8) {
            0 => Err("no".into()),
            _ => Ok(Prepared { written: 1 }),
        };
        let mut ledger = Memory {
            broken_from: (dice.below(6) == 0).then(|| dice.below(8) as usize),
            ..Memory::default()
        };
        let outcome = run(&plan, &sim, &mut before, &mut ledger, &progress);

        let disk = sim.disk.borrow();
        assert_eq!(disk.bin[0], old, "seed {seed}");
        // What went is exactly what the outcome says, all of it planned.
        let path_of = |item: &Item| {
            let names = tree.path(item.node);
            String::from_utf8_lossy(&names[1..].join(&b'/')).into_owned()
        };
        let mut said: Vec<String> = plan
            .items()
            .iter()
            .zip(&outcome.results)
            .filter(|(_, done)| matches!(done.status, Status::InBin))
            .map(|(item, _)| path_of(item))
            .collect();
        let mut moved: Vec<String> = disk.bin[1..].iter().map(|b| b.path.clone()).collect();
        said.sort();
        moved.sort();
        assert_eq!(said, moved, "seed {seed}");

        for (path, now) in disk.bin[1..].iter().flat_map(|binned| &binned.moved) {
            let Some(&(kind, logical, modified, was)) = scanned.get(path) else {
                panic!("seed {seed}: {path} was never scanned");
            };
            assert_eq!(kind, now.kind, "seed {seed}: {path}");
            if kind == Kind::File {
                assert_eq!((logical, modified), (now.logical, now.modified));
            }
            if kind != Kind::Directory || !sim.invented {
                assert_eq!(100 + was as u64, now.file_id, "seed {seed}: {path}");
            }
        }
        drop(disk);

        if !meddled {
            let mut tree = tree;
            tree.apply(&outcome.changes);
            assert_eq!(describe(&tree), describe(&sim.scan()), "seed {seed}");
        }
    }
}

#[test]
fn an_entry_naming_what_is_not_a_listed_folder_is_not_approved() {
    let sim = small();
    let tree = sim.scan();
    let folder = node(&tree, "work/old");
    let mut linked = LinkedSizes::new();
    let top = scanned(&tree, folder, &mut linked);
    let expected = Expected::new(&tree, folder, &HashSet::new(), &mut linked).unwrap();
    let file = scanned(&tree, node(&tree, "work/old/a"), &mut linked);
    let entry = |folder| Entry {
        folder,
        name: b"a",
        state: file,
    };
    for wrong in [1, 7, u64::MAX] {
        let mut walk = Walk::new(&expected, &top);
        assert_eq!(walk.check(&entry(0), |_| true), Ok(()));
        assert_eq!(
            walk.check(&entry(wrong), |_| true),
            Err(Mismatch::Unexpected)
        );
    }
}

/// Large runs: each must take seconds, so nothing may grow with the square of
/// the number of entries, nor recurse over their depth.
pub(crate) fn large(build: impl FnOnce(&mut Disk)) -> Sim<'static> {
    let mut sim = Sim::new(build);
    sim.quiet = true;
    sim
}

#[test]
fn a_million_items_are_handled_in_linear_time() {
    let sim = large(|disk| {
        for number in 0..1_000_000 {
            disk.file(&number.to_string(), 1);
        }
    });
    let mut tree = sim.scan();
    let guard = Guard::new(&tree, &[]).unwrap();
    let chosen: Vec<Request> = tree
        .children(tree.root())
        .map(|node| Request { node, choice: BIN })
        .collect();
    let plan = Plan::new(&guard, &chosen);
    let mut ledger = Memory::default();

    let progress = Progress::default();
    let outcome = run(&plan, &sim, &mut no_check, &mut ledger, &progress);

    assert_eq!((outcome.in_bin, progress.items()), (1_000_000, 1_000_000));
    tree.apply(&outcome.changes);
    assert_eq!(tree.len(), 1);
}

#[test]
fn a_folder_with_a_million_entries_is_checked_in_linear_time() {
    // Half side by side, half as one chain, and every other file with a second
    // name.
    let sim = large(|disk| {
        disk.dir("all");
        disk.dir("all/wide");
        for number in 0..250_000 {
            let path = format!("all/wide/{number}");
            disk.file(&path, 1);
            disk.name(&path, &format!("all/wide/{number} again"));
        }
        let mut folder = disk.find("all").unwrap();
        for _ in 0..500_000 {
            let below = disk.inode(Kind::Directory, 0);
            disk.inodes[folder].children.insert(b"d".to_vec(), below);
            folder = below;
        }
    });
    let mut tree = sim.scan();

    let outcome = go(&sim, &tree, &[("all", BIN)]);

    assert_eq!(letters(&outcome), "B");
    assert_eq!(outcome.in_bin, 250_000);
    tree.apply(&outcome.changes);
    assert_eq!(tree.len(), 1);
}

#[test]
fn a_file_with_a_million_names_loses_some_in_linear_time() {
    let sim = large(|disk| {
        disk.dir("a");
        disk.dir("b");
        disk.file("a/0", 9);
        for number in 1..500_000 {
            disk.name("a/0", &format!("a/{number}"));
            disk.name("a/0", &format!("b/{number}"));
        }
    });
    let mut tree = sim.scan();

    let outcome = go(&sim, &tree, &[("a", BIN)]);

    assert_eq!((letters(&outcome).as_str(), outcome.in_bin), ("B", 0));
    tree.apply(&outcome.changes);
    assert_eq!(tree.totals(tree.root()).logical, 9);
}

#[test]
fn a_name_left_under_a_folder_the_scan_never_saw_stays_there() {
    let sim = Sim::new(|disk| {
        disk.dir("a");
        disk.file("a/one", 40);
    });
    let file = sim.disk.borrow().find("a/one").unwrap();
    // A further name, in a folder the scan never saw.
    let lost = |builder: &mut gigasift_core::tree::TreeBuilder| {
        builder.add(&Record {
            file_id: 100 + file as u64,
            links: &[Link {
                parent_id: 9,
                name: b"two",
            }],
            logical: 40,
            allocated: 40,
            modified: 1,
            flags: Flags::default(),
        });
    };
    let mut tree = sim.scan_with(lost);

    let outcome = go(&sim, &tree, &[("a", BIN)]);

    tree.apply(&outcome.changes);
    // The name under the unseen folder is now the only one.
    assert_eq!(describe(&tree), describe(&sim.scan_with(lost)));
}

#[test]
fn a_ledger_failure_is_not_overwritten_by_a_cancellation() {
    // The cancellation arrives during the item whose ending is lost.
    let progress = Progress::default();
    let sim = small();
    sim.at(Op::Recycle, 0, |_| progress.cancel());
    let tree = sim.scan();
    let mut ledger = Memory {
        broken_from: Some(1),
        ..Memory::default()
    };

    let chosen = [("keep", BIN), ("work/note", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut no_check, &mut ledger, &progress);

    assert!(matches!(
        outcome.stopped,
        Some(Stop::Ledger {
            unrecorded: true,
            ..
        })
    ));
}

#[test]
fn cancelling_during_the_check_of_the_caller_leaves_the_item() {
    for path_to in ["keep", "work/old/link"] {
        let sim = small();
        let tree = sim.scan();
        let progress = Progress::default();
        let mut before = |_: &Item| {
            progress.cancel();
            Ok(Prepared::default())
        };
        let mut ledger = Memory::default();

        let chosen = [(path_to, BIN)];
        let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

        assert!(matches!(skip(&outcome.results[0]), Skip::Cancelled));
        assert!(matches!(outcome.stopped, Some(Stop::Cancelled)));
        // Not even opened.
        assert!(sim.log.borrow().is_empty());
        assert!(outcome.rescan.is_empty());
    }
}

#[test]
fn cancelling_during_the_last_check_leaves_the_item() {
    for path_to in ["keep", "work/old/link"] {
        let progress = Progress::default();
        let sim = small();
        sim.at(Op::BinAccepts, 0, |_| progress.cancel());
        let tree = sim.scan();
        let mut ledger = Memory::default();

        let chosen = [(path_to, BIN)];
        let outcome = run_all(&sim, &tree, &chosen, &mut no_check, &mut ledger, &progress);

        assert!(matches!(skip(&outcome.results[0]), Skip::Cancelled));
        assert!(binned(&sim).is_empty());
    }
}

#[test]
fn what_is_only_in_the_cloud_now_is_a_change() {
    for (chosen, changed, content) in [
        ("keep", "keep", false),
        ("work/old", "work/old", false),
        ("work/old", "work/old/deep/b", true),
    ] {
        let sim = small();
        let tree = sim.scan();
        sim.change(|disk| disk.get(changed).cloud = true);

        let outcome = go(&sim, &tree, &[(chosen, BIN)]);

        match skip(&outcome.results[0]) {
            Skip::Changed => assert!(!content),
            Skip::ContentChanged => assert!(content),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn what_came_down_from_the_cloud_is_no_change_and_the_bin_hears_of_what_did_not() {
    let sim = small();
    sim.change(|disk| disk.get("work/old/deep/b").cloud = true);
    sim.change(|disk| disk.get("keep").cloud = true);
    let tree = sim.scan();
    sim.change(|disk| disk.get("keep").cloud = false);

    let outcome = go(&sim, &tree, &[("keep", BIN), ("work/old", BIN)]);

    // The simulated Bin takes nothing it would have to download.
    assert_eq!(letters(&outcome), "BA");
    let aside = &outcome.set_aside[0];
    assert_eq!(aside.why(), NoBin::CloudOnly);
    let asked = sim.asked.borrow();
    assert_eq!((asked[0].cloud, asked[1].cloud), (false, true));
}

#[test]
fn a_double_of_the_item_or_of_a_folder_around_it_skips_it() {
    for (double, chosen) in [("old", "work/old/a"), ("a", "work/old/a"), ("work", "keep")] {
        let sim = small();
        // A second entry of this name, beside the first.
        let beside = match double {
            "old" => "work",
            "a" => "work/old",
            _ => "",
        };
        let tree = sim.scan_with(|builder| {
            let folder = sim.disk.borrow().find(beside).unwrap();
            builder.add(&Record {
                file_id: 999,
                links: &[Link {
                    parent_id: 100 + folder as u64,
                    name: double.as_bytes(),
                }],
                logical: 0,
                allocated: 0,
                modified: 1,
                flags: Flags::DIRECTORY,
            });
        });

        let outcome = go(&sim, &tree, &[(chosen, BIN)]);

        // A double elsewhere in the tree does not matter.
        let wanted = if chosen == "keep" { "B" } else { "S" };
        assert_eq!(letters(&outcome), wanted, "{double}");
        if chosen != "keep" {
            assert!(matches!(skip(&outcome.results[0]), Skip::Ambiguous));
            assert_eq!(outcome.rescan, [path(chosen)]);
        }
    }
}

#[test]
fn an_unknown_date_counts_as_changed_where_the_id_does_not_tell() {
    for lasting in [true, false] {
        let mut sim = small();
        sim.no_lasting_ids = !lasting;
        sim.change(|disk| disk.get("keep").modified = i64::MIN);
        sim.change(|disk| disk.get("work/old/a").modified = i64::MIN);
        let tree = sim.scan();

        let outcome = go(&sim, &tree, &[("keep", BIN), ("work/old", BIN)]);

        assert_eq!(letters(&outcome), if lasting { "BB" } else { "SS" });
        if !lasting {
            assert!(matches!(skip(&outcome.results[0]), Skip::Changed));
            assert!(matches!(skip(&outcome.results[1]), Skip::ContentChanged));
        }
    }
}

#[test]
fn the_bin_is_asked_about_exactly_what_is_on_the_disk() {
    let sim = Sim::new(|disk| {
        disk.dir("top");
        disk.dir("top/one");
        disk.dir("top/one/two");
        disk.file("top/one/two/file", 30);
        disk.file("top/a", 4);
        disk.file("top/one/bb", 2);
        disk.name("top/a", "top/one/again");
        disk.file("lone", 8);
    });
    let tree = sim.scan();

    go(&sim, &tree, &[("top", BIN), ("lone", BIN)]);

    let size = |logical, entries, longest| Size {
        logical,
        entries,
        longest,
        cloud: false,
    };
    // "one/two/file" is the longest; each name of a file counts.
    assert_eq!(*sim.asked.borrow(), [size(40, 7, 12), size(8, 1, 0)]);
}

#[test]
fn a_file_split_between_items_counts_only_once_both_moved() {
    let sim = Sim::new(|disk| {
        disk.dir("a");
        disk.dir("b");
        disk.file("a/one", 40);
        disk.name("a/one", "b/two");
    });
    let tree = sim.scan();
    let second = node(&tree, "b");
    let mut before = |item: &Item| match item.node == second {
        true => Err("no".into()),
        false => Ok(Prepared::default()),
    };
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let chosen = [("a", BIN), ("b", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert_eq!((letters(&outcome).as_str(), outcome.in_bin), ("BS", 0));
    assert_like_a_new_scan(&sim, tree, &outcome);
}

#[test]
fn nothing_listed_after_a_problem_clears_it() {
    let mut sim = small();
    sim.ignores_break = true;
    let tree = sim.scan();
    // The first entry listed; those after it are as scanned.
    sim.change(|disk| disk.get("work/old/a").logical += 1);

    let outcome = go(&sim, &tree, &[("work/old", BIN)]);

    assert!(matches!(skip(&outcome.results[0]), Skip::ContentChanged));
    assert!(binned(&sim).is_empty());
}

#[test]
fn the_ledger_is_told_the_size_of_the_item_not_the_space_it_frees() {
    let sim = Sim::new(|disk| {
        disk.dir("a");
        disk.file("a/one", 40);
        disk.name("a/one", "outside");
    });
    let tree = sim.scan();
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let chosen = [("a", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut no_check, &mut ledger, &progress);

    assert_eq!(outcome.in_bin, 0);
    assert_eq!(ledger.intents, [("a".to_owned(), Action::Recycle, 40)]);
}

#[test]
fn every_item_that_may_differ_from_the_tree_is_to_be_read_again_and_no_other() {
    let cases: [fn(&mut Disk); 6] = [
        |disk| disk.remove("work/old"),
        |disk| disk.link("work/old"),
        |disk| disk.file("work/old/new", 1),
        |disk| disk.get("work/old/a").logical += 1,
        |disk| disk.get("work/old").cloud = true,
        |disk| disk.get("work/old/a").in_use = true,
    ];
    for change in cases {
        let sim = small();
        let tree = sim.scan();
        sim.change(change);

        let outcome = go(&sim, &tree, &[("work/old", BIN)]);

        assert_eq!(outcome.rescan, [path("work/old")], "{:?}", outcome.results);
    }
    // Refused, set aside and cancelled items are as the tree says.
    let sim = small();
    sim.change(|disk| disk.max_item = 1);
    let tree = sim.scan();
    let refused = node(&tree, "work/note");
    let mut before = |item: &Item| match item.node == refused {
        true => Err("no".into()),
        false => Ok(Prepared::default()),
    };
    let mut ledger = Memory::default();
    let progress = Progress::default();
    let chosen = [("keep", BIN), ("work/note", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut before, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "AS");
    assert!(outcome.rescan.is_empty());
}

#[test]
fn a_file_keeping_names_is_set_with_what_it_had() {
    let hidden = Flags::HIDDEN | Flags::COMPRESSED;
    let sim = Sim::new(|disk| {
        disk.dir("a");
        disk.dir("b");
        disk.file("a/one", 40);
        disk.name("a/one", "b/two");
        let file = disk.get("a/one");
        file.modified = 1234;
        file.flags = hidden;
    });
    let file = sim.disk.borrow().find("a/one").unwrap() as u64 + 100;
    let folder = sim.disk.borrow().find("b").unwrap() as u64 + 100;
    // A further name, in a folder the scan never saw.
    let tree = sim.scan_with(|builder| {
        builder.add(&Record {
            file_id: file,
            links: &[Link {
                parent_id: 9,
                name: b"lost",
            }],
            logical: 40,
            allocated: 40,
            modified: 1234,
            flags: hidden,
        });
    });

    let outcome = go(&sim, &tree, &[("a", BIN)]);

    let link = |parent_id, name: &[u8]| OwnedLink {
        parent_id,
        name: name.to_vec(),
    };
    let set = Change::Set(OwnedRecord {
        file_id: file,
        // "<orphans>" comes before "b".
        links: vec![link(9, b"lost"), link(folder, b"two")],
        logical: 40,
        allocated: 40,
        modified: 1234,
        flags: hidden,
    });
    assert!(outcome.changes.contains(&set), "{:?}", outcome.changes);
}

#[test]
fn the_size_keeps_the_longest_path_and_what_folders_weigh_themselves() {
    let sim = Sim::new(|disk| {
        disk.dir("top");
        // Listed before the shorter one.
        disk.file("top/a long name", 4);
        disk.dir("top/b");
        disk.get("top").logical = 100;
        disk.get("top/b").logical = 10;
    });
    let tree = sim.scan();

    go(&sim, &tree, &[("top", BIN)]);

    let size = Size {
        logical: 114,
        entries: 3,
        longest: 11,
        cloud: false,
    };
    assert_eq!(*sim.asked.borrow(), [size]);
}

#[test]
fn an_item_itself_in_the_cloud_is_told_to_the_bin() {
    for path_to in ["keep", "work/old"] {
        let sim = small();
        sim.change(|disk| disk.get(path_to).cloud = true);
        let tree = sim.scan();

        let outcome = go(&sim, &tree, &[(path_to, BIN)]);

        assert_eq!(letters(&outcome), "A", "{path_to}");
        assert!(sim.asked.borrow()[0].cloud);
    }
}

#[test]
fn a_cancelled_item_whose_ending_is_lost_reports_the_ledger() {
    let progress = Progress::default();
    let sim = small();
    sim.at(Op::Open, 0, |_| progress.cancel());
    let tree = sim.scan();
    let mut ledger = Memory {
        broken_from: Some(1),
        ..Memory::default()
    };

    let chosen = [("work/old", BIN)];
    let outcome = run_all(&sim, &tree, &chosen, &mut no_check, &mut ledger, &progress);

    assert!(matches!(skip(&outcome.results[0]), Skip::Cancelled));
    assert!(matches!(outcome.stopped, Some(Stop::Ledger { .. })));
}

#[test]
fn whichever_of_two_twins_is_chosen_it_is_ambiguous() {
    for chosen in [0, 1] {
        let sim = small();
        let tree = sim.scan_with(|builder| {
            builder.add(&Record {
                file_id: 999,
                links: &[Link {
                    parent_id: 100,
                    name: b"keep",
                }],
                logical: 7,
                allocated: 7,
                modified: 1,
                flags: Flags::default(),
            });
        });
        let twins = tree.children(tree.root());
        let twin = twins.filter(|&n| tree.name(n) == b"keep").nth(chosen);
        let guard = Guard::new(&tree, &[]).unwrap();
        let request = Request {
            node: twin.unwrap(),
            choice: BIN,
        };
        let plan = Plan::new(&guard, &[request]);
        let mut ledger = Memory::default();

        let progress = Progress::default();
        let outcome = run(&plan, &sim, &mut no_check, &mut ledger, &progress);

        assert!(matches!(skip(&outcome.results[0]), Skip::Ambiguous));
    }
}

#[test]
fn entries_without_a_position_make_nothing_ambiguous() {
    let sim = Sim::new(|disk| {
        // A real folder with the name of the node that holds the lost ones.
        disk.dir("<orphans>");
        disk.file("<orphans>/real", 1);
    });
    let tree = sim.scan_with(|builder| {
        for file_id in [998, 999] {
            builder.add(&Record {
                file_id,
                links: &[Link {
                    parent_id: 9,
                    name: b"lost",
                }],
                logical: 1,
                allocated: 1,
                modified: 1,
                flags: Flags::default(),
            });
        }
    });
    let real = tree.children(tree.root());
    let real = real
        .filter(|&n| Some(n) != tree.orphans())
        .find(|&n| tree.name(n) == b"<orphans>");
    let file = tree.children(real.unwrap()).next().unwrap();
    let guard = Guard::new(&tree, &[]).unwrap();
    let request = Request {
        node: file,
        choice: BIN,
    };
    let plan = Plan::new(&guard, &[request]);
    let mut ledger = Memory::default();

    let progress = Progress::default();
    let outcome = run(&plan, &sim, &mut no_check, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "B");
}
