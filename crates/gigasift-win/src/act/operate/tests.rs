//! The fixture of the tests of `operate`, which are by subject in the modules below.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io;
use std::ops::ControlFlow;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use gigasift_actions::{
    Action, Choice, Deletion, Ending, Entry, Failure, Guard, Intent, Irrevocable, NoBin,
    RecycleError, Request, Size, Skip, State, Status, Stop, Ticket, read_journal,
};
use gigasift_archive::{Facts, Platform as _};
use gigasift_core::change::Change;
use gigasift_core::record::Flags;
use gigasift_core::scan::Scanner;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::{Mismatch, Options, Stamp, Sums, find, remove_gone};
use tempfile::TempDir;

use super::*;
use crate::act::{ArchivePlatform, DupeFile, DupeSource, Held, WinPlatform};
use crate::setup::Closed;
use crate::walk::WalkScanner;

mod archives;
mod binned;
mod duplicates;
mod forgood;
mod freeing;
mod guards;
mod held;
mod holders;
mod journal;
mod names;
mod older;
mod rescan;

/// The disk as Windows has it, with a folder of the test in place of the Bin.
struct Stand<'a> {
    win: &'a WinPlatform,
    bin: PathBuf,
    moves: Cell<u32>,
    /// Items the Bin does not take, and items whose move fails.
    refused: &'a [&'a str],
    failing: &'a [&'a str],
    /// What their move fails with.
    failure: Failure,
    /// Done once, after the next deletion.
    then: Hook<'a>,
    /// Done once, right before the next move and the next deletion.
    moving: Hook<'a>,
    deleting: Hook<'a>,
    /// Done once, when the Bin is asked whether it takes something.
    accepting: Hook<'a>,
    /// Done once, when something is opened for the second time.
    reopening: Hook<'a>,
    opened: Cell<u32>,
    /// Told of each path that is opened, before it is.
    opening: RefCell<Option<Told<'a>>>,
    /// Told of each entry that is listed, before it is.
    listing: RefCell<Option<Listing<'a>>>,
    /// What opening the paths that end so fails with.
    closed: Option<(&'a str, Failure)>,
}

type Told<'a> = Box<dyn FnMut(&Path) + 'a>;

type Listing<'a> = Box<dyn FnMut() + 'a>;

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

impl AsRef<Held> for StandHeld {
    fn as_ref(&self) -> &Held {
        &self.held
    }
}

impl OnDisk for Stand<'_> {
    fn origin(&self) -> Origin {
        self.win.origin()
    }

    fn made_for(&self, tree: &Tree) -> bool {
        self.win.made_for(tree)
    }

    fn is_binned(&self) -> bool {
        self.win.is_binned()
    }

    fn is_shared(&self) -> bool {
        self.win.is_shared()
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
        let names: PathBuf = path
            .iter()
            .map(|name| str::from_utf8(name).unwrap())
            .collect();
        if let Some(told) = self.opening.borrow_mut().as_mut() {
            told(&names);
        }
        if let Some((_, why)) = self.closed.as_ref().filter(|(end, _)| names.ends_with(end)) {
            return Err(why.clone());
        }
        let held = self.win.open(path)?;
        let path = names;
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
        self.of(held).contents(&held.held, &mut |entry| {
            if let Some(told) = self.listing.borrow_mut().as_mut() {
                told();
            }
            visit(entry)
        })
    }

    fn bin_accepts(&self, held: &StandHeld, _: &Size) -> Result<(), NoBin> {
        run_once(&self.accepting);
        match held.named(self.refused) {
            true => Err(NoBin::TooLarge),
            false => Ok(()),
        }
    }

    fn recycle(&self, held: StandHeld) -> Result<Option<PathBuf>, RecycleError> {
        if held.named(self.failing) {
            return Err(RecycleError::Failed(self.failure.clone()));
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
type OnRename<'a> = Box<dyn Fn(&fs::File, &Path, &Path) -> io::Result<()> + Sync + 'a>;
type OnRemove<'a> = Box<dyn Fn(&fs::File, &Path) -> io::Result<()> + Sync + 'a>;

/// Windows as the archives see it, with something done on the way.
struct Archives<'a> {
    free: u64,
    facts: OnFacts<'a>,
    rename: OnRename<'a>,
    remove: OnRemove<'a>,
    written: OnFacts<'a>,
}

impl Default for Archives<'_> {
    fn default() -> Self {
        Self {
            free: u64::MAX,
            facts: Box::new(|_| Ok(())),
            rename: Box::new(|file, from, to| ArchivePlatform.rename_new(file, from, to)),
            remove: Box::new(|file, path| ArchivePlatform.remove(file, path)),
            written: Box::new(|_| Ok(())),
        }
    }
}

impl gigasift_archive::Platform for Archives<'_> {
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

    fn written(&self, temporary: &Path, file: fs::File) -> fs::File {
        (self.written)(temporary).unwrap();
        file
    }

    fn rename_new(&self, file: &fs::File, from: &Path, to: &Path) -> io::Result<()> {
        (self.rename)(file, from, to)
    }

    fn remove(&self, file: &fs::File, path: &Path) -> io::Result<()> {
        (self.remove)(file, path)
    }

    fn lasting_id(&self, file: &fs::File) -> Option<u64> {
        ArchivePlatform.lasting_id(file)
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

    fn modified(&self, stamp: &Stamp) -> i64 {
        self.0.modified(stamp)
    }

    fn lasting_id(&self, file_id: u64) -> bool {
        self.0.lasting_id(file_id)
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
        // Where the data of programs are, which Windows has made.
        fs::create_dir(temp.path().join("data")).unwrap();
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

    /// The same folder scanned once more, and the platform of that scan.
    fn scanned_again(&self) -> (Tree, WinPlatform) {
        let root = self.temp.path().join("scan");
        let scan = scan(&root);
        let win = WinPlatform::new(&root, &scan.tree, scan.meta.volume_id, scan.method).unwrap();
        (scan.tree, win)
    }

    fn at(&self, path: &str) -> PathBuf {
        self.temp.path().join("scan").join(path)
    }

    /// The folder of the log.
    fn data(&self) -> PathBuf {
        self.journal().parent().unwrap().to_path_buf()
    }

    fn journal(&self) -> PathBuf {
        self.temp
            .path()
            .join("data")
            .join("Gigasift")
            .join("journal")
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

    /// The groups, put together or changed by hand, as a search of the tree of now has them.
    fn as_found(&self, groups: &mut [Group]) {
        let mut sums = Sums::new(&self.tree, |id| self.win.lasting_id(id));
        for group in groups {
            let seen = group.members.iter().map(|&member| sums.of(member).unwrap());
            group.seen = seen.collect();
            group.tree = self.tree.number();
        }
    }

    fn stand<'a>(&'a self, refused: &'a [&'a str], failing: &'a [&'a str]) -> Stand<'a> {
        Stand {
            win: &self.win,
            bin: self.temp.path().join("bin"),
            moves: Cell::new(0),
            refused,
            failing,
            failure: Failure::InUse,
            then: RefCell::new(None),
            moving: RefCell::new(None),
            deleting: RefCell::new(None),
            accepting: RefCell::new(None),
            reopening: RefCell::new(None),
            opened: Cell::new(0),
            opening: RefCell::new(None),
            listing: RefCell::new(None),
            closed: None,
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
        let done = operate_with(plan, &parts, groups, &self.data(), progress);
        done.unwrap().outcome
    }

    /// With what is kept, to free what was moved.
    fn operated(&self, plan: &Plan<'_>, groups: &[Group]) -> Operated<PathBuf> {
        self.operated_on(plan, groups, &self.stand(&[], &[]), &ArchivePlatform)
    }

    fn operated_on(
        &self,
        plan: &Plan<'_>,
        groups: &[Group],
        stand: &Stand<'_>,
        archive: &dyn gigasift_archive::Platform,
    ) -> Operated<PathBuf> {
        let source = DupeSource::new(&self.win, &self.tree);
        let parts = Parts {
            platform: stand,
            source: &source,
            archive,
        };
        operate_with(plan, &parts, groups, &self.data(), &Progress::default()).unwrap()
    }

    fn free_on(&self, operated: Operated<PathBuf>, stand: &Stand<'_>) -> Released<PathBuf> {
        let consent = Irrevocable::confirmed_by_user();
        let progress = Progress::default();
        free_with(operated, consent, stand, Ok(self.data()), &progress)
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

fn scan(root: &Path) -> gigasift_core::scan::ScanOutcome {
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

/// Writes other bytes of the same length and puts the date back: only reading tells.
fn rewrite(path: &Path) {
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    let length = fs::metadata(path).unwrap().len() as usize;
    fs::write(path, "x".repeat(length)).unwrap();
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(modified).unwrap();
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

type Harm = (&'static str, fn(&Path));

const FOLDER_HARMS: [Harm; 4] = [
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
