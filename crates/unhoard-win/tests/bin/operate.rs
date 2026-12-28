//! `operate` and `free`, as the program calls them, on the Bin of the virtual disk. The log is
//! the one of the user of the runner.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use unhoard_actions::{
    Action, Choice, Ending, Guard, Irrevocable, Logged, Outcome, Place, PlaceKind, Plan, Reason,
    Request, Skip, Status, read_journal,
};
use unhoard_core::record::Flags;
use unhoard_core::scan::{Progress, ScanOutcome, Scanner};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{Group, Options, find};
use unhoard_win::act::{
    DupeSource, Receipt, Step, WinPlatform, Withheld, at, free, journal_path, left_without_copy,
    operate, use_the_bin,
};
use unhoard_win::walk::WalkScanner;

use super::*;
use crate::setup::make_old;

fn scan(folder: &Path) -> ScanOutcome {
    let scanner = WalkScanner {
        root: folder.to_path_buf(),
        threads: 1,
    };
    scanner.scan(&Progress::default()).unwrap()
}

/// A folder of the disk, scanned.
struct Scanned {
    folder: PathBuf,
    platform: WinPlatform,
    tree: Tree,
}

impl Scanned {
    /// Whoever has a [`Disk`] knows that it is the virtual one.
    fn new(_: &Disk, folder: &Path) -> Self {
        use_the_bin();
        let scan = scan(folder);
        let volume = scan.meta.volume_id;
        Self {
            folder: folder.to_path_buf(),
            platform: WinPlatform::new(folder, &scan.tree, volume, scan.method).unwrap(),
            tree: scan.tree,
        }
    }

    fn node(&self, below: &str) -> NodeId {
        below.split('/').fold(self.tree.root(), |parent, name| {
            let mut children = self.tree.children(parent);
            children
                .find(|&child| self.tree.name(child) == name.as_bytes())
                .unwrap_or_else(|| panic!("{below}"))
        })
    }

    fn at(&self, below: &str) -> PathBuf {
        below
            .split('/')
            .fold(self.folder.clone(), |path, name| path.join(name))
    }

    /// The groups of files with one content.
    fn groups(&self) -> Vec<Group> {
        let source = DupeSource::new(&self.platform, &self.tree);
        let options = Options {
            min_size: 1,
            ..Options::default()
        };
        let progress = Progress::default();
        let report = find(&self.tree, &source, &options, &[], &progress).unwrap();
        report.groups
    }

    /// The member of the group of `file` that the finder would leave alone, and the other.
    fn kept_and_other<'n>(&self, groups: &[Group], files: [&'n str; 2]) -> (&'n str, &'n str) {
        let [first, second] = files.map(|file| self.node(file));
        let group = groups.iter().find(|group| {
            group.members.len() == 2
                && [first, second]
                    .iter()
                    .all(|node| group.members.contains(node))
        });
        match group.unwrap_or_else(|| panic!("{files:?}")).keep == second {
            true => (files[1], files[0]),
            false => (files[0], files[1]),
        }
    }

    /// That the tree, brought up to date, is what a new scan finds, leaving out what lies at
    /// `unsure`, of which the outcome says that it is to be read again.
    #[track_caller]
    fn assert_agrees(&mut self, outcome: &Outcome<Receipt>, unsure: &[&str]) {
        let left: BTreeSet<Vec<String>> = outcome.rescan.iter().map(|path| below(path)).collect();
        let unsure: Vec<Vec<String>> = unsure
            .iter()
            .map(|path| path.split('/').map(str::to_owned).collect())
            .collect();
        for path in &unsure {
            assert!(left.contains(path), "{path:?} not in {left:?}");
        }
        self.tree.apply(&outcome.changes);
        let fresh = scan(&self.folder).tree;
        assert_eq!(listing(&self.tree, &unsure), listing(&fresh, &unsure));
    }

    /// What the log says of the operations on this folder, by the path below it.
    fn logged(&self) -> Vec<(String, Logged)> {
        let history = read_journal(&journal_path().unwrap()).unwrap();
        assert_eq!(history.damaged, 0);
        let root = self.tree.name(self.tree.root());
        let operations = history.operations.into_iter();
        operations
            .filter(|logged| logged.path.first().is_some_and(|first| first == root))
            .map(|logged| (below(&logged.path).join("/"), logged))
            .collect()
    }
}

/// The names of a path, without that of the root.
fn below(path: &[Vec<u8>]) -> Vec<String> {
    let names = path.iter().skip(1);
    names
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect()
}

/// Kind and size of every entry below the root.
fn listing(tree: &Tree, unsure: &[Vec<String>]) -> BTreeMap<Vec<String>, (bool, u64)> {
    let mut found = BTreeMap::new();
    let mut to_visit = vec![tree.root()];
    while let Some(node) = to_visit.pop() {
        to_visit.extend(tree.children(node));
        let path: Vec<Vec<u8>> = tree.path(node).iter().map(|name| name.to_vec()).collect();
        let path = below(&path);
        if node == tree.root() || unsure.iter().any(|left| path.starts_with(left)) {
            continue;
        }
        let folder = tree.flags(node).contains(Flags::DIRECTORY);
        let logical = if folder { 0 } else { tree.own(node).logical };
        found.insert(path, (folder, logical));
    }
    found
}

/// Of what is at a path and below it, by the rest of the path: content, and when it was made and
/// last written.
fn snapshot(path: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime, SystemTime)> {
    let mut found = BTreeMap::new();
    let mut to_do = vec![PathBuf::new()];
    while let Some(below) = to_do.pop() {
        let path = match below.as_os_str().is_empty() {
            true => path.to_path_buf(),
            false => path.join(&below),
        };
        let data = fs::symlink_metadata(&path).unwrap();
        let mut bytes = Vec::new();
        if data.is_dir() {
            let entries = fs::read_dir(&path).unwrap();
            to_do.extend(entries.map(|entry| below.join(entry.unwrap().file_name())));
        } else {
            bytes = fs::read(&path).unwrap();
        }
        let times = (data.created().unwrap(), data.modified().unwrap());
        found.insert(below, (bytes, times.0, times.1));
    }
    found
}

/// The Bin, by path: the content of each file.
fn bin_now(disk: &Disk) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut to_do = vec![disk.bin()];
    while let Some(path) = to_do.pop() {
        if path.is_dir() {
            let entries = fs::read_dir(&path).unwrap();
            to_do.extend(entries.map(|entry| entry.unwrap().path()));
            found.insert(path, Vec::new());
        } else {
            let bytes = fs::read(&path).unwrap();
            found.insert(path, bytes);
        }
    }
    found
}

/// Writes a file of `size` bytes made of its own name, written an hour ago.
fn written(path: PathBuf, size: usize) -> PathBuf {
    let name = path.file_name().unwrap().to_str().unwrap();
    let bytes: Vec<u8> = name.bytes().cycle().take(size).collect();
    fs::write(&path, bytes).unwrap();
    make_old(&path);
    path
}

/// The files and folders of a mixed selection.
fn selection(folder: &Path) {
    written(folder.join("single.txt"), 100_000);
    let full = directory(folder.join("folder"));
    written(full.join("one.txt"), 100_000);
    written(directory(full.join("inner")).join("two.txt"), 20);
    let zipped = directory(folder.join("zipped"));
    written(zipped.join("three.txt"), 100_000);
    written(directory(zipped.join("inner")).join("four.txt"), 40);
    // Two pairs of files with one content each.
    for (pair, size) in [(b'a', 70_000), (b'b', 80_000)] {
        for number in [1, 2] {
            let file = folder.join(format!("{}{number}.bin", char::from(pair)));
            fs::write(&file, vec![pair; size]).unwrap();
            make_old(&file);
        }
    }
}

fn status<'o>(plan: &Plan<'_>, outcome: &'o Outcome<Receipt>, node: NodeId) -> &'o Status {
    let index = plan.items().iter().position(|item| item.node == node);
    &outcome.results[index.expect("not in the plan")].status
}

/// How an item ended, as the operation tells it and as the log does.
fn said(status: &Status) -> &'static str {
    match status {
        Status::InBin => "in the Bin",
        Status::Deleted => "deleted",
        Status::Skipped(_) => "skipped",
        _ => panic!("{status:?}"),
    }
}

fn recorded(ending: &Ending) -> &'static str {
    match ending {
        Ending::InBin => "in the Bin",
        Ending::Deleted => "deleted",
        Ending::Skipped(_) => "skipped",
        _ => panic!("{ending:?}"),
    }
}

#[track_caller]
fn withheld(status: &Status) -> &Withheld {
    let Status::Skipped(Skip::Refused(error)) = status else {
        panic!("{status:?}");
    };
    error.downcast_ref().expect("a reason of the check")
}

/// File, folder, folder to zip, duplicates, a protected place and items changed since the scan:
/// what is carried out, the tree, the log, and what is then freed. exFAT keeps no time of the
/// last change and no lasting ids: nothing is zipped there and nothing freed.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_mixed_selection_is_carried_out_logged_and_freed() {
    let disk = Disk::new();
    let folder = disk.folder();
    selection(&folder);
    let locked = directory(folder.join("locked"));
    written(locked.join("kept.txt"), 10);
    written(folder.join("changed.txt"), 30);
    // One of the Bin that is not of this operation.
    let older = written(folder.join("older.txt"), 50);
    recycle(&older, USUAL, "refuse");
    assert!(!there(&older));

    let mut scanned = Scanned::new(&disk, &folder);
    let groups = scanned.groups();
    let (a_kept, a) = scanned.kept_and_other(&groups, ["a1.bin", "a2.bin"]);
    let (b_kept, b) = scanned.kept_and_other(&groups, ["b1.bin", "b2.bin"]);
    fs::write(scanned.at("changed.txt"), "another length altogether").unwrap();
    // Same length and date: only reading it tells.
    let copy = scanned.at(b_kept);
    let date = fs::metadata(&copy).unwrap().modified().unwrap();
    fs::write(&copy, vec![b'x'; 80_000]).unwrap();
    let writable = OpenOptions::new().write(true).open(&copy).unwrap();
    writable.set_modified(date).unwrap();
    drop(writable);

    let chosen = [
        "single.txt",
        "folder",
        "zipped",
        a,
        b,
        "locked",
        "changed.txt",
    ];
    let requests: Vec<_> = chosen
        .iter()
        .map(|&path| Request {
            node: scanned.node(path),
            choice: match path {
                "zipped" => Choice::Zip { archive: 1_000 },
                _ => Choice::Recycle,
            },
        })
        .collect();
    let place = Place {
        node: scanned.node("locked"),
        kind: PlaceKind::Locked,
    };
    let guard = Guard::new(&scanned.tree, &[place]).unwrap();
    let plan = Plan::new(&guard, &requests);
    let refused: Vec<_> = plan.refused().iter().map(|refused| refused.node).collect();
    assert_eq!(refused, [scanned.node("locked")]);
    assert!(matches!(plan.refused()[0].reason, Reason::Guard(_)));
    assert_eq!(plan.items().len(), 6);
    assert!(left_without_copy(&plan, &groups).is_empty());

    let before: BTreeMap<_, _> = chosen
        .map(|path| (path, snapshot(&scanned.at(path))))
        .into();
    let operated = operate(&scanned.platform, &plan, &groups, &Progress::default()).unwrap();
    let outcome = operated.outcome();

    let exfat = disk.file_system == "exFAT";
    let moved = |path| matches!(status(&plan, outcome, scanned.node(path)), Status::InBin);
    for path in ["single.txt", "folder", a] {
        assert!(moved(path), "{path}: {:?}", outcome.results);
        assert!(!there(&scanned.at(path)), "{path}");
    }
    assert!(there(&scanned.at(a_kept)));
    let changed = status(&plan, outcome, scanned.node("changed.txt"));
    assert!(
        matches!(changed, Status::Skipped(Skip::Changed)),
        "{changed:?}"
    );
    let copy_differs = withheld(status(&plan, outcome, scanned.node(b)));
    assert!(
        matches!(copy_differs, Withheld::Kept(_)),
        "{copy_differs:?}"
    );
    let archive = operated.archive(&scanned.tree.path(scanned.node("zipped")));
    if exfat {
        let why = withheld(status(&plan, outcome, scanned.node("zipped")));
        assert!(matches!(why, Withheld::Unverifiable(_)), "{why:?}");
        assert!(snapshot(&scanned.at("zipped")) == before["zipped"]);
        assert_eq!((archive, there(&scanned.at("zipped.zip"))), (None, false));
    } else {
        assert!(moved("zipped"), "{:?}", outcome.results);
        assert_eq!(archive, Some(scanned.at("zipped.zip")));
        assert!(there(&scanned.at("zipped.zip")) && !there(&scanned.at("zipped")));
    }
    for path in [b, "locked", "changed.txt"] {
        assert!(snapshot(&scanned.at(path)) == before[path], "{path}");
    }

    // Every item of the plan, and how it ended.
    let ran: Vec<_> = plan
        .items()
        .iter()
        .zip(&outcome.results)
        .map(|(item, done)| {
            let names = scanned.tree.path(item.node);
            let names: Vec<_> = names.iter().map(|name| name.to_vec()).collect();
            (below(&names).join("/"), item.action, said(&done.status))
        })
        .collect();
    let log = |logged: &[(String, Logged)]| -> Vec<_> {
        let entries = logged.iter().map(|(path, logged)| {
            assert!(logged.ended.is_some(), "{path}");
            let ending = logged.ending.as_ref().expect("an ending");
            (path.clone(), logged.action, recorded(ending))
        });
        entries.collect()
    };
    assert_eq!(log(&scanned.logged()), ran);

    let receipts = outcome.bin.items().iter();
    let found_again: Vec<_> = receipts.map(|item| item.receipt().is_some()).collect();
    let in_bin = if exfat { 3 } else { 4 };
    assert_eq!(found_again, vec![!exfat; in_bin]);
    let after = bin_now(&disk);

    let released = free(
        &scanned.platform,
        operated,
        Irrevocable::confirmed_by_user(),
        &Progress::default(),
    );

    assert_eq!(released.results.len(), in_bin);
    assert!(released.stopped.is_none());
    let outcome = released.left.outcome();
    if exfat {
        for freeing in &released.results {
            assert!(
                matches!(freeing.status, Status::Skipped(Skip::NoReceipt)),
                "{freeing:?}"
            );
        }
        assert_eq!(released.freed, 0);
        assert!(bin_now(&disk) == after);
        assert_eq!(outcome.bin.items().len(), in_bin);
    } else {
        for freeing in &released.results {
            assert!(matches!(freeing.status, Status::Deleted), "{freeing:?}");
        }
        assert!(released.freed >= 300_000, "{}", released.freed);
        assert!(outcome.bin.items().is_empty());
        // Only the older entry is there.
        let originals: Vec<_> = disk
            .entries()
            .into_iter()
            .map(|entry| entry.original)
            .collect();
        assert_eq!(originals, [older.to_str().unwrap()]);
        assert!(there(&disk.entries()[0].content));
    }
    let freed = scanned.logged().split_off(ran.len());
    assert_eq!(freed.len(), in_bin);
    for (path, logged) in &freed {
        assert_eq!(logged.action, Action::DeleteFromBin, "{path}");
        assert!(logged.ending.is_some(), "{path}");
    }
    drop((plan, guard));
    // The archive is new: it is read again, as what had changed.
    let unsure: &[&str] = match exfat {
        true => &["changed.txt"],
        false => &["changed.txt", "zipped.zip"],
    };
    scanned.assert_agrees(outcome, unsure);
}

/// One item of each kind, moved by `operate` and restored by Windows, is as it was.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_is_restored_is_as_it_was() {
    let disk = Disk::new();
    let folder = disk.folder();
    selection(&folder);
    let scanned = Scanned::new(&disk, &folder);
    let groups = scanned.groups();
    let (_, a) = scanned.kept_and_other(&groups, ["a1.bin", "a2.bin"]);
    let mut chosen = vec!["single.txt", "folder", a];
    // Nothing is zipped where the disk keeps no time of the last change.
    if disk.file_system != "exFAT" {
        chosen.push("zipped");
    }
    let requests: Vec<_> = chosen
        .iter()
        .map(|&path| Request {
            node: scanned.node(path),
            choice: match path {
                "zipped" => Choice::Zip { archive: 1_000 },
                _ => Choice::Recycle,
            },
        })
        .collect();
    let guard = Guard::new(&scanned.tree, &[]).unwrap();
    let plan = Plan::new(&guard, &requests);
    let before: Vec<_> = chosen
        .iter()
        .map(|path| snapshot(&scanned.at(path)))
        .collect();

    let operated = operate(&scanned.platform, &plan, &groups, &Progress::default()).unwrap();

    for (path, before) in chosen.iter().zip(&before) {
        let item = scanned.at(path);
        assert!(!there(&item), "{path}: {:?}", operated.outcome().results);
        let mut entries = disk.entries().into_iter();
        let entry = entries
            .find(|entry| entry.original == item.to_str().unwrap())
            .expect("no entry");
        assert!(restore(&entry.content), "{path}");
        assert!(snapshot(&item) == *before, "{path}");
    }
}

/// Cancelled while the first item is on its way to the Bin: that one is moved, no other.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn cancelled_halfway_the_rest_stays() {
    let disk = Disk::new();
    let folder = disk.folder();
    selection(&folder);
    let mut scanned = Scanned::new(&disk, &folder);
    let chosen = ["single.txt", "folder", "a1.bin"];
    let requests = chosen.map(|path| Request {
        node: scanned.node(path),
        choice: Choice::Recycle,
    });
    let guard = Guard::new(&scanned.tree, &[]).unwrap();
    let plan = Plan::new(&guard, &requests);
    let before = chosen.map(|path| snapshot(&scanned.at(path)));
    let progress = Arc::new(Progress::default());
    let cancel = Arc::clone(&progress);
    at(Step::CardWritten, move || cancel.cancel());

    let operated = operate(&scanned.platform, &plan, &[], &progress).unwrap();

    let outcome = operated.outcome();
    let mut moved = 0;
    for (path, before) in chosen.iter().zip(&before) {
        match status(&plan, outcome, scanned.node(path)) {
            Status::InBin => {
                moved += 1;
                assert!(!there(&scanned.at(path)), "{path}");
            }
            Status::NotReached | Status::Skipped(Skip::Cancelled) => {
                assert!(snapshot(&scanned.at(path)) == *before, "{path}");
            }
            other => panic!("{path}: {other:?}"),
        }
    }
    assert_eq!(moved, 1, "{:?}", outcome.results);
    assert_eq!(disk.entries().len(), 1);
    let logged = scanned.logged();
    let ended: Vec<_> = logged.iter().map(|(_, logged)| &logged.ending).collect();
    assert!(
        matches!(ended.first(), Some(Some(Ending::InBin))),
        "{ended:?}"
    );
    drop((plan, guard));
    scanned.assert_agrees(outcome, &[]);
}
