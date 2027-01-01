//! What lies in a Bin goes when that is emptied, so it is no copy, whatever the tree has there.
//! The Bin here is a plain folder of its name in the scan.

use gigasift_core::change::{OwnedLink, OwnedRecord};

use super::forgood::{delete, lost, review, set_aside, with};
use super::holders::opened;
use super::*;
use crate::junction::turn_into_junction;

/// The last as in the scan of a share, which does not tell where a volume starts.
const BINS: [&str; 3] = ["$Recycle.Bin", "$RECYCLE.BIN", "vol/$recycle.bin"];

/// Three files with one content, each in a folder with more, and what is in the Bin at first.
fn with_a_bin(bin: &str) -> Disk {
    let own = format!("{bin}/S-1/desktop.ini");
    Disk::new(&[
        ("p/a", TEXT),
        ("p/own", "only in p"),
        ("q/own", "this only in q"),
        ("r/c", TEXT),
        ("r/own", "and this in r"),
        (&own, "of the Bin"),
    ])
}

/// The same with `q/b` as another name of `p/a`.
fn with_two_names(bin: &str) -> Disk {
    let mut disk = with_a_bin(bin);
    fs::hard_link(disk.at("p/a"), disk.at("q/b")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    disk
}

/// Where the Bin has what is deleted.
fn there(bin: &str) -> String {
    format!("{bin}/S-1/$R1")
}

/// The tree gets what is at `node` with these names, the first one first.
fn tell(disk: &mut Disk, node: NodeId, names: &[&str]) {
    let own = disk.tree.own(node);
    let folder = disk.tree.flags(node).contains(Flags::DIRECTORY);
    let links = names.iter().map(|path| {
        let (above, name) = path.rsplit_once('/').unwrap();
        OwnedLink {
            parent_id: disk.tree.file_id(disk.node(above)),
            name: name.as_bytes().to_vec(),
        }
    });
    let record = OwnedRecord {
        file_id: disk.tree.file_id(node),
        links: links.collect(),
        logical: own.logical,
        allocated: own.allocated,
        modified: own.modified,
        flags: if folder {
            Flags::DIRECTORY
        } else {
            Flags::default()
        },
    };
    disk.tree.apply(&[Change::Set(record)]);
}

/// What Explorer does to delete something, and a refresh of the tree after that.
fn deleted_in_explorer(disk: &mut Disk, path: &str, bin: &str) {
    let node = disk.node(path);
    fs::rename(disk.at(path), disk.at(&there(bin))).unwrap();
    tell(disk, node, &[&there(bin)]);
}

/// Moves `path` to the Bin and brings the groups and the tree up to date.
fn recycled(disk: &mut Disk, groups: &mut [Group], path: &str, bin: &str) {
    let done = disk.operated(&disk.plan(&[path], &[]), groups);
    assert_eq!(in_bin(done.outcome()), 1, "{:?}", done.outcome().results);
    remove_gone(groups, &disk.tree, &[], &done.outcome().changes).unwrap();
    disk.tree.apply(&done.outcome().changes);
    // The stand-in has a Bin of its own.
    fs::hard_link(disk.temp.path().join("bin/0"), disk.at(&there(bin))).unwrap();
}

fn left_without(disk: &Disk, groups: &[Group], recycle: &[&str]) -> Vec<usize> {
    left_without_copy(&disk.win, &disk.plan(recycle, &[]), groups).unwrap()
}

/// The folders that network disks make for what was deleted over the network.
const OF_A_NETWORK_DISK: [&str; 4] = ["#recycle", "vol/@Recycle", "vol/.recycle", "trashbox"];

#[test]
fn on_a_share_what_a_network_disk_recycled_is_no_copy() {
    for bin in OF_A_NETWORK_DISK {
        for shared in [true, false] {
            let mut disk = with_two_names(bin);
            let mut groups = disk.groups();
            recycled(&mut disk, &mut groups, "p/a", bin);
            let file = disk.node("q/b");
            tell(&mut disk, file, &["q/b", &there(bin)]);
            disk.win.shared = shared;

            let left = left_without(&disk, &groups, &["q/b", "r/c"]);

            // On this computer it is a folder that somebody made, and what is there stays.
            let told: &[usize] = if shared { &[0] } else { &[] };
            assert_eq!(left, told, "{bin} {shared}");
        }
    }
}

/// This computer asked through its own administrative share, which stands for a server here.
#[test]
fn a_share_is_told_from_what_its_folder_is_opened_as() {
    let temp = TempDir::new().unwrap();
    fs::create_dir_all(temp.path().join("@Recycle/a")).unwrap();
    fs::create_dir(temp.path().join("work")).unwrap();
    let spelled = temp.path().to_str().unwrap();
    let (drive, rest) = spelled.split_once(r":\").unwrap();
    let shared = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
    // Administrative shares are closed to unelevated users on a normal setup.
    if fs::metadata(&shared).is_err() {
        eprintln!("skipped: {} is not accessible", shared.display());
        return;
    }
    for (folder, binned) in [(r"@Recycle\a", true), ("work", false)] {
        let root = shared.join(folder);
        let scanner = WalkScanner {
            root: root.clone(),
            threads: 1,
        };
        let scan = scanner.scan(&Progress::default()).unwrap();

        let win = WinPlatform::new(&root, &scan.tree, scan.meta.volume_id, scan.method).unwrap();

        assert!(win.shared, "{folder}");
        assert_eq!(win.binned, binned, "{folder}");
        let (opened, _) = crate::act::item::open_root(&crate::walk::verbatim(&root)).unwrap();
        let place = String::from_utf16(&crate::act::item::place_of(&opened).unwrap()).unwrap();
        let start = format!(r"\localhost\{drive}$\").to_lowercase();
        assert!(place.to_lowercase().starts_with(&start), "{place}");
    }
}

#[test]
fn a_name_in_the_bin_is_no_copy() {
    for bin in BINS {
        for bin_first in [true, false] {
            let mut disk = with_two_names(bin);
            let mut groups = disk.groups();
            recycled(&mut disk, &mut groups, "p/a", bin);
            let mut names = ["q/b", &there(bin)];
            if bin_first {
                names.reverse();
            }
            let file = disk.node("q/b");
            tell(&mut disk, file, &names);

            for all in [["q/b", "r/c"], ["q", "r"], ["q", "r/c"]] {
                assert_eq!(left_without(&disk, &groups, &all), [0], "{names:?} {all:?}");
            }
            for one in ["q/b", "r/c", "q", "r"] {
                assert_eq!(left_without(&disk, &groups, &[one]), [0; 0], "{names:?}");
            }
            let outcome = disk.operate(&disk.plan(&["q/b", "r/c"], &[]), &groups);
            let stays = ["q/b", "r/c"].iter().any(|path| disk.at(path).exists());
            assert!(stays, "{names:?}: {:?}", outcome.results);
        }
    }
}

/// The search told the name that is in the Bin by now, and the file has one outside.
#[test]
fn a_member_in_the_bin_is_a_copy_by_its_name_outside() {
    let bin = BINS[0];
    for spoiled in [false, true] {
        let mut disk = with_two_names(bin);
        let groups = disk.groups();
        let member = |path: &&str| groups[0].members.contains(&disk.node(path));
        let told = ["p/a", "q/b"].into_iter().find(member).unwrap();
        let other = if told == "p/a" { "q/b" } else { "p/a" };
        let node = disk.node(told);
        fs::rename(disk.at(told), disk.at(&there(bin))).unwrap();
        tell(&mut disk, node, &[&there(bin), other]);
        assert_eq!(left_without(&disk, &groups, &["r/c"]), [0; 0]);
        assert_eq!(left_without(&disk, &groups, &["r/c", other]), [0]);
        let plan = disk.plan(&["r/c"], &[]);
        if spoiled {
            fs::remove_file(disk.at(other)).unwrap();
        }

        let outcome = disk.operate(&plan, &groups);

        assert_eq!(disk.at("r/c").exists(), spoiled, "{:?}", outcome.results);
    }
}

#[test]
fn a_member_that_is_in_the_bin_is_told_as_gone() {
    for bin in BINS {
        for item in ["p/a", "p"] {
            let mut disk = with_a_bin(bin);
            let groups = disk.groups();
            deleted_in_explorer(&mut disk, "r/c", bin);
            assert_eq!(left_without(&disk, &groups, &[item]), [0], "{bin}");

            let outcome = disk.operate(&disk.plan(&[item], &[]), &groups);

            assert_eq!(in_bin(&outcome), 1, "{bin}: {:?}", outcome.results);
        }
    }
}

#[test]
fn a_folder_that_is_in_the_bin_is_no_copy() {
    let bin = BINS[0];
    let own = format!("{bin}/S-1/desktop.ini");
    let mut disk = Disk::new(&[
        ("p/dir/x", TEXT),
        ("p/dir/y", "one more in both"),
        ("p/own", "only in p"),
        ("q/dir/x", TEXT),
        ("q/dir/y", "one more in both"),
        (&own, "of the Bin"),
    ]);
    let groups = disk.groups();
    assert_eq!(groups.len(), 1);
    deleted_in_explorer(&mut disk, "q/dir", bin);
    for item in ["p/dir", "p", "p/dir/x"] {
        assert_eq!(left_without(&disk, &groups, &[item]), [0], "{item}");
    }
}

/// Also if it is the copy to keep.
#[test]
fn nothing_is_read_against_what_is_in_the_bin() {
    let bin = BINS[0];
    for copy_stays in [true, false] {
        let mut disk = with_a_bin(bin);
        fs::write(disk.at("q/b"), TEXT).unwrap();
        (disk.tree, disk.win) = disk.scanned_again();
        let mut groups = disk.groups();
        groups[0].keep = disk.node("q/b");
        deleted_in_explorer(&mut disk, "q/b", bin);
        assert_eq!(left_without(&disk, &groups, &["p/a"]), [0; 0]);
        if copy_stays {
            let opened = opened(&disk, &groups, &["p/a"]);
            assert!(opened.contains_key("r/c"), "{opened:?}");
            assert!(!opened.contains_key(&there(bin)), "{opened:?}");
            continue;
        }
        for item in ["p/a", "p"] {
            let plan = disk.plan(&[item], &[]);
            _ = fs::remove_file(disk.at("r/c"));
            let outcome = disk.operate(&plan, &groups);
            assert_eq!(in_bin(&outcome), 0, "{:?}", outcome.results);
        }
    }
}

/// It can only be chosen in a folder that no volume has at its root.
#[test]
fn what_is_in_the_bin_goes_only_for_a_copy_outside() {
    let bin = BINS[2];
    let mut disk = with_a_bin(bin);
    let groups = disk.groups();
    deleted_in_explorer(&mut disk, "r/c", bin);
    let binned = there(bin);
    assert_eq!(left_without(&disk, &groups, &[&binned]), [0; 0]);
    let both = disk.plan(&[&binned, "p/a"], &[]);
    assert_eq!(left_without_copy(&disk.win, &both, &groups).unwrap(), [0]);

    let outcome = disk.operate(&both, &groups);

    let index = both
        .items()
        .iter()
        .position(|i| i.node == disk.node(&binned));
    let why = withheld(&outcome, index.unwrap());
    assert!(matches!(why, Withheld::NoCopyStays), "{why}");
}

#[test]
fn a_second_review_counts_no_name_in_the_bin() {
    for bin in BINS {
        let mut disk = with_two_names(bin);
        let groups = disk.groups();
        let first = set_aside(&mut disk, &groups, &["q/b", "p"], &["p"]);
        assert!(!disk.at("q/b").exists() && disk.at("p/a").exists());
        fs::hard_link(disk.temp.path().join("bin/0"), disk.at(&there(bin))).unwrap();
        (disk.tree, disk.win) = disk.scanned_again();
        assert_eq!(lost(&review(&disk, &first)), [[""; 0]; 0]);
        fs::remove_file(disk.at("r/c")).unwrap();
        (disk.tree, disk.win) = disk.scanned_again();

        assert_eq!(lost(&review(&disk, &first)), [["p"]], "{bin}");
    }
}

/// The member was in the Bin already when the operation noted where each is.
#[test]
fn a_second_review_counts_no_member_in_the_bin() {
    let bin = BINS[0];
    let mut disk = with_a_bin(bin);
    fs::write(disk.at("q/b"), TEXT).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    let groups = disk.groups();
    deleted_in_explorer(&mut disk, "q/b", bin);
    let first = set_aside(&mut disk, &groups, &["p/a"], &["a"]);
    assert_eq!(lost(&review(&disk, &first)), [[""; 0]; 0]);
    fs::remove_file(disk.at("r/c")).unwrap();
    (disk.tree, disk.win) = disk.scanned_again();
    let plan = review(&disk, &first);
    assert_eq!(lost(&plan), [["p/a"]]);
    let progress = Progress::default();

    let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

    assert!(!disk.at("p/a").exists(), "{:?}", done.results);
}

/// Refused while the one in the Bin is there, it could never go.
#[test]
fn an_item_that_changed_is_not_refused_for_a_copy_in_the_bin() {
    for bin in [BINS[2], "vol/any other"] {
        let mut disk = Disk::new(&[("p/a", TEXT), (&there(bin), TEXT)]);
        disk.win.forget_lasting();
        let groups = disk.groups();
        let first = set_aside(&mut disk, &groups, &["p/a"], &["a"]);
        fs::hard_link(disk.at("p/a"), disk.at("0")).unwrap();
        (disk.tree, disk.win) = disk.scanned_again();
        disk.win.forget_lasting();
        let plan = review(&disk, &first);
        assert_eq!(lost(&plan), [["p/a"]]);
        let progress = Progress::default();

        let done = delete(&disk, plan, with(&disk, &progress)).unwrap();

        let goes = bin == BINS[2];
        assert_eq!(!disk.at("p/a").exists(), goes, "{:?}", done.results);
    }
}

#[test]
fn nothing_is_freed_for_a_copy_that_went_to_the_bin() {
    let bin = BINS[0];
    for item in ["p/a", "p"] {
        let disk = with_a_bin(bin);
        let done = disk.operated(&disk.plan(&[item], &[]), &disk.groups());
        assert_eq!(in_bin(done.outcome()), 1);
        fs::rename(disk.at("r/c"), disk.at(&there(bin))).unwrap();
        assert_eq!(deleted(&disk.free(done)), 0, "{item}");
    }
}

/// Of a folder in the Bin the tree does not say so if a link leads to it.
#[test]
fn in_a_scan_inside_the_bin_nothing_is_a_copy() {
    for link in [false, true] {
        let temp = TempDir::new().unwrap();
        let folder = temp.path().join("$RECYCLE.BIN").join("S-1");
        fs::create_dir_all(&folder).unwrap();
        for name in ["one", "two"] {
            fs::write(folder.join(name), TEXT).unwrap();
        }
        let mut root = folder.clone();
        if link {
            root = temp.path().join("link");
            fs::create_dir(&root).unwrap();
            turn_into_junction(&root, &folder);
        }
        let scan = scan(&root);
        let tree = scan.tree;
        let win = WinPlatform::new(&root, &tree, scan.meta.volume_id, scan.method).unwrap();
        let options = Options {
            min_size: 1,
            ..Options::default()
        };
        let source = DupeSource::new(&win, &tree);
        let found = find(&tree, &source, &options, &[], &Progress::default()).unwrap();
        assert_eq!(found.groups.len(), 1);
        let request = Request {
            node: found.groups[0].members[0],
            choice: Choice::Recycle,
        };
        let plan = Plan::new(&Guard::new(&tree, &[]).unwrap(), &[request]);
        let lost = left_without_copy(&win, &plan, &found.groups).unwrap();
        assert_eq!(lost, [0], "{link}");
    }
}

/// The folder of the tests is on the system drive, which has a Bin. Only its kind and settings
/// are read.
#[test]
fn a_fixed_disk_of_this_pc_has_a_bin() {
    let disk = Disk::new(&[("a", TEXT)]);

    assert!(disk.win.has_bin());
}
