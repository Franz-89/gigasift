use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io;
use std::ops::ControlFlow;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use tempfile::TempDir;
use unhoard_actions::{
    Action, Choice, Deletion, Ending, Entry, Failure, Guard, Intent, Irrevocable, NoBin,
    RecycleError, Request, Size, Skip, State, Status, Stop, Ticket, read_journal,
};
use unhoard_archive::{Facts, Platform as _};
use unhoard_core::record::Flags;
use unhoard_core::scan::Scanner;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{Mismatch, Options, Stamp, find};

use super::*;
use crate::act::{ArchivePlatform, DupeFile, DupeSource, Held, WinPlatform};
use crate::setup::Closed;
use crate::walk::WalkScanner;

/// The disk as Windows has it, with a folder of the test in place of the Bin.
struct Stand<'a> {
    win: &'a WinPlatform,
    bin: PathBuf,
    moves: Cell<u32>,
    /// Items the Bin does not take, and items whose move fails.
    refused: &'a [&'a str],
    failing: &'a [&'a str],
    /// Done once, after the next deletion.
    then: Hook<'a>,
    /// Done once, right before the next move and the next deletion.
    moving: Hook<'a>,
    deleting: Hook<'a>,
    /// Done once, when something is opened for the second time.
    reopening: Hook<'a>,
    opened: Cell<u32>,
}

type Hook<'a> = RefCell<Option<Box<dyn FnOnce() + 'a>>>;

fn run_once(hook: &Hook<'_>) {
    let hook = hook.borrow_mut().take();
    if let Some(hook) = hook {
        hook();
    }
}

struct StandHeld {
    held: Held,
    path: PathBuf,
    /// For what is in the Bin, which is another tree.
    bin: Option<Rc<WinPlatform>>,
}

impl Stand<'_> {
    fn of<'h>(&'h self, held: &'h StandHeld) -> &'h WinPlatform {
        held.bin.as_deref().unwrap_or(self.win)
    }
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
        if self.opened.replace(self.opened.get() + 1) == 1 {
            run_once(&self.reopening);
        }
        let held = self.win.open(path)?;
        let path = path
            .iter()
            .map(|name| str::from_utf8(name).unwrap())
            .collect();
        Ok(StandHeld {
            held,
            path,
            bin: None,
        })
    }

    fn state(&self, held: &StandHeld) -> Result<State, Failure> {
        self.of(held).state(&held.held)
    }

    fn contents(
        &self,
        held: &StandHeld,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        self.of(held).contents(&held.held, visit)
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
        run_once(&self.moving);
        drop(held.held);
        let number = self.moves.replace(self.moves.get() + 1);
        let there = self.bin.join(number.to_string());
        fs::rename(&held.path, &there)
            .map_err(|error| RecycleError::Failed(Failure::Other(error.to_string())))?;
        Ok(Some(there))
    }

    fn open_recycled(&self, receipt: &PathBuf) -> Result<StandHeld, Failure> {
        let scanned = scan(&self.bin);
        let (id, method) = (scanned.meta.volume_id, scanned.method);
        let win = WinPlatform::new(&self.bin, &scanned.tree, id, method)
            .map_err(|error| Failure::Other(error.to_string()))?;
        let name = receipt.file_name().unwrap().as_encoded_bytes();
        let held = win.open(&[scanned.tree.name(scanned.tree.root()), name])?;
        Ok(StandHeld {
            held,
            path: receipt.clone(),
            bin: Some(Rc::new(win)),
        })
    }

    fn delete(
        &self,
        held: StandHeld,
        approve: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        run_once(&self.deleting);
        let win = held.bin.as_deref().unwrap_or(self.win);
        let done = win.delete(held.held, approve);
        run_once(&self.then);
        done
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
            then: RefCell::new(None),
            moving: RefCell::new(None),
            deleting: RefCell::new(None),
            reopening: RefCell::new(None),
            opened: Cell::new(0),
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
        let done = operate_with(plan, &parts, groups, &self.journal(), progress);
        done.unwrap().outcome
    }

    /// With what is kept, to free what was moved.
    fn operated(&self, plan: &Plan<'_>, groups: &[Group]) -> Operated<PathBuf> {
        let stand = self.stand(&[], &[]);
        let source = DupeSource::new(&self.win, &self.tree);
        let parts = Parts {
            platform: &stand,
            source: &source,
            archive: &ArchivePlatform,
        };
        operate_with(plan, &parts, groups, &self.journal(), &Progress::default()).unwrap()
    }

    fn free_on(&self, operated: Operated<PathBuf>, stand: &Stand<'_>) -> Released<PathBuf> {
        let consent = Irrevocable::confirmed_by_user();
        let progress = Progress::default();
        free_with(operated, consent, stand, &self.journal(), &progress)
    }

    fn free(&self, operated: Operated<PathBuf>) -> Released<PathBuf> {
        self.free_on(operated, &self.stand(&[], &[]))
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
    .unwrap()
    .outcome;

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
    let done = operate_with(&plan, &parts, &groups, &disk.journal(), &progress);
    let outcome = done.unwrap().outcome;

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
        ["p/dir", "p/dir.zip.0.unhoard-partial"],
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
    assert_eq!(left, ["p/dir", "p/dir.zip"]);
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
        )
        .outcome;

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

/// Why an item of the Bin was not deleted.
fn unkept(status: &Status) -> &Unkept {
    match status {
        Status::Skipped(Skip::Refused(error)) => error.downcast_ref().unwrap(),
        other => panic!("{other:?}"),
    }
}

fn deleted<R>(freed: &Released<R>) -> usize {
    let results = freed.results.iter();
    results
        .filter(|done| matches!(done.status, Status::Deleted))
        .count()
}

/// What stands for the item, and the Bin that the operation left.
struct Moved {
    disk: Disk,
    done: Operated<PathBuf>,
    stands: PathBuf,
}

/// `p/dir` zipped: the archive stands for it.
fn zipped() -> Moved {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let done = disk.operated(&plan, &[]);
    drop(plan);
    assert_eq!(in_bin(&done.outcome), 1, "{:?}", done.outcome.results);
    let stands = disk.at("p/dir.zip");
    Moved { disk, done, stands }
}

/// `b/two` moved as a duplicate: `a/one` stands for it.
fn deduplicated() -> Moved {
    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    let done = disk.operated(&plan, &groups);
    drop(plan);
    assert_eq!(in_bin(&done.outcome), 1, "{:?}", done.outcome.results);
    let stands = disk.at("a/one");
    Moved { disk, done, stands }
}

fn delete_it(path: &Path) {
    fs::remove_file(path).unwrap();
}

/// Another file of the same size, with the same date, takes its place.
fn replace_it(path: &Path) {
    let metadata = fs::metadata(path).unwrap();
    let other = path.with_extension("other");
    fs::write(&other, "y".repeat(metadata.len() as usize)).unwrap();
    let file = OpenOptions::new().write(true).open(&other).unwrap();
    file.set_modified(metadata.modified().unwrap()).unwrap();
    drop(file);
    fs::rename(&other, path).unwrap();
}

fn move_it(path: &Path) {
    fs::rename(path, path.with_extension("moved")).unwrap();
}

fn make_it_a_folder(path: &Path) {
    fs::remove_file(path).unwrap();
    fs::create_dir(path).unwrap();
}

type Harm = (&'static str, fn(&Path), fn(&Altered) -> bool);

const HARMS: [Harm; 5] = [
    ("turned into a folder", make_it_a_folder, |why| {
        matches!(why, Altered::Changed)
    }),
    ("deleted", delete_it, |why| matches!(why, Altered::Missing)),
    ("replaced", replace_it, |why| {
        matches!(why, Altered::Changed)
    }),
    ("rewritten", rewrite, |why| matches!(why, Altered::Changed)),
    ("moved", move_it, |why| matches!(why, Altered::Missing)),
];

#[test]
fn what_was_moved_is_freed_while_what_stands_for_it_is_there() {
    let disk = Disk::new(&[
        ("old", "old"),
        ("p/dir/a", "aaaa"),
        ("copies/one", TEXT),
        ("copies/two", TEXT),
        ("copies/more", "more"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["old", "copies/two"], &["p/dir"]);
    let done = disk.operated(&plan, &groups);
    assert_eq!(in_bin(&done.outcome), 3, "{:?}", done.outcome.results);

    let freed = disk.free(done);

    assert_eq!(deleted(&freed), 3, "{:?}", freed.results);
    assert!(freed.left.outcome().bin.items().is_empty());
    assert_eq!(
        fs::read_dir(disk.temp.path().join("bin")).unwrap().count(),
        0
    );
    let history = read_journal(&disk.journal()).unwrap();
    let from_bin = history.operations.iter();
    let from_bin = from_bin.filter(|logged| matches!(logged.action, Action::DeleteFromBin));
    assert_eq!(from_bin.count(), 3);
}

#[test]
fn nothing_is_freed_once_its_archive_is_not_as_it_was_made() {
    for (name, harm, expected) in HARMS {
        let Moved { disk, done, stands } = zipped();
        harm(&stands);

        let freed = disk.free(done);

        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(why, Unkept::Archive { why, .. } if expected(why)),
            "{name}: {why:?}"
        );
        assert_eq!(freed.left.outcome().bin.items().len(), 1, "{name}");
        assert!(disk.temp.path().join("bin/0/a").exists(), "{name}");
    }
}

#[test]
fn nothing_is_freed_once_the_copy_that_stayed_is_not_as_it_was_read() {
    for (name, harm, expected) in HARMS {
        let Moved { disk, done, stands } = deduplicated();
        harm(&stands);

        let freed = disk.free(done);

        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(why, Unkept::Copy { why, .. } if expected(why)),
            "{name}: {why:?}"
        );
        assert_eq!(freed.left.outcome().bin.items().len(), 1, "{name}");
        assert!(disk.temp.path().join("bin/0").exists(), "{name}");
    }
}

#[test]
fn an_item_stays_in_the_bin_while_what_stands_for_it_is_being_written() {
    for Moved { disk, done, stands } in [zipped(), deduplicated()] {
        let writer = OpenOptions::new().append(true).open(&stands).unwrap();
        let freed = disk.free(done);
        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(
                why,
                Unkept::Archive {
                    why: Altered::InUse,
                    ..
                } | Unkept::Copy {
                    why: Altered::InUse,
                    ..
                }
            ),
            "{why:?}"
        );
        drop(writer);

        // Nothing about it has changed, so it can be tried again.
        let freed = disk.free(freed.left);
        assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
    }
}

#[test]
fn an_item_stays_in_the_bin_without_a_clear_answer() {
    for Moved { disk, done, stands } in [zipped(), deduplicated()] {
        let closed = Closed::to(stands, "(RD)");

        let freed = disk.free(done);

        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(
                why,
                Unkept::Archive {
                    why: Altered::Unreadable(_),
                    ..
                } | Unkept::Copy {
                    why: Altered::Unreadable(_),
                    ..
                }
            ),
            "{why:?}"
        );
        assert_eq!(freed.left.outcome().bin.items().len(), 1);
        drop(closed);
    }
}

#[test]
fn a_copy_that_stands_for_two_items_is_looked_at_before_each() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("c/three", TEXT),
        ("c/other", "other"),
    ]);
    let groups = disk.groups();
    let names = ["a/one", "b/two", "c/three"];
    let keep = names
        .iter()
        .find(|path| disk.node(path) == groups[0].keep)
        .unwrap();
    let chosen: Vec<&str> = names.iter().copied().filter(|path| path != keep).collect();
    let plan = disk.plan(&chosen, &[]);
    let done = disk.operated(&plan, &groups);
    assert_eq!(in_bin(&done.outcome), 2, "{:?}", done.outcome.results);

    let stand = disk.stand(&[], &[]);
    let kept_file = disk.at(keep);
    // What holds the copy for the first has been let go by then.
    *stand.reopening.borrow_mut() = Some(Box::new(move || delete_it(&kept_file)));
    let freed = disk.free_on(done, &stand);

    assert!(matches!(freed.results[0].status, Status::Deleted));
    let why = unkept(&freed.results[1].status);
    assert!(
        matches!(
            why,
            Unkept::Copy {
                why: Altered::Missing,
                ..
            }
        ),
        "{why:?}"
    );
}

#[test]
fn a_copy_that_went_in_a_later_operation_no_longer_stands() {
    let disk = Disk::new(&[
        ("a/one", TEXT),
        ("b/two", TEXT),
        ("b/more", "more"),
        ("c/three", TEXT),
        ("c/other", "other"),
    ]);
    let mut groups = disk.groups();
    groups[0].keep = disk.node("a/one");
    let plan = disk.plan(&["b/two"], &[]);
    let first = disk.operated(&plan, &groups);
    // The same stand-in would number what it moves from zero again.
    fs::rename(
        disk.temp.path().join("bin"),
        disk.temp.path().join("first-bin"),
    )
    .unwrap();
    fs::create_dir(disk.temp.path().join("bin")).unwrap();
    groups[0].keep = disk.node("c/three");
    let plan = disk.plan(&["a/one"], &[]);
    let second = disk.operated(&plan, &groups);
    assert_eq!(in_bin(&first.outcome) + in_bin(&second.outcome), 2);

    let freed = disk.free(second);
    assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
    let freed = disk.free(first);

    let why = unkept(&freed.results[0].status);
    assert!(
        matches!(
            why,
            Unkept::Copy {
                why: Altered::Missing,
                ..
            }
        ),
        "{why:?}"
    );
}

#[test]
fn every_file_of_a_folder_that_stayed_is_looked_at() {
    let disk = Disk::new(&[
        ("a/x", TEXT),
        ("a/sub/y", "second file"),
        ("b/x", TEXT),
        ("b/sub/y", "second file"),
    ]);
    let groups = disk.groups();
    let plan = disk.plan(&["b"], &[]);
    let done = disk.operated(&plan, &groups);
    rewrite(&disk.at("a/sub/y"));

    let freed = disk.free(done);

    let why = unkept(&freed.results[0].status);
    assert!(
        matches!(why, Unkept::Copy { path, why: Altered::Changed } if path.ends_with("y")),
        "{why:?}"
    );
}

#[test]
fn the_archive_of_an_item_can_be_asked_of_what_is_kept() {
    let Moved { disk, done, stands } = zipped();
    let item = disk.tree.path(disk.node("p/dir"));
    assert_eq!(done.archive(&item), Some(stands.clone()));
    let moved = done.outcome.bin.items()[0].path();
    assert_eq!(done.archive(moved), Some(stands));

    // Also when the original stayed.
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &["dir"]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let done = operate_with(&plan, &parts, &[], &disk.journal(), &Progress::default()).unwrap();
    let item = disk.tree.path(disk.node("p/dir"));
    assert_eq!(done.archive(&item), Some(disk.at("p/dir.zip")));

    // Also when the check that followed the archive refused.
    let disk = folder();
    let late = disk.at("p/dir/late");
    let archive = Archives {
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
            fs::write(&late, "late")
        }),
        ..Archives::default()
    };
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &[]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &archive,
    };
    let done = operate_with(&plan, &parts, &[], &disk.journal(), &Progress::default()).unwrap();
    let item = disk.tree.path(disk.node("p/dir"));
    assert_eq!(done.archive(&item), Some(disk.at("p/dir.zip")));

    let Moved { disk, done, .. } = deduplicated();
    assert_eq!(done.archive(&disk.tree.path(disk.node("b/two"))), None);
}

#[test]
fn a_duplicate_in_two_groups_needs_the_copy_of_each() {
    for spoiled in ["a/one", "c/three"] {
        let disk = Disk::new(&[
            ("a/one", TEXT),
            ("b/two", TEXT),
            ("b/more", "more"),
            ("c/three", TEXT),
            ("c/other", "other"),
        ]);
        let found = disk.groups().remove(0);
        let [one, two, three] = ["a/one", "b/two", "c/three"].map(|path| disk.node(path));
        let groups = [(one, two), (three, two)].map(|(keep, chosen)| Group {
            members: vec![keep, chosen],
            keep,
            ..found.clone()
        });
        let plan = disk.plan(&["b/two"], &[]);
        rewrite(&disk.at(spoiled));

        let outcome = disk.operate(&plan, &groups);

        let why = withheld(&outcome, 0);
        assert!(matches!(why, Withheld::Kept(Mismatch::Changed)), "{why}");
    }
}

#[test]
fn the_copy_of_each_group_is_kept_for_a_duplicate_in_two() {
    for gone in ["a/one", "c/three"] {
        let disk = Disk::new(&[
            ("a/one", TEXT),
            ("b/two", TEXT),
            ("b/more", "more"),
            ("c/three", TEXT),
            ("c/other", "other"),
        ]);
        let found = disk.groups().remove(0);
        let [one, two, three] = ["a/one", "b/two", "c/three"].map(|path| disk.node(path));
        let groups = [(one, two), (three, two)].map(|(keep, chosen)| Group {
            members: vec![keep, chosen],
            keep,
            ..found.clone()
        });
        let plan = disk.plan(&["b/two"], &[]);
        let done = disk.operated(&plan, &groups);
        delete_it(&disk.at(gone));

        let freed = disk.free(done);

        let why = unkept(&freed.results[0].status);
        assert!(
            matches!(why, Unkept::Copy { path, .. } if path == &disk.at(gone)),
            "{why:?}"
        );
    }
}

#[test]
fn no_archive_is_made_when_one_of_what_is_taken_out_stays() {
    let disk = Disk::new(&[("p/dir/x", "x"), ("p/dir/y", "y"), ("p/dir/z", "z")]);
    let plan = disk.plan(&["p/dir/x", "p/dir/y"], &["p/dir"]);
    let stand = disk.stand(&[], &["y"]);

    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );

    assert!(matches!(outcome.results[0].status, Status::InBin));
    assert!(matches!(outcome.results[1].status, Status::Failed(_)));
    assert!(matches!(
        outcome.results[2].status,
        Status::Skipped(Skip::NotCleared)
    ));
    assert_eq!(disk.names("p"), ["dir"]);
    assert_eq!(disk.names("p/dir"), ["y", "z"]);
}

#[test]
fn every_reason_can_be_told() {
    let io = || io::Error::other("no");
    let zip = unhoard_archive::Error {
        kind: unhoard_archive::ErrorKind::DiskFull,
        leftover: None,
    };
    let told = [
        (Withheld::NoCopyStays, "no other copy of it would stay"),
        (
            Withheld::Copy(Mismatch::Changed),
            "this copy is not the same as when the duplicates were found",
        ),
        (
            Withheld::Kept(Mismatch::Missing),
            "the copy that would stay is missing",
        ),
        (
            Withheld::Copy(Mismatch::Io(io())),
            "this copy cannot be read: no",
        ),
        (
            Withheld::Copy(Mismatch::ExtraData),
            "this copy holds data that the comparison does not cover",
        ),
        (
            Withheld::Kept(Mismatch::Listing),
            "the copy that would stay does not hold the same names as when it was scanned",
        ),
        (
            Withheld::Group(unhoard_dupes::VerifyError::KeepNotMember),
            "its group of duplicates does not fit: KeepNotMember",
        ),
        (
            Withheld::Folder(Failure::Other("gone".to_owned())),
            "the folder cannot be opened: gone",
        ),
        (
            Withheld::Folder(Failure::InUse),
            "the folder cannot be opened: another program uses it",
        ),
        (
            Withheld::Unverifiable("on a share".to_owned()),
            "on a share",
        ),
        (Withheld::Zip(zip), "the disk is full"),
        (Withheld::Panicked("oh".to_owned()), "the check failed: oh"),
        (
            Withheld::ArchiveStays {
                archive: PathBuf::from("a.zip"),
                why: Box::new(Withheld::NoCopyStays),
            },
            "the archive a.zip was made and stays, and the original was not moved: \
             no other copy of it would stay",
        ),
    ];
    for (why, text) in told {
        assert_eq!(why.to_string(), text);
    }
    let path = PathBuf::from("a.zip");
    let told = [
        (Unkept::Unknown, "nothing is known to stand for it"),
        (
            Unkept::Archive {
                path: path.clone(),
                why: Altered::Missing,
            },
            "the archive a.zip is missing",
        ),
        (
            Unkept::Archive {
                path: path.clone(),
                why: Altered::Changed,
            },
            "the archive a.zip is not as it was",
        ),
        (
            Unkept::Copy {
                path: path.clone(),
                why: Altered::InUse,
            },
            "the copy that stayed a.zip is in use",
        ),
        (
            Unkept::Copy {
                path,
                why: Altered::Unreadable("denied".to_owned()),
            },
            "the copy that stayed a.zip cannot be checked: denied",
        ),
    ];
    for (why, text) in told {
        assert_eq!(why.to_string(), text);
    }
}

#[test]
fn what_is_in_the_bin_can_be_freed_later_when_the_journal_fails() {
    let Moved { disk, done, .. } = zipped();
    fs::remove_file(disk.journal()).unwrap();
    fs::create_dir(disk.journal()).unwrap();

    let freed = disk.free(done);

    assert!(matches!(freed.results[0].status, Status::NotReached));
    assert!(matches!(freed.stopped, Some(Stop::Ledger { .. })));
    fs::remove_dir(disk.journal()).unwrap();
    let freed = disk.free(freed.left);
    assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
}

/// What of writing to a file, and of moving it or removing it, can be done now. It is undone.
fn open_to_change(path: &Path) -> Vec<&'static str> {
    let mut open = Vec::new();
    if OpenOptions::new().append(true).open(path).is_ok() {
        open.push("writing");
    }
    let aside = path.with_extension("aside");
    if fs::rename(path, &aside).is_ok() {
        fs::rename(&aside, path).unwrap();
        open.push("removing");
    }
    open
}

/// The same scenarios as `zipped` and `deduplicated`, with `during` run right before the move.
fn moved_while(during: impl Fn(&Path) + Copy) {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stands = disk.at("p/dir.zip");
    let stand = disk.stand(&[], &[]);
    *stand.moving.borrow_mut() = Some(Box::new(|| during(&stands)));
    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &[],
        &Progress::default(),
    );
    assert!(stand.moving.borrow().is_none(), "{:?}", outcome.results);

    let disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
    let groups = disk.groups();
    let plan = disk.plan(&["b/two"], &[]);
    let stands = disk.at("a/one");
    let stand = disk.stand(&[], &[]);
    *stand.moving.borrow_mut() = Some(Box::new(|| during(&stands)));
    let outcome = disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &groups,
        &Progress::default(),
    );
    assert!(stand.moving.borrow().is_none(), "{:?}", outcome.results);
}

#[test]
fn what_stands_for_an_item_cannot_be_changed_while_the_item_is_moved() {
    moved_while(|stands| assert_eq!(open_to_change(stands), [""; 0], "{stands:?}"));
}

#[test]
fn what_stands_for_an_item_cannot_be_changed_while_the_item_is_deleted() {
    for Moved { disk, done, stands } in [zipped(), deduplicated()] {
        let seen = RefCell::new(None);
        let stand = disk.stand(&[], &[]);
        *stand.deleting.borrow_mut() = Some(Box::new(|| {
            *seen.borrow_mut() = Some(open_to_change(&stands));
        }));

        let freed = disk.free_on(done, &stand);

        assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
        assert_eq!(seen.take(), Some(Vec::new()), "{stands:?}");
    }
}

#[test]
fn the_archive_cannot_be_changed_from_the_moment_it_is_checked() {
    let disk = folder();
    let seen = Mutex::new(BTreeMap::new());
    let archive = Archives {
        facts: Box::new(|_| {
            for name in ["p/dir.zip.0.unhoard-partial", "p/dir.zip"] {
                let path = disk.at(name);
                if path.exists() {
                    seen.lock().unwrap().insert(name, open_to_change(&path));
                }
            }
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    assert_eq!(in_bin(&outcome), 1, "{:?}", outcome.results);
    drop(archive);
    let seen = seen.into_inner().unwrap();
    // Under its temporary name it has to stay free to be renamed, and so could be swapped
    // for another file: see below.
    let expected = [
        ("p/dir.zip", vec![]),
        ("p/dir.zip.0.unhoard-partial", vec!["removing"]),
    ];
    assert_eq!(seen, BTreeMap::from(expected));
}

#[test]
fn an_archive_swapped_for_another_while_it_is_checked_is_not_taken() {
    let disk = folder();
    let swapped = AtomicBool::new(false);
    let archive = Archives {
        facts: Box::new(|_| {
            let partial = disk.at("p/dir.zip.0.unhoard-partial");
            if partial.exists() && !swapped.swap(true, Ordering::Relaxed) {
                let metadata = fs::metadata(&partial)?;
                fs::rename(&partial, disk.at("p/aside"))?;
                fs::write(&partial, "z".repeat(metadata.len() as usize))?;
                let other = OpenOptions::new().write(true).open(&partial)?;
                other.set_modified(metadata.modified()?)?;
            }
            Ok(())
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0).to_string();
    assert!(why.contains("another file took its name"), "{why}");
    assert!(disk.at("p/dir/a").exists(), "{why}");
}

#[test]
fn a_file_that_came_in_after_the_last_listing_stays_in_the_bin() {
    let disk = folder();
    let plan = disk.plan(&[], &["p/dir"]);
    let stand = disk.stand(&[], &[]);
    let late = disk.at("p/dir/late");
    *stand.moving.borrow_mut() = Some(Box::new(|| fs::write(late, "late").unwrap()));
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let done = operate_with(&plan, &parts, &[], &disk.journal(), &Progress::default()).unwrap();
    assert_eq!(in_bin(&done.outcome), 1, "{:?}", done.outcome.results);

    let freed = disk.free(done);

    assert!(
        matches!(
            freed.results[0].status,
            Status::Skipped(Skip::ContentChanged)
        ),
        "{:?}",
        freed.results
    );
    assert!(disk.temp.path().join("bin/0/late").exists());
}

#[test]
fn each_operation_frees_only_what_it_moved() {
    let disk = Disk::new(&[("a", TEXT), ("b", TEXT)]);
    let mut groups = disk.groups();
    groups[0].keep = disk.node("b");
    let first = disk.operated(&disk.plan(&["a"], &[]), &groups);
    fs::write(disk.at("a"), "something else").unwrap();
    let again = scan(&disk.temp.path().join("scan"));
    let win = WinPlatform::new(
        &disk.temp.path().join("scan"),
        &again.tree,
        again.meta.volume_id,
        again.method,
    )
    .unwrap();
    let later = Disk {
        temp: disk.temp,
        tree: again.tree,
        win,
    };
    let stand = later.stand(&[], &[]);
    // Its numbers go on after those of the first.
    stand.moves.set(1);
    let source = DupeSource::new(&later.win, &later.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    let plan = later.plan(&["a"], &[]);
    let second = operate_with(&plan, &parts, &[], &later.journal(), &Progress::default()).unwrap();
    assert_eq!(in_bin(&second.outcome), 1, "{:?}", second.outcome.results);
    fs::remove_file(later.at("b")).unwrap();

    // The first needs `b`; the second needs nothing, and takes only its own.
    let freed = later.free(first);
    assert_eq!(deleted(&freed), 0, "{:?}", freed.results);
    let freed = later.free(second);
    assert_eq!(deleted(&freed), 1, "{:?}", freed.results);
    assert!(later.temp.path().join("bin/0").exists());
}

/// `a` and `b` are folders with a file and an empty folder; `a` stays.
fn folder_and_its_twin() -> (Disk, Vec<Group>) {
    let disk = Disk::new(&[("a/data", TEXT), ("b/data", TEXT)]);
    // Made before the scan, which is done again.
    fs::create_dir(disk.at("a/empty")).unwrap();
    fs::create_dir(disk.at("b/empty")).unwrap();
    let root = disk.temp.path().join("scan");
    let again = scan(&root);
    let win = WinPlatform::new(&root, &again.tree, again.meta.volume_id, again.method).unwrap();
    let disk = Disk {
        temp: disk.temp,
        tree: again.tree,
        win,
    };
    let mut groups = disk.groups();
    let twins = [disk.node("a"), disk.node("b")];
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert!(twins.iter().all(|node| groups[0].members.contains(node)));
    groups[0].keep = twins[0];
    (disk, groups)
}

type FolderHarm = (&'static str, fn(&Path));

const FOLDER_HARMS: [FolderHarm; 4] = [
    ("an empty folder removed", |kept| {
        fs::remove_dir(kept.join("empty")).unwrap();
    }),
    ("a file in an empty folder", |kept| {
        fs::write(kept.join("empty/new"), "new").unwrap();
    }),
    ("a folder added", |kept| {
        fs::create_dir(kept.join("more")).unwrap();
    }),
    ("an empty folder made a file", |kept| {
        fs::remove_dir(kept.join("empty")).unwrap();
        fs::write(kept.join("empty"), "").unwrap();
    }),
];

#[test]
fn a_folder_that_stays_must_have_its_folders_when_it_is_compared() {
    for (name, harm) in FOLDER_HARMS {
        let (disk, groups) = folder_and_its_twin();
        let plan = disk.plan(&["b"], &[]);
        harm(&disk.at("a"));

        let outcome = disk.operate(&plan, &groups);

        assert_eq!(in_bin(&outcome), 0, "{name}");
        assert!(disk.at("b/data").exists(), "{name}");
    }
}

#[test]
fn a_folder_that_stayed_must_have_its_folders_when_its_twin_is_freed() {
    for (name, harm) in FOLDER_HARMS {
        let (disk, groups) = folder_and_its_twin();
        let done = disk.operated(&disk.plan(&["b"], &[]), &groups);
        assert_eq!(
            in_bin(&done.outcome),
            1,
            "{name}: {:?}",
            done.outcome.results
        );
        harm(&disk.at("a"));

        let freed = disk.free(done);

        assert_eq!(deleted(&freed), 0, "{name}");
        assert!(disk.temp.path().join("bin/0/data").exists(), "{name}");
    }
}

#[test]
fn nothing_that_needs_standing_for_is_freed_where_no_change_can_be_ruled_out() {
    for Moved { disk, done, .. } in [zipped(), deduplicated()] {
        let without = kept::fault::no_change_time();

        let freed = disk.free(done);

        drop(without);
        let why = unkept(&freed.results[0].status);
        assert!(
            why.to_string().contains("keeps no time of the last change"),
            "{why}"
        );
        assert_eq!(freed.left.outcome().bin.items().len(), 1);
    }
}

#[test]
fn the_groups_that_a_plan_leaves_without_a_copy_can_be_asked() {
    let disk = Disk::new(&[
        ("a/x", TEXT),
        ("a/only-a", "a"),
        ("b/x", TEXT),
        ("b/only-b", "bb"),
        ("c/y", "another text"),
        ("c/only-c", "ccc"),
        ("d/y", "another text"),
        ("d/only-d", "dddd"),
        ("e/z", "a third"),
        ("e/only-e", "eeeee"),
        ("f/z", "a third"),
        ("f/only-f", "ffffff"),
        ("t/w", "a folder twice"),
        ("u/w", "a folder twice"),
    ]);
    let groups = disk.groups();
    let group_of = |path| {
        let node = disk.node(path);
        groups
            .iter()
            .position(|group| group.members.contains(&node))
            .unwrap()
    };
    let lost = |recycle: &[&str], zip: &[&str]| {
        let mut lost = left_without_copy(&disk.plan(recycle, zip), &groups);
        lost.sort_unstable();
        lost
    };

    // Folders chosen whole, also with what was chosen in them.
    assert_eq!(lost(&["a/x", "a", "b"], &[]), [group_of("a/x")]);
    assert_eq!(lost(&["c/y", "d"], &[]), [group_of("c/y")]);
    assert_eq!(lost(&["a", "c/y"], &[]), [0; 0]);
    // A folder that something is taken out of is no whole copy.
    assert_eq!(lost(&["t/w", "u"], &[]), [group_of("t")]);
    // What is zipped is still in the archive, unless it is taken out of it.
    assert_eq!(lost(&["f"], &["e"]), [0; 0]);
    assert_eq!(lost(&["f", "e/z"], &["e"]), [group_of("e/z")]);
}

/// The tree with the changes of the operation is that of a new scan, but for what is to be
/// read again.
fn assert_agrees(disk: &mut Disk, outcome: &Outcome<PathBuf>, unsure: &[&str]) {
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    for path in unsure {
        assert!(
            left.iter().any(|left| left == path),
            "{path} not in {left:?}"
        );
    }
    disk.tree.apply(&outcome.changes);
    let fresh = scan(&disk.temp.path().join("scan")).tree;
    assert_eq!(
        listing(&disk.tree, &outcome.rescan),
        listing(&fresh, &outcome.rescan)
    );
}

#[test]
fn what_is_refused_for_not_being_as_scanned_is_to_be_read_again() {
    for (harmed, unsure) in [("a/one", "a/one"), ("b/two", "b/two")] {
        let mut disk = Disk::new(&[("a/one", TEXT), ("b/two", TEXT), ("b/more", "more")]);
        let mut groups = disk.groups();
        groups[0].keep = disk.node("a/one");
        let plan = disk.plan(&["b/two"], &[]);
        fs::write(disk.at(harmed), "longer than it was, and by far").unwrap();
        let outcome = disk.operate(&plan, &groups);
        drop(plan);

        assert_eq!(in_bin(&outcome), 0);
        assert_agrees(&mut disk, &outcome, &[unsure]);
    }

    let (mut disk, groups) = folder_and_its_twin();
    let plan = disk.plan(&["b"], &[]);
    fs::write(disk.at("a/empty/new"), "new").unwrap();
    let outcome = disk.operate(&plan, &groups);
    drop(plan);
    assert_agrees(&mut disk, &outcome, &["a"]);

    let mut disk = folder();
    let late = disk.at("p/dir/late");
    let archive = Archives {
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
            fs::write(&late, "late")
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());
    assert_agrees(&mut disk, &outcome, &["p/dir", "p/dir.zip"]);
}

#[test]
fn a_rename_that_panics_after_it_still_tells_of_the_archive() {
    let disk = folder();
    let archive = Archives {
        rename: Box::new(|from, to| {
            ArchivePlatform.rename_new(from, to)?;
            panic!("after the rename");
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0);
    assert!(
        matches!(why, Withheld::ArchiveStays { archive, .. } if archive.ends_with("dir.zip")),
        "{why}"
    );
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip"]);
    assert!(outcome.written > 0);
}

#[test]
fn a_rename_that_panics_before_it_tells_of_what_is_left() {
    let disk = folder();
    let held = Mutex::new(None);
    let archive = Archives {
        rename: Box::new(|from, _| {
            // As a program that reads it would, which keeps it from being removed.
            let open = OpenOptions::new().read(true).share_mode(1).open(from)?;
            *held.lock().unwrap_or_else(PoisonError::into_inner) = Some(open);
            panic!("before the rename");
        }),
        ..Archives::default()
    };
    let outcome = disk.zip_with("p/dir", &archive, &Progress::default());

    let why = withheld(&outcome, 0).to_string();
    assert!(why.contains("dir.zip.0.unhoard-partial"), "{why}");
    let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
    assert_eq!(left, ["p/dir.zip.0.unhoard-partial"]);
}

#[test]
fn the_folders_of_a_copy_that_stays_are_held_while_the_other_is_moved() {
    let (disk, groups) = folder_and_its_twin();
    let removed = Cell::new(None);
    let empty = disk.at("a/empty");
    let stand = disk.stand(&[], &[]);
    *stand.moving.borrow_mut() = Some(Box::new(|| {
        removed.set(Some(fs::remove_dir(&empty).is_ok()));
    }));
    let plan = disk.plan(&["b"], &[]);
    disk.operate_on(
        &plan,
        &stand,
        &Archives::default(),
        &groups,
        &Progress::default(),
    );

    assert_eq!(removed.get(), Some(false));
}
