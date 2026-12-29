//! A duplicate file with several names: the search tells one of them, and its content is under each.

use std::slice;

use super::forgood::{delete, lost, review, set_aside, with};
use super::holders::{no_copy_found, opened};
use super::*;

/// A file that is a member, by the name that the search tells and by its other one, and `r/c`,
/// the other member. Each name lies in a folder that is no duplicate.
struct Named {
    disk: Disk,
    groups: Vec<Group>,
    told: &'static str,
    other: &'static str,
}

impl Named {
    fn folder(path: &str) -> &str {
        path.split_once('/').unwrap().0
    }
}

fn named() -> Named {
    let mut disk = Disk::new(&[
        ("p/a", TEXT),
        ("p/own", "only in p"),
        ("q/own", "this only in q"),
        ("r/c", TEXT),
        ("r/own", "and this in r"),
    ]);
    fs::hard_link(disk.at("p/a"), disk.at("q/b")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    let mut groups = disk.groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].members.len(), 2);
    groups[0].keep = disk.node("r/c");
    let is_told = |path: &&str| groups[0].members.contains(&disk.node(path));
    let told = ["p/a", "q/b"].into_iter().find(is_told).unwrap();
    let other = if told == "p/a" { "q/b" } else { "p/a" };
    Named {
        disk,
        groups,
        told,
        other,
    }
}

fn left_without(disk: &Disk, groups: &[Group], recycle: &[&str]) -> Vec<usize> {
    left_without_copy(&disk.win, &disk.plan(recycle, &[]), groups).unwrap()
}

#[test]
fn what_takes_another_name_of_a_member_takes_from_its_group() {
    let Named {
        disk,
        groups,
        told,
        other,
    } = named();
    for all in [[told, other, "r/c"], ["p", "q", "r"]] {
        assert_eq!(left_without(&disk, &groups, &all), [0]);
        // While one of the names stays there is a copy.
        for stays in 0..3 {
            let mut taken = all.to_vec();
            taken.remove(stays);
            assert_eq!(left_without(&disk, &groups, &taken), [0; 0]);
        }
    }
}

/// There a name says nothing about which file it is.
#[test]
fn where_ids_do_not_last_another_name_keeps_nothing() {
    let Named {
        mut disk,
        mut groups,
        told,
        ..
    } = named();
    disk.win.forget_lasting();
    disk.as_found(&mut groups);
    assert_eq!(left_without(&disk, &groups, &[told, "r/c"]), [0]);
}

/// Every name goes but the one that is chosen, between the review and the operation.
#[test]
fn another_name_of_a_member_goes_only_while_a_copy_is_on_the_disk() {
    for whole_folder in [true, false] {
        let Named {
            disk,
            groups,
            told,
            other,
        } = named();
        let item = if whole_folder {
            Named::folder(other)
        } else {
            other
        };
        let plan = disk.plan(&[item], &[]);
        fs::remove_file(disk.at(told)).unwrap();
        fs::remove_file(disk.at("r/c")).unwrap();

        let outcome = disk.operate(&plan, &groups);

        assert!(disk.at(other).exists(), "{:?}", outcome.results);
        no_copy_found(&outcome, 0);
    }
}

#[test]
fn another_name_of_a_member_is_freed_only_while_a_copy_is_on_the_disk() {
    for stays in [true, false] {
        let Named {
            disk,
            groups,
            told,
            other,
        } = named();
        let done = disk.operated(&disk.plan(&[Named::folder(other)], &[]), &groups);
        assert_eq!(in_bin(done.outcome()), 1);
        fs::remove_file(disk.at(told)).unwrap();
        if !stays {
            fs::remove_file(disk.at("r/c")).unwrap();
        }
        assert_eq!(deleted(&disk.free(done)), usize::from(stays));
    }
}

/// Its own content is under the other name, so nothing has to be read.
#[test]
fn a_chosen_member_goes_while_another_name_of_it_stays() {
    let Named {
        disk,
        groups,
        told,
        other,
    } = named();
    fs::remove_file(disk.at("r/c")).unwrap();

    let done = disk.operated(&disk.plan(&[told], &[]), &groups);

    assert_eq!(in_bin(done.outcome()), 1, "{:?}", done.outcome().results);
    // The other name still has to be there when the Bin is emptied of it.
    fs::remove_file(disk.at(other)).unwrap();
    assert_eq!(deleted(&disk.free(done)), 0);
}

#[test]
fn a_chosen_member_whose_other_name_is_gone_is_read_against_a_copy() {
    for copy_stays in [true, false] {
        let Named {
            disk,
            groups,
            told,
            other,
        } = named();
        let plan = disk.plan(&[told], &[]);
        fs::remove_file(disk.at(other)).unwrap();
        if !copy_stays {
            rewrite(&disk.at("r/c"));
        }

        let outcome = disk.operate(&plan, &groups);

        assert_eq!(in_bin(&outcome) == 1, copy_stays, "{:?}", outcome.results);
        assert_eq!(!disk.at(told).exists(), copy_stays);
        if !copy_stays {
            let why = withheld(&outcome, 0);
            assert!(matches!(why, Withheld::Kept(Mismatch::Changed)), "{why}");
        }
    }
}

#[test]
fn a_last_member_whose_other_name_is_gone_stays() {
    let Named {
        mut disk,
        mut groups,
        told,
        other,
    } = named();
    let copy = disk.node("r/c");
    fs::remove_file(disk.at("r/c")).unwrap();
    let file_id = disk.tree.file_id(copy);
    let change = Change::Remove { file_id };
    remove_gone(&mut groups, &disk.tree, &[], slice::from_ref(&change)).unwrap();
    disk.tree.apply(&[change]);
    assert_eq!(left_without(&disk, &groups, &[told]), [0; 0]);
    let plan = disk.plan(&[told], &[]);
    fs::remove_file(disk.at(other)).unwrap();

    let outcome = disk.operate(&plan, &groups);

    assert!(disk.at(told).exists(), "{:?}", outcome.results);
    no_copy_found(&outcome, 0);
}

/// The name that both needed is gone, and whichever comes first finds that out.
#[test]
fn neither_of_two_members_goes_once_the_name_that_was_to_stay_is_gone() {
    for told_first in [true, false] {
        let Named {
            disk,
            groups,
            told,
            other,
        } = named();
        let mut chosen = [told, "r/c"];
        if !told_first {
            chosen.reverse();
        }
        let plan = disk.plan(&chosen, &[]);
        fs::remove_file(disk.at(other)).unwrap();

        let outcome = disk.operate(&plan, &groups);

        assert_eq!(in_bin(&outcome), 0, "{:?}", outcome.results);
        assert!(disk.at(told).exists() && disk.at("r/c").exists());
    }
}

/// The only name that stays is not the one that the search tells.
#[test]
fn a_duplicate_is_read_against_another_name_of_a_member() {
    for spoiled in [false, true] {
        let Named {
            disk,
            groups,
            told,
            other,
        } = named();
        let plan = disk.plan(&[told, "r/c"], &[]);
        assert_eq!(
            left_without_copy(&disk.win, &plan, &groups).unwrap(),
            [0; 0]
        );
        if spoiled {
            rewrite(&disk.at(other));
        }

        let outcome = disk.operate(&plan, &groups);

        assert_eq!(!disk.at("r/c").exists(), !spoiled, "{:?}", outcome.results);
        assert!(disk.at(other).exists());
    }
}

#[test]
fn the_look_for_another_name_opens_no_more_than_it_needs() {
    let Named {
        disk,
        groups,
        told,
        other,
    } = named();
    let opened = opened(&disk, &groups, &[told]);
    assert!(opened.contains_key(other), "{opened:?}");
    assert!(!opened.contains_key("r/c"), "{opened:?}");
}

/// Set aside by the Bin, with what the disk has by then.
fn aside(chosen: impl Fn(&Named) -> Vec<&'static str>) -> (Named, Operated<PathBuf>) {
    let mut named = named();
    let chosen = chosen(&named);
    let refused: Vec<&str> = chosen
        .iter()
        .map(|path| path.rsplit('/').next().unwrap())
        .collect();
    let first = set_aside(&mut named.disk, &named.groups, &chosen, &refused);
    (named, first)
}

/// Takes one name of a file, or a file with one name, off the disk and out of the tree.
fn lose(disk: &mut Disk, path: &str) {
    fs::remove_file(disk.at(path)).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
}

#[test]
fn a_second_review_knows_every_name_of_a_member() {
    let (named, first) = aside(|named| vec![Named::folder(named.other)]);
    let Named {
        mut disk,
        told,
        other,
        ..
    } = named;
    assert_eq!(lost(&review(&disk, &first)), [[""; 0]; 0]);
    lose(&mut disk, "r/c");
    let plan = review(&disk, &first);
    assert_eq!(lost(&plan), [[""; 0]; 0], "one name stays");
    fs::remove_file(disk.at(told)).unwrap();
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(disk.at(other).exists(), "{done:?}");
    no_copy_found(&done, 0);
    lose_from_the_tree(&mut disk);
    let folder = Named::folder(other);
    assert_eq!(lost(&review(&disk, &first)), [[folder]]);
}

fn lose_from_the_tree(disk: &mut Disk) {
    (disk.tree, disk.win) = disk.scanned_again();
}

#[test]
fn in_a_second_review_a_member_goes_while_another_name_of_it_stays() {
    for stays in [true, false] {
        let (named, first) = aside(|named| vec![named.told]);
        let Named {
            mut disk,
            told,
            other,
            ..
        } = named;
        lose(&mut disk, "r/c");
        let plan = review(&disk, &first);
        assert_eq!(lost(&plan), [[""; 0]; 0]);
        if !stays {
            fs::remove_file(disk.at(other)).unwrap();
        }
        let progress = Progress::default();

        let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

        assert_eq!(!disk.at(told).exists(), stays, "{done:?}");
        if !stays {
            no_copy_found(&done, 0);
        }
    }
}

/// Moves what is at `path` to the Bin, and brings the groups and the tree up to date.
fn recycled(disk: &mut Disk, groups: &mut [Group], path: &str) {
    let done = disk.operated(&disk.plan(&[path], &[]), groups);
    assert_eq!(in_bin(done.outcome()), 1, "{:?}", done.outcome().results);
    remove_gone(groups, &disk.tree, &[], &done.outcome().changes).unwrap();
    disk.tree.apply(&done.outcome().changes);
}

/// The first operation takes the name that the search tells; the content is then under the other
/// one alone.
#[test]
fn a_file_of_which_a_name_stays_is_still_a_member_for_the_next_operation() {
    for whole_folder in [true, false] {
        let Named {
            mut disk,
            mut groups,
            told,
            other,
        } = named();
        let item = if whole_folder {
            Named::folder(other)
        } else {
            other
        };
        recycled(&mut disk, &mut groups, told);
        assert_eq!(left_without(&disk, &groups, &[item]), [0; 0]);
        let plan = disk.plan(&[item], &[]);
        fs::remove_file(disk.at("r/c")).unwrap();

        let outcome = disk.operate(&plan, &groups);

        assert!(disk.at(other).exists(), "{:?}", outcome.results);
        match whole_folder {
            true => no_copy_found(&outcome, 0),
            false => {
                let why = withheld(&outcome, 0);
                assert!(matches!(why, Withheld::Kept(Mismatch::Missing)), "{why}");
            }
        }
        let file_id = disk.tree.file_id(disk.node("r/c"));
        disk.tree.apply(&[Change::Remove { file_id }]);
        assert_eq!(left_without(&disk, &groups, &[item]), [0]);
    }
}

#[test]
fn the_last_copy_is_the_name_that_is_left_after_two_operations() {
    let Named {
        mut disk,
        mut groups,
        told,
        other,
    } = named();
    recycled(&mut disk, &mut groups, told);
    assert_eq!(left_without(&disk, &groups, &["r/c"]), [0; 0]);
    recycled(&mut disk, &mut groups, "r/c");
    for item in [other, Named::folder(other)] {
        assert_eq!(left_without(&disk, &groups, &[item]), [0]);
    }
}

/// So the user is told to try again, and not that the plan takes every copy.
#[test]
fn a_name_that_was_in_use_for_one_member_is_asked_for_by_the_next() {
    let Named {
        disk,
        groups,
        told,
        other,
    } = named();
    let plan = disk.plan(&[told, "r/c"], &[]);
    let mut stand = disk.stand(&[], &[]);
    stand.closed = Some((other, Failure::InUse));
    let (archives, progress) = (Archives::default(), Progress::default());

    let outcome = disk.operate_on(&plan, &stand, &archives, &groups, &progress);

    assert_eq!(in_bin(&outcome), 0, "{:?}", outcome.results);
    for (index, item) in plan.items().iter().enumerate() {
        let why = withheld(&outcome, index);
        let again = match item.node == disk.node(told) {
            true => matches!(why, Withheld::CopyUnread { .. }),
            false => matches!(why, Withheld::Kept(Mismatch::Io(_))),
        };
        assert!(again, "{why}");
    }
}

/// Made after the operation, so no note of it has this name.
#[test]
fn a_second_review_counts_a_name_that_is_new() {
    let mut disk = Disk::new(&[
        ("p/a", TEXT),
        ("p/own", "only in p"),
        ("r/c", TEXT),
        ("r/own", "and this in r"),
        ("s/own", "one more"),
    ]);
    let groups = disk.groups();
    let first = set_aside(&mut disk, &groups, &["p/a"], &["a"]);
    fs::hard_link(disk.at("p/a"), disk.at("s/new")).unwrap();
    lose(&mut disk, "r/c");
    let plan = review(&disk, &first);
    assert_eq!(lost(&plan), [[""; 0]; 0]);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(!disk.at("p/a").exists(), "{done:?}");
    assert!(disk.at("s/new").exists());
}

/// What is in the Bin is still a name of its file, and no such file is zipped.
fn empty_bin(disk: &Disk) {
    let bin = disk.temp.path().join("bin");
    fs::remove_dir_all(&bin).unwrap();
    fs::create_dir(&bin).unwrap();
}

/// Its folder can be zipped once the file has only this name. The archive then stands for the other
/// copy, and has to be of the very file that was looked at.
#[test]
fn the_name_that_is_left_stands_for_a_copy_from_the_archive_of_its_folder() {
    for archive_stays in [true, false] {
        let Named {
            mut disk,
            mut groups,
            told,
            other,
        } = named();
        let zipped = Named::folder(other);
        let both = disk.plan(&["r"], &[zipped]);
        assert_eq!(both.items().len(), 1, "a file with two names is not zipped");
        recycled(&mut disk, &mut groups, told);
        empty_bin(&disk);
        let plan = disk.plan(&["r"], &[zipped]);
        assert_eq!(plan.items().len(), 2);
        assert_eq!(
            left_without_copy(&disk.win, &plan, &groups).unwrap(),
            [0; 0]
        );

        let done = disk.operated(&plan, &groups);

        assert_eq!(in_bin(done.outcome()), 2, "{:?}", done.outcome().results);
        let archive = disk.at(&format!("{zipped}.zip"));
        if !archive_stays {
            fs::remove_file(archive).unwrap();
        }
        let freed = disk.free(done);
        let all = if archive_stays { 2 } else { 0 };
        assert_eq!(deleted(&freed), all, "{:?}", freed.results);
    }
}

/// A zip needs no copy, and the member in it is none for one that is chosen itself.
#[test]
fn a_member_in_a_folder_to_be_zipped_keeps_a_chosen_one_only_by_another_name() {
    for name_stays in [true, false] {
        let Named {
            mut disk,
            mut groups,
            told,
            other,
        } = named();
        if !name_stays {
            recycled(&mut disk, &mut groups, other);
            empty_bin(&disk);
        }
        let item = if name_stays { told } else { "r/c" };
        let zip = if name_stays { "r" } else { Named::folder(told) };
        let plan = disk.plan(&[item], &[zip]);
        assert_eq!(plan.items().len(), 2);

        let outcome = disk.operate(&plan, &groups);

        assert_eq!(!disk.at(item).exists(), name_stays, "{:?}", outcome.results);
        assert!(
            !disk.at(zip).exists(),
            "{name_stays}: {:?}",
            outcome.results
        );
        if !name_stays {
            let index = plan.items().iter().position(|i| i.node == disk.node(item));
            let why = withheld(&outcome, index.unwrap());
            assert!(matches!(why, Withheld::NoCopyStays), "{why}");
        }
    }
}
