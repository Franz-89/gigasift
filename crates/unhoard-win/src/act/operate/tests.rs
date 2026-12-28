use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io;
use std::ops::ControlFlow;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use tempfile::TempDir;
use unhoard_actions::{
    Choice, Deletion, Ending, Entry, Failure, Guard, Intent, NoBin, RecycleError, Request, Size,
    Skip, State, Status, Stop, Ticket, read_journal,
};
use unhoard_archive::{Facts, Platform as _};
use unhoard_core::record::Flags;
use unhoard_core::scan::Scanner;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{Mismatch, Options, Stamp, find};

use super::*;
use crate::act::{ArchivePlatform, DupeFile, DupeSource, Held, WinPlatform};
use crate::walk::WalkScanner;

/// The disk as Windows has it, with a folder of the test in place of the Bin.
struct Stand<'a> {
    win: &'a WinPlatform,
    bin: PathBuf,
    moves: Cell<u32>,
    /// Items the Bin does not take, and items whose move fails.
    refused: &'a [&'a str],
    failing: &'a [&'a str],
}

struct StandHeld {
    held: Held,
    path: PathBuf,
}

impl StandHeld {
    fn named(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.path.ends_with(name))
    }
}

impl Platform for Stand<'_> {
    type Held = StandHeld;
    type Receipt = PathBuf;

    fn lasting_id(&self, file_id: u64) -> bool {
        self.win.lasting_id(file_id)
    }

    fn open(&self, path: &[&[u8]]) -> Result<StandHeld, Failure> {
        let held = self.win.open(path)?;
        let path = path
            .iter()
            .map(|name| str::from_utf8(name).unwrap())
            .collect();
        Ok(StandHeld { held, path })
    }

    fn state(&self, held: &StandHeld) -> Result<State, Failure> {
        self.win.state(&held.held)
    }

    fn contents(
        &self,
        held: &StandHeld,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        self.win.contents(&held.held, visit)
    }

    fn bin_accepts(&self, held: &StandHeld, _: &Size) -> Result<(), NoBin> {
        match held.named(self.refused) {
            true => Err(NoBin::TooLarge),
            false => Ok(()),
        }
    }

    fn recycle(&self, held: StandHeld) -> Result<Option<PathBuf>, RecycleError> {
        if held.named(self.failing) {
            return Err(RecycleError::Failed(Failure::InUse));
        }
        drop(held.held);
        let number = self.moves.replace(self.moves.get() + 1);
        let there = self.bin.join(number.to_string());
        fs::rename(&held.path, &there)
            .map_err(|error| RecycleError::Failed(Failure::Other(error.to_string())))?;
        Ok(Some(there))
    }

    fn open_recycled(&self, _: &PathBuf) -> Result<StandHeld, Failure> {
        Err(Failure::Missing)
    }

    fn delete(
        &self,
        held: StandHeld,
        approve: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        self.win.delete(held.held, approve)
    }
}

type OnFacts<'a> = Box<dyn Fn(&Path) -> io::Result<()> + Sync + 'a>;
type OnRename<'a> = Box<dyn Fn(&Path, &Path) -> io::Result<()> + Sync + 'a>;

/// Windows as the archives see it, with something done on the way.
struct Archives<'a> {
    free: u64,
    facts: OnFacts<'a>,
    rename: OnRename<'a>,
}

impl Default for Archives<'_> {
    fn default() -> Self {
        Self {
            free: u64::MAX,
            facts: Box::new(|_| Ok(())),
            rename: Box::new(|from, to| ArchivePlatform.rename_new(from, to)),
        }
    }
}

impl unhoard_archive::Platform for Archives<'_> {
    fn facts(&self, path: &Path, metadata: &fs::Metadata) -> io::Result<Facts> {
        (self.facts)(path)?;
        ArchivePlatform.facts(path, metadata)
    }

    fn free_space(&self, _: &Path) -> io::Result<u64> {
        Ok(self.free)
    }

    fn utc_offset(&self, unix_seconds: i64) -> i32 {
        ArchivePlatform.utc_offset(unix_seconds)
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        (self.rename)(from, to)
    }
}

/// A source that panics on the named file.
struct Panicking<'a>(DupeSource<'a>);

impl Source for Panicking<'_> {
    type File = DupeFile;

    fn open(&self, _: NodeId) -> io::Result<DupeFile> {
        panic!("the check went wrong");
    }

    fn stamp(&self, file: &DupeFile) -> io::Result<Stamp> {
        self.0.stamp(file)
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        self.0.list(node)
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        self.0.has_extra_data(node)
    }
}

/// A temporary folder: `scan` is what is scanned, beside the stand-in Bin and the journal.
struct Disk {
    temp: TempDir,
    tree: Tree,
    win: WinPlatform,
}

impl Disk {
    fn new(files: &[(&str, &str)]) -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("scan");
        fs::create_dir(&root).unwrap();
        fs::create_dir(temp.path().join("bin")).unwrap();
        for (path, content) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let scan = scan(&root);
        let win = WinPlatform::new(&root, &scan.tree, scan.meta.volume_id, scan.method).unwrap();
        Self {
            temp,
            tree: scan.tree,
            win,
        }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.temp.path().join("scan").join(path)
    }

    fn journal(&self) -> PathBuf {
        self.temp
            .path()
            .join("data")
            .join("Unhoard")
            .join("operations.log")
    }

    fn node(&self, path: &str) -> NodeId {
        path.split('/').fold(self.tree.root(), |folder, name| {
            let mut children = self.tree.children(folder);
            children
                .find(|&child| self.tree.name(child) == name.as_bytes())
                .unwrap_or_else(|| panic!("no {path}"))
        })
    }

    fn plan(&self, recycle: &[&str], zip: &[&str]) -> Plan<'_> {
        let ask = |path: &&str, choice| Request {
            node: self.node(path),
            choice,
        };
        let requests: Vec<_> = recycle
            .iter()
            .map(|path| ask(path, Choice::Recycle))
            .chain(zip.iter().map(|path| ask(path, Choice::Zip { archive: 0 })))
            .collect();
        Plan::new(&Guard::new(&self.tree, &[]).unwrap(), &requests)
    }

    fn groups(&self) -> Vec<Group> {
        let options = Options {
            min_size: 1,
            ..Options::default()
        };
        let source = DupeSource::new(&self.win, &self.tree);
        find(&self.tree, &source, &options, &[], &Progress::default())
            .unwrap()
            .groups
    }

    fn stand<'a>(&'a self, refused: &'a [&'a str], failing: &'a [&'a str]) -> Stand<'a> {
        Stand {
            win: &self.win,
            bin: self.temp.path().join("bin"),
            moves: Cell::new(0),
            refused,
            failing,
        }
    }

    fn operate_on(
        &self,
        plan: &Plan<'_>,
        stand: &Stand<'_>,
        archive: &Archives<'_>,
        groups: &[Group],
        progress: &Progress,
    ) -> Outcome<PathBuf> {
        let source = DupeSource::new(&self.win, &self.tree);
        let parts = Parts {
            platform: stand,
            source: &source,
            archive,
        };
        operate_with(plan, &parts, groups, &self.journal(), progress).unwrap()
    }

    fn operate(&self, plan: &Plan<'_>, groups: &[Group]) -> Outcome<PathBuf> {
        let stand = self.stand(&[], &[]);
        self.operate_on(
            plan,
            &stand,
            &Archives::default(),
            groups,
            &Progress::default(),
        )
    }

    fn zip_with(
        &self,
        path: &str,
        archive: &Archives<'_>,
        progress: &Progress,
    ) -> Outcome<PathBuf> {
        let plan = self.plan(&[], &[path]);
        let stand = self.stand(&[], &[]);
        self.operate_on(&plan, &stand, archive, &[], progress)
    }

    /// Names of what is in a folder of the scan.
    fn names(&self, path: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.at(path))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

fn scan(root: &Path) -> unhoard_core::scan::ScanOutcome {
    let scanner = WalkScanner {
        root: root.to_path_buf(),
        threads: 1,
    };
    scanner.scan(&Progress::default()).unwrap()
}

/// What the check said about an item it left alone.
fn withheld<R>(outcome: &Outcome<R>, index: usize) -> &Withheld {
    match &outcome.results[index].status {
        Status::Skipped(Skip::Refused(error)) => error.downcast_ref().unwrap(),
        other => panic!("{other:?}"),
    }
}

fn in_bin<R>(outcome: &Outcome<R>) -> usize {
    let results = outcome.results.iter();
    results
        .filter(|done| matches!(done.status, Status::InBin))
        .count()
}

/// Kind and size of every entry below the root, leaving out what lies at `unsure`.
fn listing(tree: &Tree, unsure: &[Vec<Vec<u8>>]) -> BTreeMap<Vec<Vec<u8>>, (bool, u64)> {
    let mut found = BTreeMap::new();
    let mut to_visit = vec![tree.root()];
    while let Some(node) = to_visit.pop() {
        to_visit.extend(tree.children(node));
        let path: Vec<Vec<u8>> = tree.path(node).iter().map(|name| name.to_vec()).collect();
        if node == tree.root() || unsure.iter().any(|left| path.starts_with(left)) {
            continue;
        }
        let folder = tree.flags(node).contains(Flags::DIRECTORY);
        let logical = if folder { 0 } else { tree.own(node).logical };
        found.insert(path, (folder, logical));
    }
    found
}

fn names_of(path: &[Vec<u8>]) -> String {
    let names: Vec<_> = path[1..]
        .iter()
        .map(|name| String::from_utf8_lossy(name))
        .collect();
    names.join("/")
}

const TEXT: &str = "the same text, twice over";

#[test]
fn a_mixed_selection_goes_and_the_updated_tree_is_that_of_a_new_scan() {
    let mut disk = Disk::new(&[
        ("old.iso", "an image"),
        ("cache/a/1", "one"),
        ("docs/big/report", "report report report"),
        ("docs/big/build/out", "output"),
        ("copies/one", TEXT),
        ("copies/two", TEXT),
        ("stays/file", "stays"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(
        &["old.iso", "cache", "docs/big/build", "copies/two"],
        &["docs/big"],
    );
    let outcome = disk.operate(&plan, &groups);
    drop(plan);

    assert_eq!(in_bin(&outcome), 5, "{:?}", outcome.results);
    assert!(outcome.stopped.is_none());
    assert_eq!(disk.names("copies"), ["one"]);
    assert_eq!(disk.names("docs"), ["big.zip"]);
    let archive = fs::metadata(disk.at("docs/big.zip")).unwrap().len();
    assert_eq!(outcome.results[4].written, archive);
    assert_eq!(outcome.written, archive);
    let unsure: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(unsure, ["docs/big.zip"]);

    disk.tree.apply(&outcome.changes);
    let fresh = scan(&disk.temp.path().join("scan")).tree;
    assert_eq!(
        listing(&disk.tree, &outcome.rescan),
        listing(&fresh, &outcome.rescan)
    );
    assert_eq!(
        listing(&fresh, &[]).len(),
        listing(&disk.tree, &[]).len() + 1
    );

    let history = read_journal(&disk.journal()).unwrap();
    assert_eq!((history.operations.len(), history.damaged), (5, 0));
    let ended = |logged: &unhoard_actions::Logged| matches!(logged.ending, Some(Ending::InBin));
    assert!(history.operations.iter().all(ended));
}

/// Writes other bytes of the same length and puts the date back: only reading tells.
fn rewrite(path: &Path) {
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    let length = fs::metadata(path).unwrap().len() as usize;
    fs::write(path, "x".repeat(length)).unwrap();
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(modified).unwrap();
}

#[test]
fn a_copy_that_is_no_longer_the_same_stays() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    rewrite(&disk.at("b/two"));
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::Copy(Mismatch::Changed)), "{why}");
    assert_eq!(disk.names("b"), ["more", "two"]);
}

#[test]
fn nothing_goes_when_the_copy_that_stays_has_changed() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    rewrite(&disk.at("a/one"));
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::Kept(Mismatch::Changed)), "{why}");
    assert_eq!(disk.names("b"), ["more", "two"]);
}

#[test]
fn two_copies_of_a_group_of_two_both_stay() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["a/one", "b/two"], &[]);
    let outcome = disk.operate(&plan, &groups);

    for index in 0..2 {
        let why = withheld(&outcome, index);
        assert!(matches!(why, Withheld::NoCopyStays), "{why}");
    }
    assert_eq!(disk.names("a"), ["one"]);
    assert_eq!(disk.names("b"), ["more", "two"]);
}

#[test]
fn two_copies_of_three_go_and_the_third_stays() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("c/three", TEXT),
        ("c/other", "other"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["a/one", "c/three"], &[]);
    let outcome = disk.operate(&plan, &groups);

    assert_eq!(in_bin(&outcome), 2, "{:?}", outcome.results);
    assert_eq!(disk.names("b"), ["more", "two"]);
}

#[test]
fn a_copy_inside_a_chosen_folder_is_not_one_that_stays() {
    // In both orders of the requests: the folder first and the copy first.
    for chosen in [["a/one", "b"], ["b", "a/one"]] {
        let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
        let groups = disk.groups();
        let plan = disk.plan(&chosen, &[]);
        let outcome = disk.operate(&plan, &groups);

        assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
        assert!(disk.at("a/one").exists() && !disk.at("b").exists());
    }
}

#[test]
fn a_copy_inside_a_folder_to_be_zipped_is_not_one_that_stays() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["a/one"], &["b"]);
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::NoCopyStays), "{why}");
    assert!(disk.at("a/one").exists() && disk.at("b.zip").exists());
}

#[test]
fn a_folder_copy_with_something_chosen_in_it_is_not_one_that_stays() {
    let disk = Disk::new(&[
        ("a/x", TEXT),
        ("a/y", "second file"),
        ("b/x", TEXT),
        ("b/y", "second file"),
    ]);
    let groups = disk.groups();
    let folders = groups
        .iter()
        .find(|group| group.members.contains(&disk.node("a")));
    let other = if folders.unwrap().keep == disk.node("a") {
        "b"
    } else {
        "a"
    };
    let kept = if other == "b" { "a" } else { "b" };
    let inside = format!("{kept}/y");
    let plan = disk.plan(&[other, &inside], &[]);
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(matches!(why, Withheld::NoCopyStays), "{why}");
    assert!(disk.at(other).exists());
}

#[test]
fn a_copy_inside_a_folder_that_is_also_chosen_goes_with_it() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two", "b"], &[]);
    let outcome = disk.operate(&plan, &groups);

    assert_eq!((plan.items().len(), in_bin(&outcome)), (1, 1));
    assert!(disk.at("a/one").exists() && !disk.at("b").exists());
}

#[test]
fn a_panic_of_the_check_leaves_the_item_and_the_rest_goes_on() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("z", "z"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two", "z"], &[]);
    let stand = disk.stand(&[], &[]);
    let source = Panicking(DupeSource::new(&disk.win, &disk.tree));
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let outcome = operate_with(
        &plan,
        &parts,
        &groups,
        &disk.journal(),
        &Progress::default(),
    )
    .unwrap();

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Panicked(text) if text == "the check went wrong"),
        "{why}"
    );
    assert!(matches!(outcome.results[1].status, Status::InBin));
    assert!(disk.at("b/two").exists());
}

#[test]
fn a_folder_that_is_a_duplicate_goes_and_its_twin_stays() {
    let disk = Disk::new(&[
        ("a/x", TEXT),
        ("a/y", "second file"),
        ("b/x", TEXT),
        ("b/y", "second file"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["b"], &[]);
    let outcome = disk.operate(&plan, &groups);

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    assert_eq!(disk.names("a"), ["x", "y"]);
}

#[test]
fn the_suggested_copy_need_not_be_the_one_that_stays() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("c/three", TEXT),
        ("c/other", "other"),
    ]);
    let groups = disk.groups();
    let names = ["a/one", "b/two", "c/three"];
    let suggested = names
        .iter()
        .find(|path| disk.node(path) == groups[0].keep)
        .unwrap();
    let plan = disk.plan(&[suggested], &[]);
    let outcome = disk.operate(&plan, &groups);

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
}

#[test]
fn a_duplicate_open_for_writing_is_told_as_in_use() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    let _writer = OpenOptions::new()
        .append(true)
        .open(disk.at("b/two"))
        .unwrap();
    let outcome = disk.operate(&plan, &groups);

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Copy(Mismatch::Io(error))
            if error.kind() == io::ErrorKind::ResourceBusy),
        "{why}"
    );
    assert!(disk.at("b/two").exists());
}

/// A source that cancels the operation when it is first asked to read.
struct Cancelling<'a>(DupeSource<'a>, &'a Progress);

impl Source for Cancelling<'_> {
    type File = DupeFile;

    fn open(&self, node: NodeId) -> io::Result<DupeFile> {
        if !self.1.is_cancelled() {
            self.1.cancel();
            // For the cancellation to reach the reading.
            thread::sleep(Duration::from_millis(300));
        }
        self.0.open(node)
    }

    fn stamp(&self, file: &DupeFile) -> io::Result<Stamp> {
        self.0.stamp(file)
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        self.0.list(node)
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        self.0.has_extra_data(node)
    }
}

#[test]
fn cancelling_while_a_duplicate_is_read_leaves_it() {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    let progress = Progress::default();
    let stand = disk.stand(&[], &[]);
    let source = Cancelling(DupeSource::new(&disk.win, &disk.tree), &progress);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let outcome = operate_with(&plan, &parts, &groups, &disk.journal(), &progress).unwrap();

    assert!(
        matches!(outcome.results[0].status, Status::Skipped(Skip::Cancelled)),
        "{:?}",
        outcome.results
    );
    assert!(disk.at("b/two").exists());
}

fn folder() -> Disk {
    Disk::new(&[("p/dir/a", "aaaa"), ("p/dir/sub/b", "bbbb")])
}

/// The original is whole, and beside it is nothing but itself and, if given, an archive.
fn untouched(disk: &Disk, archived: bool) {
    let expected: &[&str] = match archived {
        true => &["dir", "dir.zip"],
        false => &["dir"],
    };
    assert_eq!(disk.names("p"), expected);
    assert!(disk.at("p/dir/a").exists() && disk.at("p/dir/sub/b").exists());
}

#[test]
fn an_archive_with_no_room_is_not_started() {
    let disk = folder();
    let archive = Archives {
        free: 1000,
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error)
            if matches!(error.kind, unhoard_archive::ErrorKind::NoSpace { free: 1000, .. })),
        "{why}"
    );
    untouched(&disk, false);
    assert_eq!(outcome.written, 0);
}

#[test]
fn a_disk_that_fills_up_leaves_no_partial_archive() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|_, _| Err(io::ErrorKind::StorageFull.into())),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error)
            if matches!(error.kind, unhoard_archive::ErrorKind::DiskFull)),
        "{why}"
    );
    untouched(&disk, false);
}

#[test]
fn a_partial_archive_that_cannot_be_removed_is_told() {
    let disk = folder();
    let held = Mutex::new(None);
    let archive = Archives {
        rename: Box::new(|from, _| {
            // Without sharing deletion, so that it cannot be removed.
            let file = OpenOptions::new().read(true).share_mode(1).open(from)?;
            *held.lock().unwrap() = Some(file);
            Err(io::ErrorKind::StorageFull.into())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error) if error.leftover.is_some()),
        "{why}"
    );
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip.0.unhoard-partial"]);
}

#[test]
fn a_partial_archive_left_by_a_late_refusal_is_told_too() {
    let disk = folder();
    let held = Mutex::new(None);
    let archive = Archives {
        // Refuses once the partial file is there, and keeps it from being removed.
        facts: Box::new(|_| {
            let Some(partial) = disk.names("p").into_iter().find(|name| name != "dir") else {
                return Ok(());
            };
            let partial = disk.at("p").join(partial);
            let file = OpenOptions::new().read(true).share_mode(3).open(partial)?;
            *held.lock().unwrap() = Some(file);
            Err(io::Error::new(io::ErrorKind::Unsupported, "no longer told"))
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(
        left,
        ["p/dir.zip.0.unhoard-partial"],
        "{:?}",
        outcome.results
    );
}

#[test]
fn a_taken_name_is_told_and_the_other_file_is_left_alone() {
    let disk = Disk::new(&[("p/dir/a", "aaaa"), ("p/dir.zip", "mine")]);
    let outcome = disk.zip_with("p/dir", &Archives::default(), &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error)
            if matches!(error.kind, unhoard_archive::ErrorKind::Exists(_))),
        "{why}"
    );
    assert_eq!(fs::read_to_string(disk.at("p/dir.zip")).unwrap(), "mine");
    assert_eq!((outcome.written, outcome.rescan.len()), (0, 0));
}

#[test]
fn a_file_open_for_writing_is_told_as_in_use() {
    let disk = folder();
    let _writer = OpenOptions::new()
        .append(true)
        .open(disk.at("p/dir/a"))
        .unwrap();
    let outcome = disk.zip_with("p/dir", &Archives::default(), &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Zip(error)
            if matches!(&error.kind, unhoard_archive::ErrorKind::InUse(path) if path.ends_with("a"))),
        "{why}"
    );
    untouched(&disk, false);
}

#[test]
fn a_disk_where_changes_cannot_be_ruled_out_is_told_as_such() {
    let disk = folder();
    let archive = Archives {
        facts: Box::new(|_| {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a network volume",
            ))
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::Unverifiable(text) if text == "a network volume"),
        "{why}"
    );
    untouched(&disk, false);
}

#[test]
fn no_archive_is_made_of_what_the_bin_does_not_take() {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&["dir"], &[]);
    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );

    assert!(matches!(
        outcome.results[0].status,
        Status::Skipped(Skip::NoBin(NoBin::TooLarge))
    ));
    untouched(&disk, false);
}

#[test]
fn an_archive_whose_original_changed_stays_and_is_reported() {
    let disk = folder();
    let late = disk.at("p/dir/late");
    let archive = Archives {
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
            fs::write(&late, "late")
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    let Withheld::ArchiveStays { archive, why } = why else {
        panic!("{why}");
    };
    assert!(archive.ends_with("dir.zip"), "{archive:?}");
    assert!(
        matches!(&**why, Withheld::Zip(error)
            if matches!(error.kind, unhoard_archive::ErrorKind::Changed(_))),
        "{why}"
    );
    untouched(&disk, true);
    // What the log keeps names the archive too.
    let history = read_journal(&disk.journal()).unwrap();
    assert!(
        matches!(&history.operations[0].ending,
            Some(Ending::Skipped(Skip::Refused(text))) if text.to_string().contains("dir.zip")),
        "{:?}",
        history.operations
    );
    let length = fs::metadata(disk.at("p/dir.zip")).unwrap().len();
    assert_eq!(
        (outcome.results[0].written, outcome.written),
        (length, length)
    );
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip"]);
}

#[test]
fn a_move_that_fails_after_the_archive_leaves_both_and_says_so() {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &["dir"]);
    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );

    assert!(matches!(
        outcome.results[0].status,
        Status::Failed(Failure::InUse)
    ));
    untouched(&disk, true);
    assert!(outcome.written > 0);
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir", "p/dir.zip"]);
}

#[test]
fn cancelling_while_the_archive_is_made_leaves_nothing_behind() {
    let disk = Disk::new(&[("p/dir/a", "aaaa"), ("q/dir/a", "aaaa")]);
    let progress = Progress::default();
    let once = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            if !once.swap(true, Ordering::Relaxed) {
                progress.cancel();
                // For the cancellation to reach the archive.
                thread::sleep(Duration::from_millis(300));
            }
            Ok(())
        }),
        ..Archives::default()
    };
    let plan = disk.plan(&[], &["p/dir", "q/dir"]);
    let stand = disk.stand(&[], &[]);
    let outcome = disk.operate_on(&plan, &stand, &archive, &[], &progress);

    assert!(
        matches!(outcome.results[0].status, Status::Skipped(Skip::Cancelled)),
        "{:?}",
        outcome.results
    );
    assert!(matches!(outcome.results[1].status, Status::NotReached));
    assert!(matches!(outcome.stopped, Some(Stop::Cancelled)));
    assert_eq!(disk.names("p"), ["dir"]);
    assert_eq!(outcome.written, 0);
}

#[test]
fn cancelling_once_the_archive_has_its_name_keeps_it_and_the_original() {
    let disk = folder();
    let progress = Progress::default();
    let archive = Archives {
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
            progress.cancel();
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &progress);

    assert!(
        matches!(outcome.results[0].status, Status::Skipped(Skip::Cancelled)),
        "{:?}",
        outcome.results
    );
    untouched(&disk, true);
    assert!(outcome.written > 0);
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip"]);
}

#[test]
fn a_panic_after_the_archive_has_its_name_still_tells_of_it() {
    let disk = folder();
    let named = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            assert!(!named.load(Ordering::Relaxed), "the second look went wrong");
            Ok(())
        }),
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
            named.store(true, Ordering::Relaxed);
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::ArchiveStays { why, .. } if matches!(**why, Withheld::Panicked(_))),
        "{why}"
    );
    untouched(&disk, true);
    assert!(outcome.written > 0);
}

#[test]
fn the_folders_around_are_held_while_the_archive_is_made() {
    let disk = folder();
    let moved = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            if fs::rename(disk.at("p"), disk.at("elsewhere")).is_ok() {
                moved.store(true, Ordering::Relaxed);
                fs::rename(disk.at("elsewhere"), disk.at("p"))?;
            }
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    assert!(!moved.load(Ordering::Relaxed));
}

/// A ledger that stops writing after so many lines.
struct Failing(u32);

impl Failing {
    fn line(&mut self) -> io::Result<()> {
        self.0 = self.0.checked_sub(1).ok_or(io::ErrorKind::StorageFull)?;
        Ok(())
    }
}

impl Ledger for Failing {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        self.line().map(|()| Ticket(1))
    }

    fn settle(&mut self, _: Ticket, _: &Ending) -> io::Result<()> {
        self.line()
    }
}

#[test]
fn nothing_more_is_touched_once_the_journal_cannot_be_written() {
    for (lines, unrecorded) in [(1, true), (2, false)] {
        let disk = Disk::new(&[("p/dir/a", "aaaa"), ("q/dir/a", "aaaa")]);
        let plan = disk.plan(&[], &["p/dir", "q/dir"]);
        let stand = disk.stand(&[], &[]);
        let source = DupeSource::new(&disk.win, &disk.tree);
        let parts = Parts {
            platform: &stand,
            source: &source,
            archive: &ArchivePlatform,
        };
        let outcome = carry(
            &plan,
            &parts,
            &[],
            &mut Failing(lines),
            &Progress::default(),
        );

        assert!(matches!(outcome.results[0].status, Status::InBin));
        assert!(matches!(outcome.results[1].status, Status::NotReached));
        assert!(
            matches!(outcome.stopped, Some(Stop::Ledger { unrecorded: u, .. }) if u == unrecorded)
        );
        assert_eq!(disk.names("p"), ["dir.zip"]);
        assert_eq!(disk.names("q"), ["dir"]);
        assert!(outcome.written > 0);
        let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
        assert_eq!(left, ["p/dir.zip"]);
    }
}

fn refusal(disk: &Disk, plan: &Plan<'_>, journal: &Path) -> io::Error {
    let stand = disk.stand(&[], &[]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    operate_with(plan, &parts, &[], journal, &Progress::default()).unwrap_err()
}

#[test]
fn nothing_is_done_without_a_journal() {
    let disk = folder();
    let plan = disk.plan(&["p/dir"], &[]);
    fs::create_dir_all(disk.journal()).unwrap();

    refusal(&disk, &plan, &disk.journal());

    untouched(&disk, false);
}

#[test]
fn a_journal_inside_what_the_plan_moves_is_refused() {
    let disk = folder();
    for inside in ["p/dir/log", "P/DIR/sub/new/Unhoard/log"] {
        let plan = disk.plan(&["p/dir"], &[]);

        let error = refusal(&disk, &plan, &disk.at(inside));

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert_eq!(disk.names("p/dir"), ["a", "sub"]);
        assert_eq!(disk.names("p/dir/sub"), ["b"]);
    }
}

#[test]
fn the_journal_is_kept_within_its_limit() {
    for (before, kept_at_least) in [(9 << 20, 0), (7 << 20, 7 << 20)] {
        let disk = folder();
        fs::create_dir_all(disk.journal().parent().unwrap()).unwrap();
        let earlier = Disk::new(&[("file", "f")]);
        let plan = earlier.plan(&["file"], &[]);
        earlier.operate(&plan, &[]);
        let lines = fs::read(earlier.journal()).unwrap();
        let text = String::from_utf8(lines).unwrap();
        let mut log = text.repeat(before / text.len() + 1);
        log.truncate(log[..before].rfind('\n').unwrap() + 1);
        let start = log.len() as u64;
        fs::write(disk.journal(), log).unwrap();

        let plan = disk.plan(&["p/dir"], &[]);
        disk.operate(&plan, &[]);

        let length = fs::metadata(disk.journal()).unwrap().len();
        assert!(length <= 8 << 20, "{length}");
        assert!(length >= kept_at_least.min(start), "{length}");
    }
}

#[test]
fn the_journal_of_the_user_is_beside_the_saved_scans() {
    let scans = crate::store::Store::for_user().unwrap().dir;

    let journal = journal_path().unwrap();

    assert_eq!(journal.parent(), scans.parent());
    assert_eq!(journal.file_name().unwrap(), "operations.log");
}
