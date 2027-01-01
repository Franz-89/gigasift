//! A disk with a Bin, held in memory, that answers as [`Platform`] requires.
//!
//! What a test takes away from the disk is kept aside, and what is deleted for
//! good is noted: on drop every file must still be somewhere, except exactly
//! those the test declared the user confirmed, as they were confirmed.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::ControlFlow;
use std::rc::Rc;
use std::thread;

use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};

use crate::contents::{LinkedSizes, scanned};
use crate::platform::{Deletion, Entry, Failure, Kind, NoBin, Platform, RecycleError, Size, State};
use crate::run::{Binned, InBin};
use crate::shrink::{InPlace, Pressed};

const ROOT: usize = 0;
/// The id of an inode is its index plus this.
const FIRST_ID: u64 = 100;
/// Ids from here on are numbered by the scan, not by the disk.
const INVENTED: u64 = 1 << 40;

#[derive(Clone)]
pub struct Inode {
    pub kind: Kind,
    pub logical: u64,
    pub modified: i64,
    pub children: BTreeMap<Vec<u8>, usize>,
    pub in_use: bool,
    pub cloud: bool,
    /// What it takes on the disk, if compressed where it is.
    pub stored: Option<u64>,
    /// It does not get smaller.
    pub solid: bool,
    /// Further flags the scan reports.
    pub flags: Flags,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BinEntry {
    pub receipt: u64,
    /// Where it was, without the root.
    pub path: String,
    pub inode: usize,
    /// The item and all below it as they were when moved: names of one file
    /// elsewhere can still write to it afterwards.
    pub moved: Vec<(String, State)>,
}

pub struct Disk {
    pub inodes: Vec<Inode>,
    pub bin: Vec<BinEntry>,
    next_receipt: u64,
    /// Inodes a name of which was deleted for good.
    destroyed: Vec<usize>,
    /// Those names, as they were then.
    pub deleted: Vec<(String, State)>,
    /// Taken away by someone else.
    pub limbo: Vec<usize>,
    pub bin_disabled: bool,
    pub max_item: u64,
    pub quota: u64,
    used: u64,
    /// Longest path, in bytes and without the root, the Bin takes.
    pub path_limit: Option<u64>,
    /// Lists every folder the other way round.
    pub backwards: bool,
    /// What can still be written.
    pub free: u64,
}

impl Disk {
    pub fn new() -> Self {
        let mut disk = Self {
            inodes: Vec::new(),
            bin: Vec::new(),
            next_receipt: 0,
            destroyed: Vec::new(),
            deleted: Vec::new(),
            limbo: Vec::new(),
            bin_disabled: false,
            max_item: u64::MAX,
            quota: u64::MAX,
            used: 0,
            path_limit: None,
            backwards: false,
            free: u64::MAX,
        };
        disk.inode(Kind::Directory, 0);
        disk
    }

    pub fn inode(&mut self, kind: Kind, logical: u64) -> usize {
        self.inodes.push(Inode {
            kind,
            logical,
            modified: 1,
            children: BTreeMap::new(),
            in_use: false,
            cloud: false,
            stored: None,
            solid: false,
            flags: Flags::default(),
        });
        self.inodes.len() - 1
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        path.split('/')
            .filter(|name| !name.is_empty())
            .try_fold(ROOT, |at, name| {
                self.inodes[at].children.get(name.as_bytes()).copied()
            })
    }

    pub fn get(&mut self, path: &str) -> &mut Inode {
        let at = self.find(path).expect("nothing at the path");
        &mut self.inodes[at]
    }

    fn split<'p>(&self, path: &'p str) -> (usize, &'p str) {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        (self.find(folder).expect("no such folder"), name)
    }

    /// Gives an inode this name, taking away what had it.
    pub fn place(&mut self, path: &str, inode: usize) {
        let (folder, name) = self.split(path);
        let old = self.inodes[folder].children.insert(name.into(), inode);
        self.limbo.extend(old);
    }

    pub fn create(&mut self, path: &str, kind: Kind, logical: u64) -> usize {
        let inode = self.inode(kind, logical);
        self.place(path, inode);
        inode
    }

    pub fn dir(&mut self, path: &str) {
        self.create(path, Kind::Directory, 0);
    }

    pub fn file(&mut self, path: &str, logical: u64) {
        self.create(path, Kind::File, logical);
    }

    pub fn link(&mut self, path: &str) {
        self.create(path, Kind::Link, 0);
    }

    /// A further name of a file.
    pub fn name(&mut self, of: &str, path: &str) {
        let inode = self.find(of).expect("no such file");
        self.place(path, inode);
    }

    pub fn remove(&mut self, path: &str) {
        let (folder, name) = self.split(path);
        let old = self.inodes[folder].children.remove(name.as_bytes());
        self.limbo.extend(old);
    }

    pub fn rename(&mut self, from: &str, to: &str) {
        let (folder, name) = self.split(from);
        let inode = self.inodes[folder].children.remove(name.as_bytes());
        self.place(to, inode.expect("nothing to rename"));
    }

    pub fn exists(&self, path: &str) -> bool {
        self.find(path).is_some()
    }

    /// Every entry below an inode: its path, inode and the number of its folder,
    /// a folder before what it holds.
    pub fn below(&self, top: usize, mut visit: impl FnMut(u64, &[u8], usize) -> ControlFlow<()>) {
        let mut folders = vec![(top, 0)];
        let mut number = 0;
        while let Some((folder, of)) = folders.pop() {
            let mut children: Vec<_> = self.inodes[folder].children.iter().collect();
            if self.backwards {
                children.reverse();
            }
            for (name, &inode) in children {
                number += 1;
                if visit(of, name, inode).is_break() {
                    return;
                }
                if self.inodes[inode].kind == Kind::Directory {
                    folders.push((inode, number));
                }
            }
        }
    }

    fn state(&self, inode: usize) -> State {
        let node = &self.inodes[inode];
        State {
            file_id: FIRST_ID + inode as u64,
            kind: node.kind,
            logical: node.logical,
            modified: node.modified,
            cloud: node.cloud,
        }
    }

    fn accepts(&self, size: &Size, path_length: u64) -> Result<(), NoBin> {
        let below = match size.longest {
            0 => 0,
            longest => 1 + longest,
        };
        if self.bin_disabled {
            Err(NoBin::Disabled)
        } else if size.cloud {
            Err(NoBin::CloudOnly)
        } else if size.logical > self.max_item {
            Err(NoBin::TooLarge)
        } else if size.logical > self.quota.saturating_sub(self.used) {
            Err(NoBin::Full)
        } else if self
            .path_limit
            .is_some_and(|limit| path_length + below > limit)
        {
            Err(NoBin::PathTooLong)
        } else {
            Ok(())
        }
    }

    fn entries(&self, path: &str, top: usize) -> Vec<(String, State)> {
        let mut entries = vec![(path.to_owned(), self.state(top))];
        self.below(top, |folder, name, inode| {
            let above = &entries[folder as usize].0;
            let path = format!("{above}/{}", String::from_utf8_lossy(name));
            entries.push((path, self.state(inode)));
            ControlFlow::Continue(())
        });
        entries
    }

    /// As the Bin sees an item, and whether anything in it is in use.
    fn measure(&self, top: usize) -> (Size, bool) {
        let mut size = Size {
            logical: self.inodes[top].logical,
            entries: 1,
            longest: 0,
            cloud: self.inodes[top].cloud,
        };
        let mut in_use = self.inodes[top].in_use;
        let mut lengths = vec![0];
        self.below(top, |folder, name, inode| {
            let separator = u64::from(folder != 0);
            let length = lengths[folder as usize] + separator + name.len() as u64;
            lengths.push(length);
            size.logical += self.inodes[inode].logical;
            size.entries += 1;
            size.longest = size.longest.max(length);
            in_use |= self.inodes[inode].in_use;
            size.cloud |= self.inodes[inode].cloud;
            ControlFlow::Continue(())
        });
        (size, in_use)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Op {
    Open,
    State,
    Contents,
    /// Once a listing is over.
    Listed,
    BinAccepts,
    Recycle,
    OpenRecycled,
    Delete,
    /// Each entry of a deletion, before its state is read.
    Approve,
}

/// A file or folder the user said yes to delete for good. The id is `None` where
/// the scan made it up; size and date are only those of files.
type Confirmed = (String, Kind, u64, i64, Option<u64>);

fn confirmed(path: String, state: &State, id: Option<u64>) -> Confirmed {
    let file = state.kind == Kind::File;
    let logical = if file { state.logical } else { 0 };
    let modified = if file { state.modified } else { 0 };
    (path, state.kind, logical, modified, id)
}

pub struct Held {
    number: usize,
    inode: usize,
    folder: usize,
    path: String,
    name: Vec<u8>,
    /// The entry of the Bin, if it is one.
    recycled: Option<u64>,
    /// What `state` answered.
    seen: Cell<Option<State>>,
}

type Hook<'a> = Box<dyn FnOnce(&mut Disk) + 'a>;

pub struct Sim<'a> {
    pub disk: RefCell<Disk>,
    hooks: RefCell<Vec<(Op, usize, Hook<'a>)>>,
    fails: HashMap<(Op, usize), Failure>,
    counts: RefCell<HashMap<Op, usize>>,
    opened: Cell<usize>,
    /// The calls, in order; a ledger can write here too.
    pub log: Rc<RefCell<Vec<String>>>,
    /// Keeps no log, for the large tests.
    pub quiet: bool,
    /// The scan numbers the folders itself.
    pub invented: bool,
    pub no_receipts: bool,
    /// No id in the tree is one the disk gave.
    pub no_lasting_ids: bool,
    /// Goes on listing after being told to stop.
    pub ignores_break: bool,
    /// Goes into folders it was told to leave.
    pub ignores_refusal: bool,
    /// The sizes the Bin was asked about.
    pub asked: RefCell<Vec<Size>>,
    confirmed: RefCell<HashSet<Confirmed>>,
}

impl<'a> Sim<'a> {
    pub fn new(build: impl FnOnce(&mut Disk)) -> Self {
        let mut disk = Disk::new();
        build(&mut disk);
        Self {
            disk: RefCell::new(disk),
            hooks: RefCell::default(),
            fails: HashMap::new(),
            counts: RefCell::default(),
            opened: Cell::new(0),
            log: Rc::default(),
            quiet: false,
            invented: false,
            no_receipts: false,
            no_lasting_ids: false,
            ignores_break: false,
            ignores_refusal: false,
            asked: RefCell::default(),
            confirmed: RefCell::default(),
        }
    }

    pub fn change(&self, change: impl FnOnce(&mut Disk)) {
        change(&mut self.disk.borrow_mut());
    }

    /// Changes the disk right before the `nth` call of a kind, counted from 0.
    pub fn at(&self, op: Op, nth: usize, change: impl FnOnce(&mut Disk) + 'a) {
        self.hooks.borrow_mut().push((op, nth, Box::new(change)));
    }

    pub fn fail(&mut self, op: Op, nth: usize, failure: Failure) {
        self.fails.insert((op, nth), failure);
    }

    /// The tree a scan of the disk as it is now would give.
    pub fn scan(&self) -> Tree {
        self.scan_with(|_| {})
    }

    pub fn scan_with(&self, more: impl FnOnce(&mut TreeBuilder)) -> Tree {
        let disk = self.disk.borrow();
        let mut builder = TreeBuilder::new(FIRST_ID, b"root");
        let mut invented = INVENTED;
        let mut folders = vec![(ROOT, FIRST_ID)];
        while let Some((folder, parent_id)) = folders.pop() {
            for (name, &inode) in &disk.inodes[folder].children {
                let state = disk.state(inode);
                let mut file_id = state.file_id;
                if state.kind == Kind::Directory {
                    if self.invented {
                        invented += 1;
                        file_id = invented;
                    }
                    folders.push((inode, file_id));
                }
                builder.add(&Record {
                    file_id,
                    links: &[Link { parent_id, name }],
                    logical: state.logical,
                    allocated: disk.inodes[inode].stored.unwrap_or(state.logical),
                    modified: state.modified,
                    flags: disk.inodes[inode].flags
                        | match state.kind {
                            Kind::File => Flags::default(),
                            Kind::Directory => Flags::DIRECTORY,
                            Kind::Link => Flags::LINK,
                        }
                        | if state.cloud {
                            Flags::CLOUD
                        } else {
                            Flags::default()
                        },
                });
            }
        }
        more(&mut builder);
        builder.finish()
    }

    /// The user says yes to deleting these nodes, with all the tree has below
    /// them.
    pub fn confirm(&self, tree: &Tree, nodes: impl IntoIterator<Item = NodeId>) {
        let mut linked = LinkedSizes::new();
        let mut to_visit: Vec<NodeId> = nodes.into_iter().collect();
        while let Some(node) = to_visit.pop() {
            if self.quiet {
                return;
            }
            let state = scanned(tree, node, &mut linked);
            let path = tree.path(node)[1..].join(&b'/');
            let id = (state.file_id < INVENTED).then_some(state.file_id);
            let path = String::from_utf8_lossy(&path).into_owned();
            self.confirmed
                .borrow_mut()
                .insert(confirmed(path, &state, id));
            to_visit.extend(tree.children(node));
        }
    }

    /// The user says yes to deleting what these items were when moved to the
    /// Bin.
    pub fn confirm_binned(&self, bin: &Binned<u64>) {
        let receipts: HashSet<u64> = bin
            .items()
            .iter()
            .filter_map(InBin::receipt)
            .copied()
            .collect();
        let disk = self.disk.borrow();
        let entries = disk.bin.iter().filter(|e| receipts.contains(&e.receipt));
        for (path, state) in entries.flat_map(|entry| &entry.moved) {
            let id = Some(state.file_id);
            self.confirmed
                .borrow_mut()
                .insert(confirmed(path.clone(), state, id));
        }
    }

    /// Notes that a name is gone for good.
    fn destroy(&self, disk: &mut Disk, path: &str, inode: usize) {
        disk.destroyed.push(inode);
        if !self.quiet {
            let state = disk.state(inode);
            disk.deleted.push((path.to_owned(), state));
        }
    }

    /// Takes the opened item from where it is, the disk or the Bin.
    fn unplace(disk: &mut Disk, held: &Held) {
        match held.recycled {
            Some(receipt) => disk.bin.retain(|entry| entry.receipt != receipt),
            None if disk.inodes[held.folder].children.get(&held.name) == Some(&held.inode) => {
                disk.inodes[held.folder].children.remove(&held.name);
            }
            // Renamed or replaced during the deletion: what has the name now
            // stays.
            None => {}
        }
    }

    /// Where ids do not last, what is in the Bin has other ones.
    fn entry_state(&self, disk: &Disk, inode: usize, recycled: bool) -> State {
        let mut state = disk.state(inode);
        if recycled && self.no_lasting_ids {
            state.file_id += 1 << 20;
        }
        state
    }

    /// Runs the hooks of this call, then fails it if asked to.
    fn call(&self, op: Op, what: impl FnOnce() -> String) -> Result<(), Failure> {
        if !self.quiet && op != Op::Listed {
            self.log.borrow_mut().push(what());
        }
        let nth = {
            let mut counts = self.counts.borrow_mut();
            let count = counts.entry(op).or_default();
            *count += 1;
            *count - 1
        };
        let mut hooks = self.hooks.borrow_mut();
        let mut at = 0;
        while at < hooks.len() {
            if hooks[at].0 == op && hooks[at].1 == nth {
                let (_, _, hook) = hooks.remove(at);
                hook(&mut self.disk.borrow_mut());
            } else {
                at += 1;
            }
        }
        match self.fails.get(&(op, nth)) {
            Some(failure) => Err(failure.clone()),
            None => Ok(()),
        }
    }
}

impl InPlace for Sim<'_> {
    fn on_disk(&self, held: &Held) -> Result<u64, Failure> {
        let inode = &self.disk.borrow().inodes[held.inode];
        Ok(inode.stored.unwrap_or(inode.logical))
    }

    fn compress(&self, held: &Held) -> Result<Pressed, Failure> {
        let inode = &mut self.disk.borrow_mut().inodes[held.inode];
        if inode.in_use {
            return Err(Failure::InUse);
        }
        if inode.stored.is_some() {
            return Ok(Pressed::Already);
        }
        if inode.solid {
            return Ok(Pressed::NotSmaller);
        }
        inode.stored = Some(inode.logical / 2);
        Ok(Pressed::Done)
    }

    fn decompress(&self, held: &Held) -> Result<Pressed, Failure> {
        let disk = &mut *self.disk.borrow_mut();
        let inode = &mut disk.inodes[held.inode];
        let Some(stored) = inode.stored.take() else {
            return Ok(Pressed::Already);
        };
        disk.free -= inode.logical - stored;
        Ok(Pressed::Done)
    }

    fn free_space(&self) -> Result<u64, Failure> {
        Ok(self.disk.borrow().free)
    }
}

impl Platform for Sim<'_> {
    type Held = Held;
    type Receipt = u64;

    fn lasting_id(&self, file_id: u64) -> bool {
        !self.no_lasting_ids && file_id < INVENTED
    }

    fn open(&self, path: &[&[u8]]) -> Result<Held, Failure> {
        let number = self.opened.get();
        self.opened.set(number + 1);
        let names = path.get(1..).unwrap_or_default();
        let joined = || String::from_utf8_lossy(&names.join(&b'/')).into_owned();
        self.call(Op::Open, || format!("open {number} {}", joined()))?;
        let disk = self.disk.borrow();
        let mut folder = ROOT;
        let mut inode = ROOT;
        for &name in names {
            folder = inode;
            // Links and files hold nothing: nothing is found through them.
            let found = disk.inodes[folder].children.get(name);
            inode = *found.ok_or(Failure::Missing)?;
        }
        Ok(Held {
            number,
            inode,
            folder,
            path: joined(),
            name: names.last().copied().unwrap_or_default().to_vec(),
            recycled: None,
            seen: Cell::new(None),
        })
    }

    fn state(&self, held: &Held) -> Result<State, Failure> {
        self.call(Op::State, || format!("state {}", held.number))?;
        let recycled = held.recycled.is_some();
        let state = self.entry_state(&self.disk.borrow(), held.inode, recycled);
        held.seen.set(Some(state));
        Ok(state)
    }

    fn contents(
        &self,
        held: &Held,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        self.call(Op::Contents, || format!("contents {}", held.number))?;
        let disk = self.disk.borrow();
        disk.below(held.inode, |folder, name, inode| {
            let state = self.entry_state(&disk, inode, held.recycled.is_some());
            let told = visit(&Entry {
                folder,
                name,
                state,
            });
            match self.ignores_break {
                true => ControlFlow::Continue(()),
                false => told,
            }
        });
        drop(disk);
        self.call(Op::Listed, String::new)
    }

    fn bin_accepts(&self, held: &Held, size: &Size) -> Result<(), NoBin> {
        self.call(Op::BinAccepts, || format!("bin_accepts {}", held.number))
            .map_err(|_| NoBin::Unknown)?;
        self.asked.borrow_mut().push(*size);
        self.disk.borrow().accepts(size, held.path.len() as u64)
    }

    fn recycle(&self, held: Held) -> Result<Option<u64>, RecycleError> {
        self.call(Op::Recycle, || format!("recycle {}", held.number))
            .map_err(RecycleError::Failed)?;
        let mut disk = self.disk.borrow_mut();
        let there = disk.inodes[held.folder].children.get(&held.name);
        if there != Some(&held.inode) {
            return Err(RecycleError::Failed(Failure::Missing));
        }
        let (size, in_use) = disk.measure(held.inode);
        if in_use {
            return Err(RecycleError::Failed(Failure::InUse));
        }
        disk.accepts(&size, held.path.len() as u64)
            .map_err(RecycleError::NoBin)?;
        disk.inodes[held.folder].children.remove(&held.name);
        disk.used += size.logical;
        let receipt = disk.next_receipt;
        disk.next_receipt += 1;
        let moved = match self.quiet {
            true => Vec::new(),
            false => disk.entries(&held.path, held.inode),
        };
        disk.bin.push(BinEntry {
            receipt,
            path: held.path,
            inode: held.inode,
            moved,
        });
        Ok((!self.no_receipts).then_some(receipt))
    }

    fn open_recycled(&self, receipt: &u64) -> Result<Held, Failure> {
        let number = self.opened.get();
        self.opened.set(number + 1);
        self.call(Op::OpenRecycled, || {
            format!("open_recycled {number} {receipt}")
        })?;
        let disk = self.disk.borrow();
        let entry = disk.bin.iter().find(|entry| entry.receipt == *receipt);
        let entry = entry.ok_or(Failure::Missing)?;
        Ok(Held {
            number,
            inode: entry.inode,
            folder: ROOT,
            path: entry.path.clone(),
            name: Vec::new(),
            recycled: Some(*receipt),
            seen: Cell::new(None),
        })
    }

    fn delete(
        &self,
        held: Held,
        approve: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        self.call(Op::Delete, || format!("delete {}", held.number))?;
        let kind = {
            let disk = self.disk.borrow();
            let there = match held.recycled {
                Some(receipt) => disk.bin.iter().any(|entry| entry.receipt == receipt),
                None => disk.inodes[held.folder].children.get(&held.name) == Some(&held.inode),
            };
            if !there {
                return Err(Failure::Missing);
            }
            disk.inodes[held.inode].kind
        };
        if kind != Kind::Directory {
            let mut disk = self.disk.borrow_mut();
            // Written to since `state`: it must not go.
            let now = self.entry_state(&disk, held.inode, held.recycled.is_some());
            if held.seen.get() != Some(now) {
                return Err(Failure::Other("written to".to_owned()));
            }
            if disk.inodes[held.inode].in_use {
                return Err(Failure::InUse);
            }
            self.destroy(&mut disk, &held.path, held.inode);
            Self::unplace(&mut disk, &held);
            return Ok(Deletion::Whole);
        }

        struct Folder {
            inode: usize,
            number: u64,
            path: String,
            name: Vec<u8>,
            /// Still to be dealt with.
            names: std::vec::IntoIter<Vec<u8>>,
        }
        let listed = |inode: usize, number, path, name| {
            let disk = self.disk.borrow();
            let mut names: Vec<Vec<u8>> = disk.inodes[inode].children.keys().cloned().collect();
            if disk.backwards {
                names.reverse();
            }
            Folder {
                inode,
                number,
                path,
                name,
                names: names.into_iter(),
            }
        };
        let path = match self.quiet {
            true => String::new(),
            false => held.path.clone(),
        };
        let mut folders = vec![listed(held.inode, 0, path, Vec::new())];
        let mut calls = 0;
        while let Some(folder) = folders.last_mut() {
            let Some(name) = folder.names.next() else {
                let Some(done) = folders.pop() else { break };
                let mut disk = self.disk.borrow_mut();
                let node = &disk.inodes[done.inode];
                if !node.children.is_empty() || node.in_use {
                    continue;
                }
                match folders.last() {
                    Some(above) => {
                        if disk.inodes[above.inode].children.get(&done.name) != Some(&done.inode) {
                            continue;
                        }
                        self.destroy(&mut disk, &done.path, done.inode);
                        disk.inodes[above.inode].children.remove(&done.name);
                    }
                    None => {
                        self.destroy(&mut disk, &held.path, done.inode);
                        Self::unplace(&mut disk, &held);
                        return Ok(Deletion::Whole);
                    }
                }
                continue;
            };
            let (above, number) = (folder.inode, folder.number);
            let path = match self.quiet {
                true => String::new(),
                false => format!("{}/{}", folder.path, String::from_utf8_lossy(&name)),
            };
            if self
                .call(Op::Approve, || format!("approve {path}"))
                .is_err()
            {
                continue;
            }
            let opened = {
                let disk = self.disk.borrow();
                let inode = disk.inodes[above].children.get(&name).copied();
                let recycled = held.recycled.is_some();
                inode.map(|inode| (inode, self.entry_state(&disk, inode, recycled)))
            };
            let Some((inode, state)) = opened else {
                continue;
            };
            calls += 1;
            let approved = approve(&Entry {
                folder: number,
                name: &name,
                state,
            });
            if !approved && !(self.ignores_refusal && state.kind == Kind::Directory) {
                continue;
            }
            if state.kind == Kind::Directory {
                folders.push(listed(inode, calls, path, name));
                continue;
            }
            let mut disk = self.disk.borrow_mut();
            if !disk.inodes[inode].in_use {
                self.destroy(&mut disk, &path, inode);
                disk.inodes[above].children.remove(&name);
            }
        }
        let (size, _) = self.disk.borrow().measure(held.inode);
        Ok(Deletion::Partial { left: size.entries })
    }
}

/// No action may lose a file: each is on the disk, in the Bin, was taken away
/// by the test itself, or was deleted as the user confirmed.
impl Drop for Sim<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        let disk = self.disk.borrow();
        let mut found = vec![false; disk.inodes.len()];
        let bin = disk.bin.iter().map(|binned| binned.inode);
        let gone = disk.limbo.iter().chain(&disk.destroyed).copied();
        let mut to_visit: Vec<usize> = bin.chain(gone).collect();
        to_visit.push(ROOT);
        while let Some(inode) = to_visit.pop() {
            if !std::mem::replace(&mut found[inode], true) {
                to_visit.extend(disk.inodes[inode].children.values());
            }
        }
        assert!(found.iter().all(|&found| found), "a file has been lost");
        let allowed = self.confirmed.borrow();
        for (path, state) in &disk.deleted {
            let exact = confirmed(path.clone(), state, Some(state.file_id));
            let numbered = confirmed(path.clone(), state, None);
            assert!(
                allowed.contains(&exact) || allowed.contains(&numbered),
                "{path} was deleted and nobody confirmed it as it was: {state:?}"
            );
        }
    }
}
