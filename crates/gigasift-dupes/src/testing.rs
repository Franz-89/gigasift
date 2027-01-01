//! Trees built by hand and a disk held in memory, for the tests.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};

use crate::{Source, Stamp};

pub(crate) const ROOT_FILE_ID: u64 = 1;
pub(crate) const BIG: u64 = 2 << 20;

/// Builds trees whose node ids follow the order of the additions.
pub(crate) struct Fixture {
    pub(crate) builder: TreeBuilder,
    added: u32,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self {
            builder: TreeBuilder::new(ROOT_FILE_ID, b"root"),
            added: 0,
        }
    }

    pub(crate) fn add(&mut self, parent: NodeId, file_id: u64, size: u64, flags: Flags) -> NodeId {
        self.entry(parent, file_id, b"n", size, 0, flags)
    }

    /// An entry that takes as much space on the disk as its size.
    pub(crate) fn entry(
        &mut self,
        parent: NodeId,
        file_id: u64,
        name: &[u8],
        size: u64,
        modified: i64,
        flags: Flags,
    ) -> NodeId {
        self.sized(parent, file_id, name, (size, size), modified, flags)
    }

    /// An entry given its logical and allocated bytes.
    pub(crate) fn sized(
        &mut self,
        parent: NodeId,
        file_id: u64,
        name: &[u8],
        (logical, allocated): (u64, u64),
        modified: i64,
        flags: Flags,
    ) -> NodeId {
        let parent_id = match parent.0 {
            0 => ROOT_FILE_ID,
            n => u64::from(n) + 100,
        };
        self.builder.add(&Record {
            file_id,
            links: &[Link { parent_id, name }],
            logical,
            allocated,
            modified,
            flags,
        });
        self.added += 1;
        NodeId(self.added)
    }

    pub(crate) fn next_file_id(&self) -> u64 {
        u64::from(self.added) + 101
    }

    pub(crate) fn file(&mut self, parent: NodeId, size: u64, flags: Flags) -> NodeId {
        self.add(parent, self.next_file_id(), size, flags)
    }

    pub(crate) fn dir(&mut self, parent: NodeId, flags: Flags) -> NodeId {
        self.add(parent, self.next_file_id(), 0, flags | Flags::DIRECTORY)
    }

    pub(crate) fn finish(self) -> Tree {
        self.builder.finish()
    }
}

pub(crate) const TOP: NodeId = NodeId(0);

/// What can go wrong with one file of the [`Disk`].
#[derive(Clone, Copy, Default)]
pub(crate) struct Faults {
    pub(crate) no_open: bool,
    /// Reading fails once this many bytes of the file were served.
    pub(crate) fail_after: Option<u64>,
    /// The change time moves as soon as content is read.
    pub(crate) touched_by_reading: bool,
    /// The size reported by the stamp, when it is not the length of the content.
    pub(crate) reported_size: Option<u64>,
    /// The first read is interrupted.
    pub(crate) interrupted: bool,
    pub(crate) panics: bool,
    /// This call is interrupted every time, and the search gets cancelled.
    pub(crate) stuck: Option<Call>,
    /// Data that the content does not cover.
    pub(crate) extra_data: bool,
    /// What happens to another node when this file is first read.
    pub(crate) on_read: Option<(NodeId, Meanwhile)>,
}

#[derive(Clone, Copy)]
pub(crate) enum Meanwhile {
    Touch,
    Remove,
    AddName,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Call {
    Open,
    Stamp,
    Seek,
    Read,
}

#[derive(Default)]
struct Entry {
    content: Arc<Vec<u8>>,
    modified: i64,
    faults: Faults,
    opens: u64,
    served: u64,
}

#[derive(Default)]
struct State {
    files: HashMap<NodeId, Entry>,
    listings: HashMap<NodeId, Vec<Vec<u8>>>,
    /// Nodes in the order they were opened.
    opened: Vec<NodeId>,
    open_now: usize,
    most_open: usize,
    /// Cancels the progress once this many bytes were served in all.
    cancel: Option<(u64, Arc<Progress>)>,
    served: u64,
    interrupts: u32,
    /// Whether its ids do not stay with their files.
    ids_pass_on: bool,
    /// How often it was asked about an id.
    ids_asked: u64,
    /// Cancelled when it is first asked about an id.
    cancel_at_id: Option<Arc<Progress>>,
}

impl State {
    fn happen(&mut self, node: NodeId, action: Meanwhile) {
        match action {
            Meanwhile::Touch => self.files.entry(node).or_default().modified += 1,
            Meanwhile::Remove => {
                self.files.remove(&node);
            }
            Meanwhile::AddName => self.listings.entry(node).or_default().push(b"new".to_vec()),
        }
    }

    /// Cancels on the third interruption and gives up long after, so that a
    /// search that goes on retrying fails instead of hanging.
    fn check_stuck(&mut self, node: NodeId, call: Call) -> io::Result<()> {
        if self.files.get(&node).and_then(|e| e.faults.stuck) != Some(call) {
            return Ok(());
        }
        self.interrupts += 1;
        if self.interrupts == 3
            && let Some((_, progress)) = &self.cancel
        {
            progress.cancel();
        }
        if self.interrupts > 1000 {
            return Err(io::Error::other("retried for too long"));
        }
        Err(io::ErrorKind::Interrupted.into())
    }
}

/// An in-memory [`Source`] that counts what is asked of it.
#[derive(Default)]
pub(crate) struct Disk(Arc<Mutex<State>>);

pub(crate) struct Handle {
    node: NodeId,
    content: Arc<Vec<u8>>,
    at: u64,
    state: Arc<Mutex<State>>,
}

impl Disk {
    pub(crate) fn put(&self, node: NodeId, content: Vec<u8>) {
        self.entry(node, |entry| entry.content = Arc::new(content));
    }

    /// Lists every directory of the tree as the tree has it.
    pub(crate) fn mirror(&self, tree: &Tree) {
        let mut state = self.0.lock().unwrap();
        let ids = (0..tree.id_limit() as u32).map(NodeId);
        for node in ids.filter(|&id| tree.contains(id)) {
            if tree.flags(node).contains(Flags::DIRECTORY) {
                let names = tree.children(node).map(|c| tree.name(c).to_vec());
                state.listings.insert(node, names.collect());
            }
        }
    }

    pub(crate) fn set_listing(&self, node: NodeId, names: &[&str]) {
        let names = names.iter().map(|name| name.as_bytes().to_vec());
        let mut state = self.0.lock().unwrap();
        state.listings.insert(node, names.collect());
    }

    pub(crate) fn forget_lasting(&self, forget: bool) {
        self.0.lock().unwrap().ids_pass_on = forget;
    }

    /// The file or directory is no longer there.
    pub(crate) fn remove(&self, node: NodeId) {
        let mut state = self.0.lock().unwrap();
        state.files.remove(&node);
        state.listings.remove(&node);
    }

    /// The date of a file, zero until it is told.
    pub(crate) fn date(&self, node: NodeId, modified: i64) {
        self.entry(node, |entry| entry.modified = modified);
    }

    pub(crate) fn cancel_at_id(&self, progress: &Arc<Progress>) {
        self.0.lock().unwrap().cancel_at_id = Some(Arc::clone(progress));
    }

    pub(crate) fn ids_asked(&self) -> u64 {
        self.0.lock().unwrap().ids_asked
    }

    pub(crate) fn touch(&self, node: NodeId) {
        self.entry(node, |entry| entry.modified += 1);
    }

    pub(crate) fn set_faults(&self, node: NodeId, faults: Faults) {
        self.entry(node, |entry| entry.faults = faults);
    }

    pub(crate) fn cancel_after(&self, bytes: u64, progress: &Arc<Progress>) {
        let mut state = self.0.lock().unwrap();
        state.cancel = Some((state.served + bytes, Arc::clone(progress)));
    }

    pub(crate) fn opens(&self, node: NodeId) -> u64 {
        self.entry(node, |entry| entry.opens)
    }

    /// Content bytes read from the node.
    pub(crate) fn served(&self, node: NodeId) -> u64 {
        self.entry(node, |entry| entry.served)
    }

    pub(crate) fn served_in_all(&self) -> u64 {
        self.0.lock().unwrap().served
    }

    pub(crate) fn interrupts(&self) -> u32 {
        self.0.lock().unwrap().interrupts
    }

    pub(crate) fn most_open(&self) -> usize {
        self.0.lock().unwrap().most_open
    }

    pub(crate) fn opened(&self) -> Vec<NodeId> {
        self.0.lock().unwrap().opened.clone()
    }

    fn entry<T>(&self, node: NodeId, f: impl FnOnce(&mut Entry) -> T) -> T {
        f(self.0.lock().unwrap().files.entry(node).or_default())
    }
}

impl Source for Disk {
    type File = Handle;

    fn open(&self, node: NodeId) -> io::Result<Handle> {
        let mut state = self.0.lock().unwrap();
        state.check_stuck(node, Call::Open)?;
        let entry = state.files.get_mut(&node).ok_or(io::ErrorKind::NotFound)?;
        if entry.faults.no_open {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        entry.opens += 1;
        let content = Arc::clone(&entry.content);
        state.opened.push(node);
        state.open_now += 1;
        state.most_open = state.most_open.max(state.open_now);
        Ok(Handle {
            node,
            content,
            at: 0,
            state: Arc::clone(&self.0),
        })
    }

    fn stamp(&self, file: &Handle) -> io::Result<Stamp> {
        let mut state = self.0.lock().unwrap();
        state.check_stuck(file.node, Call::Stamp)?;
        let entry = &state.files[&file.node];
        Ok(Stamp {
            size: entry
                .faults
                .reported_size
                .unwrap_or(file.content.len() as u64),
            modified: entry.modified,
            changed: i64::from(entry.faults.touched_by_reading && entry.served > 0),
        })
    }

    fn modified(&self, stamp: &Stamp) -> i64 {
        stamp.modified
    }

    fn lasting_id(&self, _: u64) -> bool {
        let mut state = self.0.lock().unwrap();
        state.ids_asked += 1;
        if let Some(progress) = &state.cancel_at_id {
            progress.cancel();
        }
        !state.ids_pass_on
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        let state = self.0.lock().unwrap();
        let names = state.listings.get(&node);
        names.cloned().ok_or(io::ErrorKind::NotFound.into())
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        let state = self.0.lock().unwrap();
        Ok(state.files.get(&node).is_some_and(|e| e.faults.extra_data))
    }
}

impl Read for Handle {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut state = self.state.lock().unwrap();
        state.check_stuck(self.node, Call::Read)?;
        let entry = state.files.get_mut(&self.node).unwrap();
        if entry.faults.panics {
            drop(state);
            panic!("the source panicked");
        }
        if let Some((node, action)) = entry.faults.on_read.take() {
            state.happen(node, action);
        }
        let entry = state
            .files
            .get_mut(&self.node)
            .ok_or(io::ErrorKind::NotFound)?;
        if std::mem::take(&mut entry.faults.interrupted) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let start = (self.at as usize).min(self.content.len());
        let mut len = buffer.len().min(self.content.len() - start);
        if let Some(limit) = entry.faults.fail_after {
            if entry.served >= limit {
                return Err(io::Error::other("bad sector"));
            }
            len = len.min((limit - entry.served) as usize);
        }
        buffer[..len].copy_from_slice(&self.content[start..start + len]);
        self.at += len as u64;
        entry.served += len as u64;
        state.served += len as u64;
        if let Some((after, progress)) = &state.cancel
            && state.served >= *after
        {
            progress.cancel();
        }
        Ok(len)
    }
}

impl Seek for Handle {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Start(at) = to else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        self.state
            .lock()
            .unwrap()
            .check_stuck(self.node, Call::Seek)?;
        self.at = at;
        Ok(at)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.open_now -= 1;
        }
    }
}
