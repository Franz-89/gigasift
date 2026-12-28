//! Groups older than the tree: something was read again into it since they were found, and a
//! member that is no longer what the search saw is no copy.

use unhoard_core::change::{OwnedLink, OwnedRecord};

use super::forgood::{delete, found, lost, review, set_aside, with};
use super::holders::{holder_of_a_folder, holders, no_copy_found};
use super::*;
use crate::act::operate::notes::{Entries, Noted};

fn told(disk: &Disk, groups: &[Group], recycle: &[&str]) -> Vec<usize> {
    left_without_copy(&disk.win, &disk.plan(recycle, &[]), groups)
}

/// The tree gets a file with the content of the others and their date, which is not on the disk.
fn tell_of_a_file(disk: &mut Disk, file_id: u64, folder: &str, name: &str, like: NodeId) {
    let own = disk.tree.own(like);
    let record = OwnedRecord {
        file_id,
        links: vec![OwnedLink {
            parent_id: disk.tree.file_id(disk.node(folder)),
            name: name.as_bytes().to_vec(),
        }],
        logical: own.logical,
        allocated: own.allocated,
        modified: own.modified,
        flags: Flags::default(),
    };
    disk.tree.apply(&[Change::Set(record)]);
}

const REWRITTEN: &str = "something else by now";

/// `x` in the folder `q` is no longer what the search compared.
fn rewritten(disk: &mut Disk) {
    fs::write(disk.at("q/dir/x"), REWRITTEN).unwrap();
    found(disk, &["q/dir/x"]);
}

type Older = (&'static str, bool, fn(&mut Disk));

/// What the tree has since in the place of `q/dir/x`, and whether ids last there.
const OLDER: [Older; 5] = [
    ("rewritten", true, rewritten),
    ("rewritten, without ids", false, rewritten),
    ("another file in its slot", true, |disk| {
        let x = disk.node("q/dir/x");
        let file_id = disk.tree.file_id(x);
        disk.tree.apply(&[Change::Remove { file_id }]);
        let like = disk.node("p/dir/x");
        tell_of_a_file(disk, file_id + 1_000_000, "q", "x", like);
        assert_eq!(disk.node("q/x"), x);
    }),
    // On FAT an id is the place of the entry, which the next file gets.
    ("its id taken over by another file", false, |disk| {
        let x = disk.node("q/dir/x");
        let file_id = disk.tree.file_id(x);
        tell_of_a_file(disk, file_id, "q/dir", "y", x);
        assert_eq!(disk.node("q/dir/y"), x);
    }),
    ("a file of its name in its slot", false, |disk| {
        let x = disk.node("q/dir/x");
        let file_id = disk.tree.file_id(x);
        disk.tree.apply(&[Change::Remove { file_id }]);
        let like = disk.node("p/dir/x");
        tell_of_a_file(disk, file_id + 1_000_000, "q", "x", like);
        assert_eq!(disk.node("q/x"), x);
    }),
];

/// [`holders`], on a disk whose ids last or not.
fn holders_on(folders: &[&str], lasting: bool) -> (Disk, Vec<Group>) {
    let (mut disk, mut groups) = holders(folders);
    if !lasting {
        disk.win.forget_lasting();
        disk.as_found(&mut groups);
    }
    (disk, groups)
}

#[test]
fn a_copy_that_is_no_longer_what_the_search_saw_does_not_stay() {
    for (what, lasting, change) in OLDER {
        for chosen in ["p/dir", "p/dir/x"] {
            let (mut disk, groups) = holders_on(&["p", "q"], lasting);
            assert_eq!(told(&disk, &groups, &[chosen]), [0; 0], "{what}");
            change(&mut disk);
            assert_eq!(told(&disk, &groups, &[chosen]), [0], "{what}");
        }
        // A duplicate itself has nothing to be read against.
        let (mut disk, groups) = holders_on(&["p", "q"], lasting);
        change(&mut disk);
        let done = disk.operate(&disk.plan(&["p/dir/x"], &[]), &groups);
        let why = withheld(&done, 0);
        assert!(matches!(why, Withheld::NoCopyStays), "{what}: {why}");
    }
}

/// The third one is gone from the disk, which the tree does not know, and the changed one is on
/// the disk as the tree has it.
#[test]
fn a_changed_member_is_not_what_the_look_finds() {
    let (mut disk, groups) = holders(&["p", "q", "r"]);
    rewritten(&mut disk);
    fs::remove_file(disk.at("r/dir/x")).unwrap();
    let plan = disk.plan(&["p/dir"], &[]);
    assert_eq!(left_without_copy(&disk.win, &plan, &groups), [0; 0]);

    let outcome = disk.operate(&plan, &groups);

    assert!(disk.at("p/dir/x").exists(), "{:?}", outcome.results);
    no_copy_found(&outcome, 0);
}

/// Each time the suggested copy is the changed one.
#[test]
fn a_duplicate_is_read_against_a_copy_that_is_as_the_search_saw_it() {
    let (mut disk, mut groups) = holders(&["p", "q", "r"]);
    groups[0].keep = disk.node("q/dir/x");
    rewritten(&mut disk);

    let outcome = disk.operate(&disk.plan(&["p/dir/x"], &[]), &groups);

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
}

#[test]
fn a_changed_member_is_no_copy_for_a_second_review_either() {
    let (mut disk, groups) = holders(&["p", "q", "r"]);
    rewritten(&mut disk);
    let first = set_aside(&mut disk, &groups, &["p/dir"], &["dir"]);
    assert_eq!(lost(&review(&disk, &first)), [[""; 0]; 0]);
    let file_id = disk.tree.file_id(disk.node("r/dir/x"));
    fs::remove_file(disk.at("r/dir/x")).unwrap();

    // Not known to the tree yet: nothing is found.
    let progress = Progress::default();
    let done = delete(&disk, review(&disk, &first), with(&disk, &progress)).unwrap();
    assert!(disk.at("p/dir/x").exists());
    no_copy_found(&done, 0);

    disk.tree.apply(&[Change::Remove { file_id }]);
    assert_eq!(lost(&review(&disk, &first)), [["p/dir"]]);
}

/// It was chosen for being a duplicate, which it is no more, whatever became of the others.
#[test]
fn a_chosen_member_that_changed_since_the_search_stays_and_is_told_as_changed() {
    for others_change in [false, true] {
        let (mut disk, groups) = holders(&["p", "q"]);
        rewritten(&mut disk);
        if others_change {
            fs::write(disk.at("p/dir/x"), "this one too").unwrap();
            found(&mut disk, &["p/dir/x"]);
        }

        let outcome = disk.operate(&disk.plan(&["q/dir/x"], &[]), &groups);

        let why = withheld(&outcome, 0);
        assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why}");
        assert!(disk.at("q/dir/x").exists());
    }
}

#[test]
fn a_noted_item_that_was_no_longer_as_seen_is_refused_as_changed() {
    let (mut disk, groups) = holders(&["p", "q", "r"]);
    rewritten(&mut disk);
    let plan = disk.plan(&["q/dir/x"], &[]);
    let parent_of = |node| disk.tree.parent(node);
    let mut entries = Entries::new(&disk.tree, |_| true);

    let noted = Noted::of(plan.items(), &groups, parent_of, &mut entries);
    let again = noted.find(plan.items(), &mut entries);

    assert!(again.changed.contains(&disk.node("q/dir/x")));
    assert_eq!(again.groups[0].members.len(), 2);
    assert_eq!(again.taken.len(), 1);
    assert!(again.taken[0].lost);
}

/// What holds a changed member takes no copy away, but asks for the look all the same.
#[test]
fn a_folder_that_holds_a_changed_member_goes_while_a_copy_stays() {
    let (mut disk, groups) = holders(&["p", "q"]);
    rewritten(&mut disk);
    let first = set_aside(&mut disk, &groups, &["q/dir"], &["dir"]);
    let plan = review(&disk, &first);
    assert_eq!(lost(&plan), [[""; 0]; 0]);
    let progress = Progress::default();
    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();
    assert!(
        matches!(done.results[0].status, Status::Deleted),
        "{done:?}"
    );
}

/// The plan takes nothing of the group, so it is not what leaves it without a copy.
#[test]
fn a_group_that_the_plan_does_not_touch_is_not_told() {
    let (mut disk, groups) = holders(&["p", "q"]);
    for path in ["p/dir/x", "q/dir/x"] {
        fs::write(disk.at(path), REWRITTEN).unwrap();
        found(&mut disk, &[path]);
    }
    assert_eq!(told(&disk, &groups, &["p/dir/own"]), [0; 0]);
    assert_eq!(told(&disk, &groups, &["p/dir"]), [0]);
}

#[test]
fn a_member_beyond_the_tree_is_no_copy_and_no_panic() {
    let (disk, mut groups) = holders(&["p", "q"]);
    let gone = disk.node("q/dir/x");
    for member in &mut groups[0].members {
        if *member == gone {
            *member = NodeId(u32::MAX);
        }
    }
    groups[0].keep = NodeId(u32::MAX);
    for chosen in ["p/dir", "p/dir/x"] {
        assert_eq!(told(&disk, &groups, &[chosen]), [0]);
    }
    assert_eq!(told(&disk, &groups, &["q/dir"]), [0; 0]);
    let outcome = disk.operate(&disk.plan(&["p/dir/x"], &[]), &groups);
    assert!(disk.at("p/dir/x").exists(), "{:?}", outcome.results);
}

#[test]
fn a_member_that_was_only_renamed_or_got_a_name_more_still_stays() {
    let (mut disk, groups) = holders(&["p", "q"]);
    fs::rename(disk.at("q/dir/x"), disk.at("q/dir/renamed")).unwrap();
    found(&mut disk, &["q/dir/renamed"]);
    assert_eq!(told(&disk, &groups, &["p/dir"]), [0; 0]);
    let outcome = disk.operate(&disk.plan(&["p/dir"], &[]), &groups);
    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);

    let (mut disk, groups) = holders(&["p", "q"]);
    let x = disk.node("q/dir/x");
    let link = OwnedLink {
        parent_id: disk.tree.file_id(disk.node("q")),
        name: b"link".to_vec(),
    };
    fs::hard_link(disk.at("q/dir/x"), disk.at("q/link")).unwrap();
    super::holders::retold(&mut disk, "q/dir/x", |record| record.links.push(link));
    assert_eq!(disk.tree.nodes_of(disk.tree.file_id(x)).len(), 2);
    assert_eq!(told(&disk, &groups, &["p/dir"]), [0; 0]);
    let outcome = disk.operate(&disk.plan(&["p/dir"], &[]), &groups);
    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
}

type Edit = (&'static str, fn(&mut Disk));

#[test]
fn a_folder_that_lost_or_got_an_entry_or_had_one_rewritten_does_not_stay() {
    let edits: [Edit; 4] = [
        ("lost", |disk| {
            let file_id = disk.tree.file_id(disk.node("q/two/empty"));
            fs::remove_dir(disk.at("q/two/empty")).unwrap();
            disk.tree.apply(&[Change::Remove { file_id }]);
        }),
        ("got", |disk| {
            fs::write(disk.at("q/two/empty/new"), "new").unwrap();
            found(disk, &["q/two/empty/new"]);
        }),
        ("rewritten", |disk| {
            fs::write(disk.at("q/two/data"), REWRITTEN).unwrap();
            found(disk, &["q/two/data"]);
        }),
        ("elsewhere", |disk| {
            fs::write(disk.at("q/new"), "new").unwrap();
            found(disk, &["q/new"]);
        }),
    ];
    for (what, edit) in edits {
        for chosen in ["p", "p/one"] {
            let (mut disk, groups) = holder_of_a_folder();
            edit(&mut disk);
            // `q` holds nothing else, so it may be the member itself.
            let whole = groups[0].members.contains(&disk.node("q/two"));
            let stays = what == "elsewhere" && whole;
            let told = told(&disk, &groups, &[chosen]);
            assert_eq!(told.is_empty(), stays, "{what} {chosen}");
        }
    }
}

/// What the tree has by now is asked only of the groups that something is taken from.
#[test]
fn only_the_groups_that_are_taken_from_are_summed_up() {
    const PAIRS: usize = 100;
    let files: Vec<(String, String)> = (0..PAIRS)
        .flat_map(|pair| {
            let content = "x".repeat(pair + 1);
            ["p", "q"].map(|folder| (format!("{folder}/{pair}/x"), content.clone()))
        })
        .chain([("p/own".to_owned(), "own".to_owned())])
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (&**p, &**c)).collect();
    let disk = Disk::new(&files);
    let groups = disk.groups();
    assert_eq!(groups.len(), PAIRS);
    let asked = Cell::new(0);
    let count = |chosen: &str| {
        asked.set(0);
        let mut entries = Entries::new(&disk.tree, |_| {
            asked.set(asked.get() + 1);
            true
        });
        let plan = disk.plan(&[chosen], &[]);
        let parent_of = |node| disk.tree.parent(node);
        let lost = lost_groups(&disk.tree, plan.items(), &groups, parent_of, &mut entries);
        let _copies = Copies::new(&disk.tree, plan.items(), &groups, &mut entries);
        let _noted = Noted::of(plan.items(), &groups, parent_of, &mut entries);
        (lost.len(), asked.get())
    };

    assert_eq!(count("p/own"), (0, 0));
    let (lost, one) = count("p/7");
    assert_eq!(lost, 0);
    assert!((1..=20).contains(&one), "{one}");
}
