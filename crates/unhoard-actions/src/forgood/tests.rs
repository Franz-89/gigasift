use std::error::Error;

use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::scan::Progress;
use unhoard_core::tree::Tree;

use super::*;
use crate::guard::{Place, PlaceKind, Refusal};
use crate::plan::Reason;
use crate::platform::NoBin;
use crate::run::tests::*;
use crate::run::{Ending, Prepared, run};
use crate::testing::Dice;
use crate::testing::sim::{BinEntry, Disk, Op, Sim};

type Meddle = fn(&mut Disk);

fn owned(tree: &Tree, chosen: &[&str]) -> Vec<Request> {
    let chosen: Vec<_> = chosen.iter().map(|&path| (path, BIN)).collect();
    requests(tree, &chosen)
}

fn run_on(sim: &Sim<'_>, tree: &Tree, chosen: &[Request]) -> Outcome<u64> {
    let guard = Guard::new(tree, &[]).unwrap();
    let plan = Plan::new(&guard, chosen);
    let mut ledger = Memory::default();
    let progress = Progress::default();
    run(&plan, sim, &mut no_check, &mut ledger, &progress)
}

/// What a run with no Bin sets aside.
fn set_aside(sim: &Sim<'_>, tree: &Tree, chosen: &[&str]) -> Vec<SetAside> {
    sim.change(|disk| disk.bin_disabled = true);
    let outcome = run_on(sim, tree, &owned(tree, chosen));
    sim.change(|disk| disk.bin_disabled = false);
    assert_eq!(outcome.set_aside.len(), chosen.len());
    sim.log.borrow_mut().clear();
    outcome.set_aside
}

fn to_bin(sim: &Sim<'_>, tree: &Tree, chosen: &[&str]) -> Binned<u64> {
    let outcome = run_on(sim, tree, &owned(tree, chosen));
    assert_eq!(outcome.bin.items().len(), chosen.len());
    sim.log.borrow_mut().clear();
    outcome.bin
}

fn review<'t>(sim: &Sim<'_>, tree: &'t Tree, items: &[SetAside]) -> FinalPlan<'t> {
    let guard = Guard::new(tree, &[]).unwrap();
    review_set_aside(&guard, items, sim)
}

fn yes() -> Irrevocable {
    Irrevocable::confirmed_by_user()
}

/// The user confirms what the plan shows, and it is carried out.
fn delete_with(
    sim: &Sim<'_>,
    plan: FinalPlan<'_>,
    ledger: &mut Memory,
    progress: &Progress,
) -> Outcome<u64> {
    let tree = plan.plan.tree();
    sim.confirm(tree, plan.items().iter().map(|item| item.node));
    delete_for_good(plan, yes(), sim, &mut no_check, ledger, progress)
}

fn delete(sim: &Sim<'_>, plan: FinalPlan<'_>) -> Outcome<u64> {
    delete_with(sim, plan, &mut Memory::default(), &Progress::default())
}

fn fine(_: &InBin<u64>) -> Result<(), Box<dyn Error + Send + Sync>> {
    Ok(())
}

fn free_with(
    sim: &Sim<'_>,
    bin: Binned<u64>,
    ledger: &mut Memory,
    progress: &Progress,
) -> Freed<u64> {
    sim.confirm_binned(&bin);
    free_now(bin, yes(), sim, &mut fine, ledger, progress)
}

fn free(sim: &Sim<'_>, bin: Binned<u64>) -> Freed<u64> {
    free_with(sim, bin, &mut Memory::default(), &Progress::default())
}

/// One letter for each: deleted, deleted in part, skipped, failed, not reached.
fn freed_letters(freed: &Freed<u64>) -> String {
    let letter = |freeing: &Freeing| match freeing.status {
        Status::Deleted => 'D',
        Status::Partial { .. } => 'P',
        Status::Skipped(_) => 'S',
        Status::Failed(_) => 'F',
        Status::NotReached => 'N',
        Status::InBin | Status::SetAside(_) => '?',
    };
    freed.results.iter().map(letter).collect()
}

fn why_skipped(status: &Status) -> &Skip {
    match status {
        Status::Skipped(skip) => skip,
        other => panic!("not skipped: {other:?}"),
    }
}

/// The paths now in the Bin.
fn in_bin(sim: &Sim<'_>) -> Vec<String> {
    let disk = sim.disk.borrow();
    disk.bin.iter().map(|entry| entry.path.clone()).collect()
}

fn exists(sim: &Sim<'_>, path: &str) -> bool {
    sim.disk.borrow().exists(path)
}

/// The inode of the only entry of the Bin.
fn binned_inode(disk: &Disk) -> usize {
    disk.bin[0].inode
}

fn below(disk: &Disk, top: usize, names: &[&str]) -> usize {
    names
        .iter()
        .fold(top, |at, name| disk.inodes[at].children[name.as_bytes()])
}

fn add_below(disk: &mut Disk, folder: usize, name: &str, kind: Kind) {
    let inode = disk.inode(kind, 1);
    disk.inodes[folder].children.insert(name.into(), inode);
}

#[test]
fn what_was_set_aside_and_confirmed_is_deleted_for_good_and_nothing_else() {
    let sim = small();
    let mut tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old", "work/note"]);

    let plan = review(&sim, &tree, &aside);
    assert_eq!(plan.space(), 35);
    assert!(plan.lost().is_empty() && plan.refused().is_empty());
    assert!(
        plan.items()
            .iter()
            .all(|item| item.action == Action::DeleteForGood)
    );
    let mut ledger = Memory::default();
    let progress = Progress::default();
    let outcome = delete_with(&sim, plan, &mut ledger, &progress);

    assert_eq!(letters(&outcome), "DD");
    assert_eq!((outcome.freed, outcome.in_bin), (35, 0));
    assert!(outcome.bin.items().is_empty() && outcome.set_aside.is_empty());
    assert!(outcome.rescan.is_empty() && outcome.stopped.is_none());
    assert_eq!(ledger.intents[1].1, Action::DeleteForGood);
    assert!(matches!(
        ledger.endings[..],
        [(0, Ending::Deleted), (1, Ending::Deleted)]
    ));
    assert_eq!((progress.items(), progress.bytes_done()), (2, 35));
    assert!(exists(&sim, "keep") && exists(&sim, "work"));
    assert!(!exists(&sim, "work/old") && in_bin(&sim).is_empty());
    tree.apply(&outcome.changes);
    assert_eq!(describe(&tree), describe(&sim.scan()));
}

#[test]
fn a_zip_whose_original_stays_is_never_set_aside() {
    let sim = small();
    sim.change(|disk| {
        disk.remove("work/old/link");
        disk.bin_disabled = true;
    });
    let tree = sim.scan();

    let outcome = run_on(&sim, &tree, &requests(&tree, &[("work/old", ZIP)]));

    assert!(matches!(
        why_skipped(&outcome.results[0].status),
        Skip::NoBin(NoBin::Disabled)
    ));
    assert!(outcome.set_aside.is_empty());
}

#[test]
fn the_item_is_checked_and_deleted_with_nothing_between_and_no_question_to_the_bin() {
    let sim = small();
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old/deep"]);
    let plan = review(&sim, &tree, &aside);
    sim.confirm(&tree, plan.items().iter().map(|item| item.node));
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
    delete_for_good(plan, yes(), &sim, &mut before, &mut ledger, &progress);

    assert_eq!(
        *sim.log.borrow(),
        [
            "intend",
            "before",
            "open 1 work/old/deep",
            "state 1",
            "contents 1",
            "delete 1",
            "approve work/old/deep/b",
            "settle",
        ]
    );
}

#[test]
fn a_tree_scanned_again_still_finds_what_was_set_aside() {
    let mut sim = small();
    sim.invented = true;
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old", "keep"]);
    sim.change(|disk| {
        disk.dir("new");
        disk.file("work/old/later", 3);
    });
    // New ids for the folders, and new content that the user now sees.
    let again = sim.scan();

    let plan = review(&sim, &again, &aside);

    assert!(plan.lost().is_empty());
    assert_eq!(plan.space(), 40);
    assert_eq!(letters(&delete(&sim, plan)), "DD");
}

#[test]
fn an_updated_tree_still_finds_what_was_set_aside() {
    let sim = small();
    let mut tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old", "keep"]);
    let outcome = run_on(&sim, &tree, &owned(&tree, &["work/note"]));
    tree.apply(&outcome.changes);

    let plan = review(&sim, &tree, &aside);

    assert!(plan.lost().is_empty());
    assert_eq!(letters(&delete(&sim, plan)), "DD");
    assert_eq!(in_bin(&sim), ["work/note"]);
}

#[test]
fn what_is_gone_or_changed_in_the_tree_is_listed_apart() {
    let changes: [(Meddle, &str, Loss); 5] = [
        (|disk| disk.remove("keep"), "keep", Loss::NotFound),
        (|disk| disk.file("keep", 7), "keep", Loss::Changed),
        (|disk| disk.get("keep").modified = 9, "keep", Loss::Changed),
        (|disk| disk.dir("work/old"), "work/old", Loss::Changed),
        (|disk| disk.link("work/old"), "work/old", Loss::Changed),
    ];
    for (change, chosen, why) in changes {
        let sim = small();
        let tree = sim.scan();
        let aside = set_aside(&sim, &tree, &[chosen]);
        sim.change(change);
        let again = sim.scan();

        let plan = review(&sim, &again, &aside);

        assert!(plan.items().is_empty());
        let lost = Lost {
            path: path(chosen),
            why,
        };
        assert_eq!(plan.lost(), [lost]);
    }
}

#[test]
fn two_entries_with_one_name_on_the_way_are_not_found() {
    let sim = small();
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old"]);
    let twin = sim.scan_with(|builder| {
        builder.add(&Record {
            file_id: 9_999,
            links: &[Link {
                parent_id: 100,
                name: b"work",
            }],
            logical: 0,
            allocated: 0,
            modified: 0,
            flags: Flags::DIRECTORY,
        });
    });

    let plan = review(&sim, &twin, &aside);

    assert!(plan.items().is_empty());
    assert_eq!(plan.lost()[0].why, Loss::NotFound);
}

#[test]
fn a_place_protected_meanwhile_is_refused() {
    let sim = small();
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old", "keep"]);
    let place = Place {
        node: node(&tree, "work/old/deep"),
        kind: PlaceKind::Locked,
    };
    let guard = Guard::new(&tree, &[place]).unwrap();

    let plan = review_set_aside(&guard, &aside, &sim);

    assert_eq!(
        plan.refused()[0].reason,
        Reason::Guard(Refusal::Holds(place))
    );
    assert_eq!(letters(&delete(&sim, plan)), "D");
    assert!(exists(&sim, "work/old/a"));
}

#[test]
fn an_item_now_inside_another_is_shown_as_included() {
    let sim = small();
    let tree = sim.scan();
    let mut aside = set_aside(&sim, &tree, &["work/old/deep"]);
    aside.extend(set_aside(&sim, &tree, &["work/old"]));

    let plan = review(&sim, &tree, &aside);

    assert_eq!(plan.items().len(), 1);
    assert_eq!(plan.included()[0].item, 0);
}

#[test]
fn what_appears_in_a_folder_after_the_review_keeps_it() {
    let sim = small();
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old"]);
    let plan = review(&sim, &tree, &aside);
    sim.change(|disk| disk.file("work/old/deep/new", 1));

    let outcome = delete(&sim, plan);

    assert!(matches!(
        why_skipped(&outcome.results[0].status),
        Skip::Unexpected
    ));
    assert!(exists(&sim, "work/old/a"));
}

#[test]
fn what_appears_between_the_check_and_the_deletion_stays_with_its_folders() {
    let sim = small();
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old"]);
    sim.at(Op::Delete, 0, |disk| disk.file("work/old/deep/new", 1));
    let mut ledger = Memory::default();

    let plan = review(&sim, &tree, &aside);
    let outcome = delete_with(&sim, plan, &mut ledger, &Progress::default());

    // The new file, its two folders and the item.
    assert_eq!(letters(&outcome), "P");
    assert!(matches!(ledger.endings[0].1, Ending::Partial { left: 3 }));
    assert!(exists(&sim, "work/old/deep/new"));
    assert!(!exists(&sim, "work/old/a") && !exists(&sim, "work/old/deep/b"));
    assert_eq!(outcome.freed, 0);
    assert!(outcome.changes.is_empty());
    assert_eq!(outcome.rescan, [path("work/old")]);
}

#[test]
fn a_file_written_to_right_before_its_deletion_is_left_to_the_system_to_keep() {
    let sim = small();
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["keep"]);
    sim.at(Op::Delete, 0, |disk| disk.get("keep").modified += 1);

    let outcome = delete(&sim, review(&sim, &tree, &aside));

    assert_eq!(letters(&outcome), "F");
    assert!(exists(&sim, "keep"));
}

#[test]
fn an_entry_changed_or_replaced_at_the_moment_of_its_deletion_stays() {
    let changes: [fn(&mut Disk); 4] = [
        |disk| disk.get("work/old/deep/b").modified += 1,
        |disk| disk.file("work/old/deep/b", 20),
        |disk| disk.dir("work/old/deep/b"),
        |disk| disk.link("work/old/deep/b"),
    ];
    for change in changes {
        let sim = small();
        let tree = sim.scan();
        let aside = set_aside(&sim, &tree, &["work/old"]);
        // a, deep and link come first.
        sim.at(Op::Approve, 2, change);

        let outcome = delete(&sim, review(&sim, &tree, &aside));

        assert_eq!(letters(&outcome), "P");
        assert!(exists(&sim, "work/old/deep/b"));
        assert!(!exists(&sim, "work/old/a"));
    }
}

#[test]
fn a_folder_replaced_during_the_deletion_is_left_with_all_it_holds() {
    let sim = small();
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old"]);
    sim.at(Op::Approve, 1, |disk| {
        disk.dir("work/old/deep");
        disk.file("work/old/deep/b", 20);
    });

    let outcome = delete(&sim, review(&sim, &tree, &aside));

    assert_eq!(letters(&outcome), "P");
    assert!(exists(&sim, "work/old/deep/b"));
}

#[test]
fn a_file_in_use_is_not_forced_and_the_others_go() {
    let sim = small();
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["work/old", "work/note", "keep"]);
    sim.change(|disk| {
        disk.get("work/old/a").in_use = true;
        disk.get("keep").in_use = true;
    });

    let outcome = delete(&sim, review(&sim, &tree, &aside));

    assert_eq!(letters(&outcome), "PDF");
    assert!(exists(&sim, "work/old/a") && exists(&sim, "keep"));
    assert_eq!(outcome.freed, 5);
    assert_eq!(outcome.rescan, [path("work/old"), path("keep")]);
}

#[test]
fn a_failing_call_stops_one_deletion_only() {
    for op in [Op::Open, Op::State, Op::Contents, Op::Delete] {
        let mut sim = small();
        let tree = sim.scan();
        let aside = set_aside(&sim, &tree, &["work/old", "keep"]);
        // The run that set them aside opened and listed once already.
        let nth = match op {
            Op::Open | Op::State => 2,
            Op::Contents => 1,
            _ => 0,
        };
        sim.fail(op, nth, Failure::Denied);

        let outcome = delete(&sim, review(&sim, &tree, &aside));

        assert!(exists(&sim, "work/old/a"), "{op:?}");
        assert_ne!(letters(&outcome).as_bytes()[0], b'D', "{op:?}");
        assert_eq!(&letters(&outcome)[1..], "D", "{op:?}");
    }
}

#[test]
fn the_check_of_the_caller_can_refuse_a_deletion() {
    let sim = small();
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["keep"]);
    let plan = review(&sim, &tree, &aside);
    let mut before = |_: &Item| Err("the copy to keep is gone".into());
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let outcome = delete_for_good(plan, yes(), &sim, &mut before, &mut ledger, &progress);

    assert!(matches!(
        why_skipped(&outcome.results[0].status),
        Skip::Refused(_)
    ));
    assert!(exists(&sim, "keep"));
}

#[test]
fn cancelling_leaves_what_was_not_yet_deleted() {
    for op in [Op::State, Op::Contents] {
        let progress = Progress::default();
        let sim = small();
        let tree = sim.scan();
        let aside = set_aside(&sim, &tree, &["work/old", "keep"]);
        let nth = if op == Op::State { 2 } else { 1 };
        sim.at(op, nth, |_| progress.cancel());

        let plan = review(&sim, &tree, &aside);
        let outcome = delete_with(&sim, plan, &mut Memory::default(), &progress);

        assert_eq!(letters(&outcome), "SN", "{op:?}");
        assert!(matches!(outcome.stopped, Some(Stop::Cancelled)));
        assert!(exists(&sim, "work/old/a") && exists(&sim, "keep"));
    }
}

#[test]
fn a_ledger_that_fails_stops_the_deletion() {
    for broken_from in 0..4 {
        let sim = small();
        let tree = sim.scan();
        let aside = set_aside(&sim, &tree, &["work/old", "keep"]);
        let mut ledger = Memory {
            broken_from: Some(broken_from),
            ..Memory::default()
        };

        let plan = review(&sim, &tree, &aside);
        let outcome = delete_with(&sim, plan, &mut ledger, &Progress::default());

        let expected = ["NN", "DN", "DN", "DD"][broken_from];
        assert_eq!(letters(&outcome), expected, "{broken_from}");
        assert!(matches!(outcome.stopped, Some(Stop::Ledger { .. })));
        assert_eq!(exists(&sim, "keep"), broken_from < 3);
    }
}

#[test]
fn free_now_deletes_what_the_operation_put_in_the_bin_and_nothing_that_was_there() {
    let sim = small();
    let old = sim.disk.borrow_mut().inode(Kind::File, 3);
    let old = BinEntry {
        receipt: u64::MAX,
        path: "keep".to_owned(),
        inode: old,
        moved: Vec::new(),
    };
    sim.disk.borrow_mut().bin.push(old.clone());
    let tree = sim.scan();
    let bin = to_bin(&sim, &tree, &["work/old", "keep"]);
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let freed = free_with(&sim, bin, &mut ledger, &progress);

    assert_eq!(freed_letters(&freed), "DD");
    assert_eq!(freed.freed, 37);
    assert_eq!(freed.results[0].path, path("work/old"));
    assert!(freed.bin.items().is_empty() && freed.stopped.is_none());
    assert_eq!(sim.disk.borrow().bin, [old]);
    assert_eq!(
        ledger.intents[1],
        ("keep".to_owned(), Action::DeleteForGood, 7)
    );
    assert_eq!((progress.items(), progress.bytes_done()), (2, 37));
}

#[test]
fn what_the_user_restored_or_someone_deleted_is_left_alone() {
    let changes: [fn(&mut Disk); 3] = [
        // Restored.
        |disk| {
            let entry = disk.bin.remove(0);
            disk.place("keep", entry.inode);
        },
        // Deleted again by someone else.
        |disk| {
            let entry = disk.bin.remove(0);
            disk.limbo.push(entry.inode);
        },
        // Restored, then moved to the Bin anew: another entry for one place.
        |disk| disk.bin[0].receipt += 100,
    ];
    for change in changes {
        let sim = small();
        let tree = sim.scan();
        let bin = to_bin(&sim, &tree, &["keep"]);
        sim.change(change);

        let freed = free(&sim, bin);

        let status = &freed.results[0].status;
        assert!(matches!(why_skipped(status), Skip::Missing));
        assert!(freed.bin.items().is_empty());
        assert_eq!(freed.freed, 0);
    }
}

#[test]
fn an_item_no_longer_as_it_was_moved_stays_in_the_bin() {
    let file_changes: [fn(&mut Disk); 3] = [
        |disk| {
            let at = binned_inode(disk);
            disk.inodes[at].logical += 1;
        },
        |disk| {
            let at = binned_inode(disk);
            disk.inodes[at].modified += 1;
        },
        |disk| {
            let other = disk.inode(Kind::File, 7);
            let kept = std::mem::replace(&mut disk.bin[0].inode, other);
            disk.limbo.push(kept);
        },
    ];
    for change in file_changes {
        let sim = small();
        let tree = sim.scan();
        let bin = to_bin(&sim, &tree, &["keep"]);
        sim.change(change);

        let freed = free(&sim, bin);

        let status = &freed.results[0].status;
        assert!(matches!(why_skipped(status), Skip::Changed));
        assert_eq!(freed.bin.items().len(), 1);
        assert_eq!(in_bin(&sim), ["keep"]);
    }

    let folder_changes: [fn(&mut Disk); 5] = [
        |disk| {
            let deep = below(disk, binned_inode(disk), &["deep"]);
            add_below(disk, deep, "new", Kind::File);
        },
        |disk| {
            let file = below(disk, binned_inode(disk), &["deep", "b"]);
            disk.inodes[file].modified += 1;
        },
        |disk| {
            let deep = below(disk, binned_inode(disk), &["deep"]);
            let gone = disk.inodes[deep].children.remove(&b"b"[..]);
            disk.limbo.extend(gone);
        },
        |disk| {
            let deep = below(disk, binned_inode(disk), &["deep"]);
            let new = disk.inode(Kind::File, 20);
            let old = disk.inodes[deep].children.insert(b"b".to_vec(), new);
            disk.limbo.extend(old);
        },
        // The same file under another name.
        |disk| {
            let top = binned_inode(disk);
            let file = disk.inodes[top].children.remove(&b"a"[..]);
            disk.inodes[top]
                .children
                .insert(b"A".to_vec(), file.unwrap());
        },
    ];
    for (number, change) in folder_changes.into_iter().enumerate() {
        let sim = small();
        let tree = sim.scan();
        let bin = to_bin(&sim, &tree, &["work/old"]);
        sim.change(change);

        let freed = free(&sim, bin);

        let status = &freed.results[0].status;
        assert!(
            matches!(why_skipped(status), Skip::ContentChanged),
            "{number}"
        );
        assert!(sim.disk.borrow().deleted.is_empty());
    }
}

#[test]
fn an_item_without_a_receipt_stays_in_the_bin() {
    let mut sim = small();
    sim.no_receipts = true;
    let tree = sim.scan();
    let bin = to_bin(&sim, &tree, &["keep"]);

    let freed = free(&sim, bin);

    let status = &freed.results[0].status;
    assert!(matches!(why_skipped(status), Skip::NoReceipt));
    assert_eq!(freed.bin.items().len(), 1);
    assert_eq!(*sim.log.borrow(), Vec::<String>::new());
}

#[test]
fn the_caller_is_asked_before_the_item_of_the_bin_is_opened() {
    let sim = small();
    let tree = sim.scan();
    let bin = to_bin(&sim, &tree, &["keep", "work/note"]);
    sim.confirm_binned(&bin);
    let log = sim.log.clone();
    let mut check = |item: &InBin<u64>| {
        log.borrow_mut().push("check".to_owned());
        assert_eq!(item.action(), Action::Recycle);
        match item.path() == path("keep") {
            true => Err("the archive is gone".into()),
            false => Ok(()),
        }
    };
    let mut ledger = Memory {
        log: sim.log.clone(),
        ..Memory::default()
    };
    let progress = Progress::default();

    let freed = free_now(bin, yes(), &sim, &mut check, &mut ledger, &progress);

    assert_eq!(freed_letters(&freed), "SD");
    assert_eq!(
        *sim.log.borrow(),
        [
            "intend",
            "check",
            "settle",
            "intend",
            "check",
            "open_recycled 2 1",
            "state 2",
            "delete 2",
            "settle",
        ]
    );
    assert_eq!(in_bin(&sim), ["keep"]);
}

#[test]
fn what_appears_in_a_folder_of_the_bin_during_the_deletion_stays() {
    let sim = small();
    let tree = sim.scan();
    let bin = to_bin(&sim, &tree, &["work/old"]);
    sim.at(Op::Delete, 0, |disk| {
        let deep = below(disk, binned_inode(disk), &["deep"]);
        add_below(disk, deep, "new", Kind::File);
    });

    let freed = free(&sim, bin);

    assert_eq!(freed_letters(&freed), "P");
    assert_eq!(freed.freed, 0);
    assert_eq!(freed.bin.items().len(), 1);
    let disk = sim.disk.borrow();
    below(&disk, binned_inode(&disk), &["deep", "new"]);
}

#[test]
fn an_entry_of_the_bin_changed_at_the_moment_of_its_deletion_stays() {
    let sim = small();
    let tree = sim.scan();
    let bin = to_bin(&sim, &tree, &["work/old"]);
    sim.at(Op::Approve, 2, |disk| {
        let file = below(disk, binned_inode(disk), &["deep", "b"]);
        disk.inodes[file].modified += 1;
    });

    let freed = free(&sim, bin);

    assert_eq!(freed_letters(&freed), "P");
    let disk = sim.disk.borrow();
    below(&disk, binned_inode(&disk), &["deep", "b"]);
}

#[test]
fn a_failing_call_keeps_one_item_in_the_bin_to_be_tried_again() {
    for op in [Op::OpenRecycled, Op::State, Op::Contents, Op::Delete] {
        let mut sim = small();
        let tree = sim.scan();
        // The run lists the folder once and reads each state once.
        let nth = match op {
            Op::State => 2,
            Op::Contents => 1,
            _ => 0,
        };
        sim.fail(op, nth, Failure::Denied);
        let bin = to_bin(&sim, &tree, &["work/old", "keep"]);

        let freed = free(&sim, bin);

        assert_eq!(&freed_letters(&freed)[1..], "D", "{op:?}");
        assert_ne!(&freed_letters(&freed)[..1], "D", "{op:?}");
        let again = free(&sim, freed.bin);
        assert_eq!(freed_letters(&again), "D", "{op:?}");
        assert!(in_bin(&sim).is_empty());
    }
}

#[test]
fn cancelling_and_a_failing_ledger_stop_free_now() {
    for op in [Op::OpenRecycled, Op::State, Op::Contents] {
        let progress = Progress::default();
        let sim = small();
        let tree = sim.scan();
        let bin = to_bin(&sim, &tree, &["work/old", "keep"]);
        let nth = match op {
            Op::State => 2,
            Op::Contents => 1,
            _ => 0,
        };
        sim.at(op, nth, |_| progress.cancel());

        let freed = free_with(&sim, bin, &mut Memory::default(), &progress);

        assert_eq!(freed_letters(&freed), "SN", "{op:?}");
        assert!(matches!(freed.stopped, Some(Stop::Cancelled)));
        assert_eq!(freed.bin.items().len(), 2);
    }
    for broken_from in 0..3 {
        let sim = small();
        let tree = sim.scan();
        let bin = to_bin(&sim, &tree, &["work/old", "keep"]);
        let mut ledger = Memory {
            broken_from: Some(broken_from),
            ..Memory::default()
        };

        let freed = free_with(&sim, bin, &mut ledger, &Progress::default());

        let expected = ["NN", "DN", "DN"][broken_from];
        assert_eq!(freed_letters(&freed), expected);
        assert!(matches!(freed.stopped, Some(Stop::Ledger { .. })));
        assert!(in_bin(&sim).contains(&"keep".to_owned()));
    }
}

/// Two names of one file, in two items.
fn shared_file() -> Sim<'static> {
    Sim::new(|disk| {
        disk.dir("a");
        disk.dir("b");
        disk.file("a/file", 50);
        disk.name("a/file", "b/file");
    })
}

#[test]
fn space_split_between_items_is_freed_only_once_all_are_gone() {
    let sim = shared_file();
    let tree = sim.scan();
    let bin = to_bin(&sim, &tree, &["a", "b"]);
    assert_eq!(bin.shared()[0].items, [0, 1]);
    let mut check = |item: &InBin<u64>| match item.path() == path("b") {
        true => Err("not now".into()),
        false => Ok(()),
    };
    sim.confirm_binned(&bin);
    let mut ledger = Memory::default();
    let progress = Progress::default();

    let first = free_now(bin, yes(), &sim, &mut check, &mut ledger, &progress);

    assert_eq!((freed_letters(&first), first.freed), ("DS".to_owned(), 0));
    assert_eq!(first.bin.shared()[0].items, [0]);
    let second = free(&sim, first.bin);
    assert_eq!(second.freed, 50);
}

#[test]
fn space_split_with_an_item_gone_from_the_bin_is_not_counted() {
    let sim = shared_file();
    let tree = sim.scan();
    let bin = to_bin(&sim, &tree, &["a", "b"]);
    sim.change(|disk| {
        let entry = disk.bin.remove(1);
        disk.limbo.push(entry.inode);
    });

    let freed = free(&sim, bin);

    assert_eq!((freed_letters(&freed), freed.freed), ("DS".to_owned(), 0));
    assert!(freed.bin.shared().is_empty());
}

#[test]
fn ids_that_do_not_last_are_not_compared_in_the_bin() {
    let mut sim = small();
    sim.no_lasting_ids = true;
    let tree = sim.scan();
    let bin = to_bin(&sim, &tree, &["work/old", "keep"]);

    assert_eq!(freed_letters(&free(&sim, bin)), "DD");
}

#[test]
fn whatever_happens_only_what_the_user_confirmed_is_deleted() {
    for seed in 0..20_000 {
        let dice = &mut Dice(seed);
        let progress = Progress::default();
        let mut sim = Sim::new(|disk| random_disk(dice, disk));
        sim.invented = dice.below(2) == 0;
        let ops = [
            Op::Open,
            Op::State,
            Op::Contents,
            Op::Recycle,
            Op::OpenRecycled,
            Op::Delete,
            Op::Approve,
        ];
        for _ in 0..dice.below(4) {
            let op = ops[dice.below(7) as usize];
            sim.fail(op, dice.below(8) as usize, Failure::Denied);
        }
        for _ in 0..dice.below(5) {
            let change = u64::from(dice.below(u32::MAX));
            let op = ops[dice.below(7) as usize];
            sim.at(op, dice.below(8) as usize, move |disk| {
                random_change(change, disk);
                meddle_with_bin(change, disk);
            });
        }
        if dice.below(6) == 0 {
            let op = ops[dice.below(7) as usize];
            sim.at(op, dice.below(8) as usize, |_| progress.cancel());
        }
        let old = BinEntry {
            receipt: u64::MAX,
            path: "old".to_owned(),
            inode: sim.disk.borrow_mut().inode(Kind::File, 0),
            moved: Vec::new(),
        };
        sim.disk.borrow_mut().bin.push(old.clone());
        let mut tree = sim.scan();
        let all = paths(&sim.disk.borrow());
        if all.is_empty() {
            continue;
        }

        // Some of it goes to the Bin, what is too large for it is set aside.
        let quota = u64::from(dice.below(300));
        sim.change(|disk| disk.max_item = quota);
        let chosen: Vec<Request> = (0..1 + dice.below(6))
            .map(|_| Request {
                node: node(&tree, &pick(dice, &all)),
                choice: BIN,
            })
            .collect();
        let outcome = run_on(&sim, &tree, &chosen);

        if dice.below(2) == 0 {
            let change = u64::from(dice.below(u32::MAX));
            sim.change(|disk| {
                random_change(change, disk);
                meddle_with_bin(change, disk);
            });
        }
        if dice.below(2) == 0 {
            tree = sim.scan();
        } else {
            tree.apply(&outcome.changes);
        }
        let mut ledger = Memory {
            broken_from: (dice.below(8) == 0).then(|| dice.below(8) as usize),
            ..Memory::default()
        };
        // The rest of the test is in the check of the simulated disk.
        let plan = review(&sim, &tree, &outcome.set_aside);
        delete_with(&sim, plan, &mut ledger, &progress);
        let freed = free_with(&sim, outcome.bin, &mut ledger, &progress);
        free(&sim, freed.bin);

        assert!(sim.disk.borrow().bin.contains(&old), "seed {seed}");
    }
}

/// One change someone could make in the Bin.
fn meddle_with_bin(seed: u64, disk: &mut Disk) {
    let dice = &mut Dice(seed);
    // Not the entry that was there before, which comes first.
    if disk.bin.len() < 2 {
        return;
    }
    let at = 1 + dice.below(disk.bin.len() as u32 - 1) as usize;
    let top = disk.bin[at].inode;
    let mut inside = vec![top];
    disk.below(top, |_, _, inode| {
        inside.push(inode);
        std::ops::ControlFlow::Continue(())
    });
    let target = inside[dice.below(inside.len() as u32) as usize];
    match dice.below(5) {
        0 => disk.inodes[target].modified += 1,
        1 if disk.inodes[target].kind == Kind::Directory => {
            add_below(disk, target, &format!("late{seed}"), Kind::File);
        }
        2 => {
            let gone = disk.inodes[target].children.pop_first();
            disk.limbo.extend(gone.map(|(_, inode)| inode));
        }
        3 => {
            let entry = disk.bin.remove(at);
            disk.place(&format!("restored{seed}"), entry.inode);
        }
        _ => disk.inodes[target].in_use = true,
    }
}

#[test]
fn a_million_items_are_deleted_in_linear_time() {
    let sim = large(|disk| {
        for number in 0..1_000_000 {
            disk.file(&number.to_string(), 1);
        }
    });
    let mut tree = sim.scan();
    sim.change(|disk| disk.bin_disabled = true);
    let chosen: Vec<Request> = tree
        .children(tree.root())
        .map(|node| Request { node, choice: BIN })
        .collect();
    let aside = run_on(&sim, &tree, &chosen).set_aside;

    let outcome = delete(&sim, review(&sim, &tree, &aside));

    assert_eq!(outcome.freed, 1_000_000);
    tree.apply(&outcome.changes);
    assert_eq!(tree.len(), 1);
}

#[test]
fn a_folder_with_a_million_entries_is_deleted_both_ways_in_linear_time() {
    // Half side by side, half as one chain.
    let sim = large(|disk| {
        for name in ["aside", "binned"] {
            disk.dir(name);
            for number in 0..250_000 {
                disk.file(&format!("{name}/{number}"), 1);
            }
            let mut folder = disk.find(name).unwrap();
            for _ in 0..250_000 {
                let below = disk.inode(Kind::Directory, 0);
                disk.inodes[folder].children.insert(b"d".to_vec(), below);
                folder = below;
            }
        }
    });
    let tree = sim.scan();
    let aside = set_aside(&sim, &tree, &["aside"]);
    let bin = to_bin(&sim, &tree, &["binned"]);

    assert_eq!(letters(&delete(&sim, review(&sim, &tree, &aside))), "D");
    assert_eq!(freed_letters(&free(&sim, bin)), "D");
}
