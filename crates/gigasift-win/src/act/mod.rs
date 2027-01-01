//! Acting on what was scanned: apart from the scan, which only ever reads.
//!
//! A program acts only through [`operate`], [`free`] and [`delete_for_good`]: they keep the
//! journal, read the protected places anew and check the copies and archives that stand for what
//! goes. [`WinPlatform`], its functions and its `Platform` implementation are public for the
//! contract of `gigasift-actions` and for its tests, and do none of that: calling them acts on the
//! disk as calling Windows would.

use std::ffi::OsString;
use std::io;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::Mutex;

use gigasift_actions::{Deletion, Entry, Failure, NoBin, Platform, RecycleError, Size, State};
use gigasift_core::scan::Method;
use gigasift_core::tree::Tree;

use crate::volume::QuietErrors;
use crate::walk::{absolute, narrow_id, verbatim};

mod archive;
mod bin;
mod delete;
pub(crate) mod dupes;
mod hooks;
pub(crate) mod item;
mod operate;
pub mod places;
pub(crate) mod preview;
mod shrink;

pub use archive::{ArchivePlatform, NoArchive, no_archive};
pub use bin::Receipt;
pub use dupes::{
    ChosenFolder, DupeFile, DupeSource, LeftOut, excluded_from_chosen_folder,
    excluded_from_duplicates,
};
pub use operate::{
    Altered, LostCopies, NotBegun, Operated, Released, SecondReview, Unkept, Withheld,
    delete_for_good, disk_path, estimate_zip, free, journal_path, left_without_copy, log_uninstall,
    log_uninstalled, operate,
};

use bin::{Cards, Shell};
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub use hooks::{
    Change, Frozen, Listed, Muted, NoJournal, OldDisk, Refused, Step, at, forget, forget_ids,
    freeze_clock, list_as, misreport, mute_shell, no_journal, old_disk, refuse, refuse_with,
    refused_places, reopen_as, use_the_bin,
};
pub use item::{Held, unopenable, unopenable_in};
use item::{Mark, marked_root};
pub(crate) use operate::estimate_zip_at;
pub use shrink::{estimate_item, operate_in_place};

/// The disk that one tree was scanned from, as the actions on that tree see it.
pub struct WinPlatform {
    /// [`Tree::number`] of what was scanned.
    tree_number: u64,
    /// The full path of what was scanned, with no length limit.
    root: OsString,
    /// The name the tree has for it.
    root_name: Vec<u8>,
    /// What was there when this was made, which had to be what was scanned.
    mark: Mark,
    /// The volume every opened entry is on, where ids can tell one from another.
    checked: Option<u64>,
    /// Whether the volume gives its files ids that stay theirs.
    lasting: bool,
    /// Whether what was scanned lies in a Bin, wherever its path leads.
    binned: bool,
    /// Whether what was scanned is on a share, where nothing tells where a volume starts.
    shared: bool,
    method: Method,
    /// What was read in the Bin of this volume.
    cards: Mutex<Cards>,
    shell: Shell,
}

impl WinPlatform {
    pub(crate) fn read_root_mark(root: &Path) -> io::Result<Mark> {
        let _quiet = QuietErrors::new();
        marked_root(&verbatim(&absolute(root)?)).map(|(_, _, mark)| mark)
    }

    pub(crate) fn root_mark(&self) -> Mark {
        self.mark
    }

    /// `root` is what was scanned. Fails if it is no longer the volume or folder of the scan.
    /// [`operate`] acts only through the platform made for the tree of the plan, which
    /// [`Tree::apply`] keeps the same: another scan needs another platform. [`free`] takes any
    /// of the same volume and folder.
    ///
    /// `method` is that of the [`ScanOutcome`](gigasift_core::scan::ScanOutcome), not the one
    /// that was asked for.
    ///
    /// Fails too where a path of this computer leads to a server through a link, which only a
    /// root that is itself on one may do, and where nothing tells one file from another when it
    /// is opened again, as on a server that gives no ids.
    ///
    /// The tree of a folder scan does not have the id of its root. There another folder put in
    /// its place on the same volume before this is called goes unnoticed here, and only the
    /// check of each item stands against it; after this, [`open`](Self::open) refuses it.
    pub fn new(root: &Path, tree: &Tree, volume_id: u64, method: Method) -> io::Result<Self> {
        let _quiet = QuietErrors::new();
        let root = absolute(root)?;
        let root_name = tree.name(tree.root()).to_vec();
        if root.as_os_str().as_encoded_bytes() != root_name {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                ChangedRoot(format!("{} is not what was scanned", root.display())),
            ));
        }
        let opened = verbatim(&root);
        let (folder, facts, mark) = marked_root(&opened)?;
        // Zero is what a volume without a number has, and so any other one like it.
        let same_volume = volume_id != 0 && facts.id == volume_id;
        let same_folder = match method {
            Method::FileIndex => mark.id().and_then(narrow_id) == Some(tree.file_id(tree.root())),
            Method::Walk => true,
        };
        if !same_volume || !same_folder {
            return Err(io::Error::other(ChangedRoot(format!(
                "{} is not the volume that was scanned",
                root.display()
            ))));
        }
        Ok(Self {
            tree_number: tree.number(),
            root: opened,
            root_name,
            mark,
            checked: facts.checked,
            lasting: facts.lasting_ids(),
            binned: bin::is_below_a_bin(&item::place_of(&folder)?, facts.remote),
            shared: facts.remote,
            method,
            cards: Mutex::default(),
            shell: Shell::default(),
        })
    }
}

#[derive(Debug)]
pub(crate) struct ChangedRoot(String);

impl std::fmt::Display for ChangedRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ChangedRoot {}

/// Each does what the function of the same name does, which says more.
impl Platform for WinPlatform {
    type Held = Held;
    type Receipt = Receipt;

    fn lasting_id(&self, file_id: u64) -> bool {
        self.lasting_id(file_id)
    }

    fn open(&self, path: &[&[u8]]) -> Result<Held, Failure> {
        self.open(path)
    }

    fn state(&self, held: &Held) -> Result<State, Failure> {
        self.state(held)
    }

    fn contents(
        &self,
        held: &Held,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        self.contents(held, visit)
    }

    fn bin_accepts(&self, held: &Held, size: &Size) -> Result<(), NoBin> {
        self.bin_accepts(held, size)
    }

    fn recycle(&self, held: Held) -> Result<Option<Receipt>, RecycleError> {
        self.recycle(held)
    }

    fn open_recycled(&self, receipt: &Receipt) -> Result<Held, Failure> {
        self.open_recycled(receipt)
    }

    fn delete(
        &self,
        held: Held,
        approve: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        self.delete(held, approve)
    }
}
