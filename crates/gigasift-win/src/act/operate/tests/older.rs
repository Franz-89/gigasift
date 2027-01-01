//! Groups older than the tree: something was read again into it since they were found, and a
//! member that is no longer what the search saw is no copy.

use std::rc::Rc;
use std::time::{Duration, SystemTime};

use gigasift_core::change::{OwnedLink, OwnedRecord};

use super::forgood::{Review, carry_out};
use super::forgood::{delete, found, lost, review, set_aside, with};
use super::holders::{holder_of_a_folder, holders, no_copy_found, opened, rescanned, retold};
use super::*;
use crate::act::hooks::{Step, at, forget};
use crate::act::operate::notes::{Entries, LIKES, Noted};

fn told(disk: &Disk, groups: &[Group], recycle: &[&str]) -> Vec<usize> {
    left_without_copy(&disk.win, &disk.plan(recycle, &[]), groups).unwrap()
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
        // It is no duplicate any more, and goes as any other file once that was told.
        let (mut disk, groups) = holders_on(&["p", "q"], lasting);
        change(&mut disk);
        let done = disk.operate(&disk.plan(&["p/dir/x"], &[]), &groups);
        assert_eq!(in_bin(&done), 1, "{what}: {:?}", done.results);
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
    assert_eq!(
        left_without_copy(&disk.win, &plan, &groups).unwrap(),
        [0; 0]
    );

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

/// Its content is still that of the copy, which only reading it would tell.
#[test]
fn a_chosen_member_with_another_date_is_refused_before_it_is_read() {
    let (mut disk, groups) = holders(&["p", "q"]);
    let file = OpenOptions::new().write(true).open(disk.at("q/dir/x"));
    let date = SystemTime::now() - Duration::from_secs(1000);
    file.unwrap().set_modified(date).unwrap();
    found(&mut disk, &["q/dir/x"]);
    let plan = disk.plan(&["q/dir/x"], &[]);
    let parts = Parts {
        platform: &disk.stand(&[], &[]),
        source: &Panicking(DupeSource::new(&disk.win, &disk.tree)),
        archive: &ArchivePlatform,
    };

    let done = operate_with(&plan, &parts, &groups, &disk.data(), &Progress::default());

    let outcome = done.unwrap().outcome;
    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why}");
}

/// It was chosen for being a duplicate, which it is no more. Once none of the others is one either
/// there is nothing left that it could be told from.
#[test]
fn a_chosen_member_that_changed_since_the_search_stays_while_there_is_another() {
    for others_change in [false, true] {
        let (mut disk, groups) = holders(&["p", "q"]);
        rewritten(&mut disk);
        if others_change {
            fs::write(disk.at("p/dir/x"), "this one too").unwrap();
            found(&mut disk, &["p/dir/x"]);
            assert_eq!(told(&disk, &groups, &["q/dir/x"]), [0]);
        }

        let outcome = disk.operate(&disk.plan(&["q/dir/x"], &[]), &groups);

        if others_change {
            assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
            continue;
        }
        let why = withheld(&outcome, 0);
        assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why}");
        assert!(disk.at("q/dir/x").exists());
    }
}

/// Of both together only the changed one has another copy.
#[test]
fn of_two_chosen_members_the_one_that_did_not_change_goes() {
    let (mut disk, groups) = holders(&["p", "q"]);
    rewritten(&mut disk);
    assert_eq!(told(&disk, &groups, &["p/dir/x", "q/dir/x"]), [0]);

    let outcome = disk.operate(&disk.plan(&["p/dir/x", "q/dir/x"], &[]), &groups);

    assert!(!disk.at("p/dir/x").exists(), "{:?}", outcome.results);
    let why = withheld(&outcome, 1);
    assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why}");
}

#[test]
fn a_noted_item_that_was_no_longer_as_seen_is_refused_as_changed() {
    let (mut disk, groups) = holders(&["p", "q", "r"]);
    rewritten(&mut disk);
    let plan = disk.plan(&["q/dir/x"], &[]);
    let parent_of = |node| disk.tree.parent(node);
    let mut entries = Entries::new(&disk.tree, |_| true, false, false);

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
    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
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
        let lasting = |_| {
            asked.set(asked.get() + 1);
            true
        };
        let mut entries = Entries::new(&disk.tree, lasting, false, false);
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

/// `p/one` and `q/two`, each with two logs, and `p/own`, for which `p` is no duplicate.
fn logs() -> (Disk, Vec<Group>) {
    let disk = Disk::new(&[
        ("p/one/app.1", TEXT),
        ("p/one/app.2", OLDEST),
        ("p/own", "own"),
        ("q/two/app.1", TEXT),
        ("q/two/app.2", OLDEST),
        ("q/own", "another one"),
    ]);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].members.len(), 2);
    (disk, groups)
}

const OLDEST: &str = "what the older log says";

/// The logs of `p/one` move on by one name, and a new one comes.
fn rotated(disk: &mut Disk) {
    let file_id = disk.tree.file_id(disk.node("p/one/app.2"));
    fs::rename(disk.at("p/one/app.1"), disk.at("p/one/app.2")).unwrap();
    fs::write(disk.at("p/one/app.1"), "the newest log").unwrap();
    disk.tree.apply(&[Change::Remove { file_id }]);
    found(disk, &["p/one/app.1", "p/one/app.2"]);
}

/// Removes a file, and returns what tells the tree of it.
fn gone(disk: &Disk, path: &str) -> Change {
    let file_id = disk.tree.file_id(disk.node(path));
    fs::remove_file(disk.at(path)).unwrap();
    Change::Remove { file_id }
}

/// It has no like in the copy, which has all that the search saw in both.
#[test]
fn what_came_into_a_duplicate_folder_since_the_search_goes_while_the_copy_is_whole() {
    let edits: [Edit; 2] = [
        ("p/one/new", |disk| {
            fs::write(disk.at("p/one/new"), "new").unwrap();
            found(disk, &["p/one/new"]);
        }),
        ("p/one/renamed", |disk| {
            fs::rename(disk.at("p/one/app.1"), disk.at("p/one/renamed")).unwrap();
            found(disk, &["p/one/renamed"]);
        }),
    ];
    for (chosen, edit) in edits {
        let (mut disk, groups) = logs();
        edit(&mut disk);
        assert_eq!(told(&disk, &groups, &[chosen]), [0; 0]);
        let outcome = disk.operate(&disk.plan(&[chosen], &[]), &groups);
        assert_eq!(in_bin(&outcome), 1, "{chosen}: {:?}", outcome.results);
    }
}

/// `app.2` is by now what `app.1` was at the search, whose like is gone from the disk.
#[test]
fn an_item_in_a_changed_folder_does_not_go_for_another_of_its_name_in_the_copy() {
    let (mut disk, groups) = logs();
    rotated(&mut disk);
    let change = gone(&disk, "q/two/app.1");
    assert_eq!(told(&disk, &groups, &["p/one/app.2"]), [0; 0]);

    let outcome = disk.operate(&disk.plan(&["p/one/app.2"], &[]), &groups);

    assert!(disk.at("p/one/app.2").exists(), "{:?}", outcome.results);
    no_copy_found(&outcome, 0);
    assert_eq!(rescanned(&outcome.rescan), ["p/one/app.2", "q/two/app.1"]);

    // Once that is read again the user is told, and it can go.
    disk.tree.apply(&[change]);
    assert_eq!(told(&disk, &groups, &["p/one/app.2"]), [0]);
    let outcome = disk.operate(&disk.plan(&["p/one/app.2"], &[]), &groups);
    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
}

#[test]
fn an_item_out_of_a_changed_folder_stays_in_the_bin_if_the_copy_is_no_longer_whole() {
    for harmed in [false, true] {
        let (mut disk, groups) = logs();
        rotated(&mut disk);
        let done = disk.operated(&disk.plan(&["p/one/app.2"], &[]), &groups);
        assert_eq!(in_bin(done.outcome()), 1, "{:?}", done.outcome().results);
        if harmed {
            gone(&disk, "q/two/app.1");
        }
        assert_eq!(deleted(&disk.free(done)), usize::from(!harmed));
    }
}

#[test]
fn a_second_review_does_not_take_another_of_its_name_for_the_item_either() {
    let (mut disk, groups) = logs();
    rotated(&mut disk);
    let first = set_aside(&mut disk, &groups, &["p/one/app.2"], &["app.2"]);
    assert_eq!(lost(&review(&disk, &first)), [[""; 0]; 0]);
    let change = gone(&disk, "q/two/app.1");

    let progress = Progress::default();
    let done = delete(&disk, review(&disk, &first), with(&disk, &progress)).unwrap();
    assert!(disk.at("p/one/app.2").exists(), "{done:?}");
    no_copy_found(&done, 0);
    assert_eq!(rescanned(&done.rescan), ["p/one/app.2", "q/two/app.1"]);

    disk.tree.apply(&[change]);
    let again = review(&disk, &first);
    assert_eq!(lost(&again), [["p/one/app.2"]]);
    let done = delete(&disk, again, with(&disk, &progress)).unwrap();
    assert!(!disk.at("p/one/app.2").exists(), "{done:?}");
}

/// An item that the review still has is what it was at the operation, and so is its like.
#[test]
fn a_folder_that_changed_after_the_operation_leaves_each_item_its_own_like() {
    for (harmed, goes) in [("q/two/app.1", false), ("q/two/app.2", true)] {
        let (mut disk, groups) = logs();
        let first = set_aside(&mut disk, &groups, &["p/one/app.1"], &["app.1"]);
        fs::write(disk.at("p/one/new"), "new").unwrap();
        found(&mut disk, &["p/one/new"]);
        let plan = review(&disk, &first);
        assert_eq!(lost(&plan), [[""; 0]; 0]);
        gone(&disk, harmed);

        let progress = Progress::default();
        let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

        assert_eq!(!disk.at("p/one/app.1").exists(), goes, "{harmed}: {done:?}");
        if !goes {
            no_copy_found(&done, 0);
        }
    }
}

#[test]
fn an_item_exchanged_after_the_operation_is_in_no_second_review() {
    let (mut disk, groups) = logs();
    let first = set_aside(&mut disk, &groups, &["p/one/app.2"], &["app.2"]);
    rotated(&mut disk);

    let again = review(&disk, &first);

    assert!(again.plan().items().is_empty());
    assert_eq!(again.plan().lost().len(), 1);
}

/// What was lost of the copy besides is no matter of the item.
#[test]
fn an_item_in_a_changed_folder_needs_the_files_of_its_sizes_alone() {
    let cases = [
        // Nothing in the copy has the size.
        ("p/one/new", "q/two/app.1", true),
        ("p/one/app.2", "q/two/app.2", true),
        ("p/one/sub", "q/two/app.1", true),
        ("p/one/sub", "q/two/app.2", false),
        ("p/one/empty", "q/two/none", true),
    ];
    for (chosen, harmed, goes) in cases {
        let mut disk = Disk::new(&[
            ("p/one/app.1", TEXT),
            ("p/one/app.2", OLDEST),
            ("p/one/none", ""),
            ("p/one/sub/x", "x"),
            ("p/own", "own"),
            ("q/two/app.1", TEXT),
            ("q/two/app.2", OLDEST),
            ("q/two/none", ""),
            ("q/two/sub/x", "x"),
        ]);
        let groups = disk.groups();
        assert_eq!(groups.len(), 1);
        fs::rename(disk.at("p/one/app.2"), disk.at("p/one/sub/moved")).unwrap();
        fs::rename(disk.at("p/one/app.1"), disk.at("p/one/app.2")).unwrap();
        fs::write(disk.at("p/one/new"), "new").unwrap();
        fs::write(disk.at("p/one/empty"), "").unwrap();
        let read = ["sub/moved", "app.2", "new", "empty"].map(|name| format!("p/one/{name}"));
        found(&mut disk, &read.each_ref().map(String::as_str));
        assert_eq!(told(&disk, &groups, &[chosen]), [0; 0]);
        gone(&disk, harmed);

        let outcome = disk.operate(&disk.plan(&[chosen], &[]), &groups);

        let results = &outcome.results;
        assert_eq!(
            in_bin(&outcome) == 1,
            goes,
            "{chosen} {harmed}: {results:?}"
        );
        if !goes {
            no_copy_found(&outcome, 0);
        }
    }
}

/// The suggested copy is not what the search saw, and its log has another size by now.
#[test]
fn the_sizes_are_those_of_a_copy_that_is_as_the_search_saw_it() {
    let files = ["p/one", "q/two", "r/three"].map(|folder| {
        [("app.1", TEXT), ("app.2", OLDEST)].map(|(name, text)| (format!("{folder}/{name}"), text))
    });
    let files = files.iter().flatten();
    let files = files.map(|(path, text)| (&**path, *text));
    let own = ["p/own", "q/own", "r/own"].map(|path| (path, path));
    let files: Vec<(&str, &str)> = files.chain(own).collect();
    let mut disk = Disk::new(&files);
    let mut groups = disk.groups();
    assert_eq!(groups.len(), 1);
    groups[0].keep = disk.node("q/two");
    rotated(&mut disk);
    fs::write(disk.at("q/two/app.1"), REWRITTEN).unwrap();
    found(&mut disk, &["q/two/app.1"]);
    gone(&disk, "r/three/app.1");

    let outcome = disk.operate(&disk.plan(&["p/one/app.2"], &[]), &groups);

    assert!(disk.at("p/one/app.2").exists(), "{:?}", outcome.results);
    no_copy_found(&outcome, 0);
}

/// The tree gives the size of a file to one of its names, which can be the new one.
#[test]
fn one_more_name_does_not_hide_the_size_of_an_item_or_of_its_like() {
    for name in ["p/one/app.2", "q/two/app.1"] {
        let (mut disk, groups) = logs();
        rotated(&mut disk);
        let first = set_aside(&mut disk, &groups, &["p/one/app.2"], &["app.2"]);
        fs::hard_link(disk.at(name), disk.at("0")).unwrap();
        (disk.tree, disk.win) = disk.scanned_again();
        assert_eq!(disk.tree.totals(disk.node(name)).logical, 0, "{name}");
        let plan = review(&disk, &first);
        assert_eq!(lost(&plan), [[""; 0]; 0], "{name}");
        gone(&disk, "q/two/app.1");

        let progress = Progress::default();
        let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

        assert!(disk.at("p/one/app.2").exists(), "{name}: {done:?}");
        no_copy_found(&done, 0);
    }
}

/// There is no way to have it found, so the user is told, and decides.
#[test]
fn an_item_in_a_changed_folder_goes_if_the_copy_can_never_be_found() {
    let (mut disk, groups) = logs();
    rotated(&mut disk);
    let first = set_aside(&mut disk, &groups, &["p/one/app.2"], &["app.2"]);
    super::holders::retold(&mut disk, "q/two/app.2", |record| {
        record.flags = record.flags | Flags::CLOUD;
    });
    assert_eq!(told(&disk, &groups, &["p/one/app.2"]), [0]);
    let plan = review(&disk, &first);
    assert_eq!(lost(&plan), [["p/one/app.2"]]);
    let progress = Progress::default();
    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();
    assert!(!disk.at("p/one/app.2").exists(), "{done:?}");
}

/// Its archive is a copy.
#[test]
fn a_folder_to_be_zipped_in_a_changed_folder_needs_nothing() {
    let mut disk = Disk::new(&[
        ("p/one/sub/x", TEXT),
        ("p/own", "own"),
        ("q/two/sub/x", TEXT),
        ("q/own", "another one"),
    ]);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    fs::write(disk.at("p/one/sub/new"), "new").unwrap();
    found(&mut disk, &["p/one/sub/new"]);
    for zip in [true, false] {
        let plan = match zip {
            true => disk.plan(&[], &["p/one/sub"]),
            false => disk.plan(&["p/one/sub"], &[]),
        };
        let parent_of = |node| disk.tree.parent(node);
        let mut entries = Entries::new(&disk.tree, |_| true, false, false);
        let noted = Noted::of(plan.items(), &groups, parent_of, &mut entries);
        let again = noted.find(plan.items(), &mut entries);
        assert_eq!(again.taken[0].needs.is_empty(), zip);
    }
}

/// `p/one` and `q/two` with `files` files of one size, and one more in `p/one` since the search.
fn many_of_one_size(files: usize) -> (Disk, Vec<Group>) {
    let files: Vec<(String, String)> = (0..files)
        .flat_map(|number| {
            ["p/one", "q/two"].map(|folder| (format!("{folder}/{number}"), format!("{number:03}")))
        })
        .chain([("p/own".to_owned(), "only here".to_owned())])
        .collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(p, c)| (&**p, &**c)).collect();
    let mut disk = Disk::new(&files);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    fs::write(disk.at("p/one/new"), "new").unwrap();
    found(&mut disk, &["p/one/new"]);
    (disk, groups)
}

#[test]
fn of_too_many_files_of_one_size_the_whole_copy_is_looked_at() {
    for (files, whole) in [(LIKES, false), (LIKES + 1, true)] {
        let (disk, groups) = many_of_one_size(files);
        let opened = opened(&disk, &groups, &["p/one/new"]);
        assert_eq!(opened.contains_key("q/two"), whole);
        let alone = opened.keys().filter(|path| path.starts_with("q/two/"));
        assert_eq!(alone.count(), if whole { 0 } else { files });
    }
}

#[test]
fn the_files_of_a_copy_are_sorted_by_size_once_for_all_items() {
    const FILES: usize = 30;
    let (disk, groups) = many_of_one_size(FILES);
    let chosen: Vec<String> = (0..FILES).map(|number| format!("p/one/{number}")).collect();
    let chosen: Vec<&str> = chosen.iter().map(String::as_str).collect();
    let plan = disk.plan(&chosen, &[]);
    let parent_of = |node| disk.tree.parent(node);
    let mut entries = Entries::new(&disk.tree, |_| true, false, false);

    let noted = Noted::of(plan.items(), &groups, parent_of, &mut entries);
    let again = noted.find(plan.items(), &mut entries);

    let needs = &again.taken[0].needs;
    assert_eq!(needs.len(), FILES);
    assert_eq!(needs[0].1.len(), FILES);
    // One list for all.
    assert!(
        needs
            .iter()
            .all(|(_, list)| list.as_ptr() == needs[0].1.as_ptr())
    );
    assert_eq!(again.sized, FILES);
}

/// The whole of a copy can take long to look at.
#[test]
fn cancel_is_answered_while_a_copy_is_looked_at() {
    let (disk, groups) = many_of_one_size(LIKES + 1);
    let plan = disk.plan(&["p/one/new"], &[]);
    let (progress, listed) = (Progress::default(), Cell::new(0));
    let stand = disk.stand(&[], &[]);
    *stand.listing.borrow_mut() = Some(Box::new(|| {
        listed.set(listed.get() + 1);
        if listed.get() == 3 {
            progress.cancel();
        }
    }));

    let outcome = disk.operate_on(&plan, &stand, &Archives::default(), &groups, &progress);

    assert_eq!(listed.get(), 3);
    assert!(disk.at("p/one/new").exists());
    let status = &outcome.results[0].status;
    let cancelled = matches!(status, Status::Skipped(Skip::Cancelled));
    assert!(cancelled, "{status:?}");
}

/// And where its files are looked at one by one.
#[test]
fn cancel_is_answered_between_the_files_that_an_item_needs() {
    let (disk, groups) = many_of_one_size(LIKES);
    let plan = disk.plan(&["p/one/new"], &[]);
    let (progress, seen) = (Progress::default(), Cell::new(0));
    let stand = disk.stand(&[], &[]);
    *stand.opening.borrow_mut() = Some(Box::new(|path| {
        seen.set(seen.get() + usize::from(path.parent().unwrap().ends_with("two")));
        if seen.get() == 3 {
            progress.cancel();
        }
    }));

    let outcome = disk.operate_on(&plan, &stand, &Archives::default(), &groups, &progress);

    assert!(seen.get() <= 4, "{}", seen.get());
    let status = &outcome.results[0].status;
    let cancelled = matches!(status, Status::Skipped(Skip::Cancelled));
    assert!(cancelled, "{status:?}");
}

/// What was found of each file is kept for the second look, for all items at once.
#[test]
fn what_was_looked_at_for_many_items_is_kept_once() {
    const FILES: usize = 10;
    let (disk, groups) = many_of_one_size(FILES);
    let chosen: Vec<String> = (0..FILES).map(|number| format!("p/one/{number}")).collect();
    let chosen: Vec<&str> = chosen.iter().map(String::as_str).collect();

    let done = disk.operated(&disk.plan(&chosen, &[]), &groups);

    assert_eq!(in_bin(done.outcome()), FILES);
    let looked: Vec<_> = done.kept.looked.values().collect();
    assert_eq!(looked.len(), FILES);
    assert!(looked.iter().all(|looked| looked.len() == FILES));
    let kept: HashSet<_> = looked.into_iter().flatten().map(Arc::as_ptr).collect();
    assert_eq!(kept.len(), FILES);
    assert_eq!(deleted(&disk.free(done)), FILES);
}

/// Cancels at the third such step from now. The one after it is waited for: [`forget`] says that it
/// did not come.
fn cancel_at_the_third(step: Step) -> Rc<Progress> {
    let progress = Rc::new(Progress::default());
    let cancel = Rc::clone(&progress);
    at(step, || ());
    at(step, || ());
    at(step, move || cancel.cancel());
    at(step, || ());
    progress
}

#[test]
fn cancel_is_answered_while_the_needs_of_many_items_are_noted() {
    const FILES: usize = 10;
    for step in [Step::CopySorted, Step::NeedNoted] {
        let (mut disk, groups) = many_of_one_size(FILES);
        let chosen: Vec<String> = (0..FILES).map(|number| format!("p/one/{number}")).collect();
        let chosen: Vec<&str> = chosen.iter().map(String::as_str).collect();
        let plan = disk.plan(&chosen, &[]);
        let (stand, archives) = (disk.stand(&[], &[]), Archives::default());

        let progress = cancel_at_the_third(step);
        let outcome = disk.operate_on(&plan, &stand, &archives, &groups, &progress);

        assert!(forget(step), "{step:?}");
        assert!(matches!(outcome.stopped, Some(Stop::Cancelled)));
        assert_eq!(outcome.results.len(), FILES);
        let results = outcome.results.iter();
        let mut statuses = results.map(|done| &done.status);
        assert!(statuses.all(|status| matches!(status, Status::NotReached)));
        assert!(chosen.iter().all(|path| disk.at(path).exists()));
        drop((plan, stand));

        let names: Vec<String> = (0..FILES).map(|number| number.to_string()).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let first = set_aside(&mut disk, &groups, &chosen, &names);
        let all: Vec<usize> = (0..FILES).collect();
        let guard = Guard::new(&disk.tree, &[]).unwrap();

        let progress = cancel_at_the_third(step);
        let again = first.review_again(&guard, &disk.win, &all, &progress);

        assert!(forget(step), "{step:?}");
        let error = again.err().expect("cancelled");
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        let again: Review<'_> = review(&disk, &first);
        assert_eq!(again.plan().items().len(), FILES);
    }
}

/// What was set aside before a cancel is known to a second review as if there had been none.
#[test]
fn what_was_set_aside_before_a_cancel_keeps_its_groups() {
    let (mut disk, groups) = holders(&["p", "q"]);
    let first = {
        let plan = disk.plan(&["p/dir"], &[]);
        let progress = Progress::default();
        let stand = disk.stand(&["dir"], &[]);
        // The Bin is asked once the item is held, after all looks.
        *stand.accepting.borrow_mut() = Some(Box::new(|| progress.cancel()));
        let parts = Parts {
            platform: &stand,
            source: &DupeSource::new(&disk.win, &disk.tree),
            archive: &ArchivePlatform,
        };
        let first = operate_with(&plan, &parts, &groups, &disk.data(), &progress);
        assert!(progress.is_cancelled());
        first.unwrap()
    };
    assert_eq!(first.outcome().set_aside.len(), 1);

    let change = gone(&disk, "q/dir/x");
    disk.tree.apply(&[change]);

    assert_eq!(lost(&review(&disk, &first)), [["p/dir"]]);
}

/// Once moved, its number can go to anything.
#[test]
fn of_a_group_whose_other_members_were_moved_the_last_copy_is_told() {
    let (mut disk, mut groups) = holders(&["p", "q", "r"]);
    for path in ["p/dir/x", "q/dir/x"] {
        let done = carry_out(&disk, &groups, &[path], &disk.stand(&[], &[]));
        assert_eq!(in_bin(done.outcome()), 1);
        remove_gone(&mut groups, &disk.tree, &[], &done.outcome().changes).unwrap();
        disk.tree.apply(&done.outcome().changes);
    }
    assert_eq!(groups[0].members, [disk.node("r/dir/x")]);
    assert_eq!(groups[0].keep, disk.node("r/dir/x"));
    assert_eq!(told(&disk, &groups, &["r/dir"]), [0]);
    let plan = disk.plan(&["r/dir/x"], &[]);
    let outcome = disk.operate(&plan, &groups);
    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
}

/// Its archive has the content, so nothing is looked for on the disk; what is chosen in it goes.
#[test]
fn a_copy_that_can_never_be_found_is_enough_for_a_zip_in_a_member() {
    let mut disk = Disk::new(&[
        ("p/one/sub/x", TEXT),
        ("p/own", "own"),
        ("q/two/sub/x", TEXT),
        ("q/own", "another one"),
    ]);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    let cloud = |record: &mut OwnedRecord| record.flags = record.flags | Flags::CLOUD;
    retold(&mut disk, "q/two/sub/x", cloud);
    for (chosen, lost) in [(&[][..], &[][..]), (&["p/one/sub/x"], &[0])] {
        let plan = disk.plan(chosen, &["p/one/sub"]);
        assert_eq!(left_without_copy(&disk.win, &plan, &groups).unwrap(), lost);
    }
}

/// Whether a folder can be known again takes a look at all it holds.
#[test]
fn what_a_folder_holds_is_counted_until_it_is_stopped() {
    let (disk, _) = many_of_one_size(10);
    let folder = disk.node("p");
    let (progress, asked) = (Progress::default(), Cell::new(0));
    // First about `p`, and then about each file in `one`.
    let lasting = |_| {
        asked.set(asked.get() + 1);
        if asked.get() == 4 {
            progress.cancel();
        }
        true
    };
    let mut entries = Entries::new(&disk.tree, lasting, false, false);
    entries.stop_with(Some(&progress));
    assert_eq!(entries.below(folder), None);
    assert_eq!(asked.get(), 4);
    entries.stop_with(None);
    // The file beside it, the folder, and the new one in there.
    assert_eq!(entries.below(folder), Some(10 + 3));
}
