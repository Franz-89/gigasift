//! Acting on what was scanned: apart from the scan, which only ever reads.

use std::ffi::OsString;
use std::io;
use std::path::Path;

use unhoard_core::scan::Method;
use unhoard_core::tree::Tree;

use crate::volume::QuietErrors;
use crate::walk::{absolute, narrow_id, verbatim};

mod archive;
mod delete;
mod dupes;
mod hooks;
mod item;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "nothing public runs it until the Bin is there")
)]
mod operate;
pub mod places;

pub use archive::ArchivePlatform;
pub use dupes::{DupeFile, DupeSource, excluded_from_duplicates};
pub use operate::{Altered, Operated, Released, Unkept, Withheld, journal_path, left_without_copy};

#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub use hooks::{
    Change, Listed, NoJournal, OldDisk, Refused, Step, at, forget, forget_ids, list_as, misreport,
    no_journal, old_disk, refuse, reopen_as,
};
pub use item::Held;
use item::Mark;

/// The disk that one tree was scanned from, as the actions on that tree see it.
pub struct WinPlatform {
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
    method: Method,
}

impl WinPlatform {
    /// `root` is what was scanned. Fails if it is no longer the volume or folder of the scan.
    ///
    /// `method` is that of the [`ScanOutcome`](unhoard_core::scan::ScanOutcome), not the one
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
                format!("{} is not what was scanned", root.display()),
            ));
        }
        let opened = verbatim(&root);
        let (folder, facts) = item::open_root(&opened)?;
        let mark = Mark::of(&folder, &facts)?;
        // Zero is what a volume without a number has, and so any other one like it.
        let same_volume = volume_id != 0 && facts.id == volume_id;
        let same_folder = match method {
            Method::FileIndex => mark.id().and_then(narrow_id) == Some(tree.file_id(tree.root())),
            Method::Walk => true,
        };
        if !same_volume || !same_folder {
            return Err(io::Error::other(format!(
                "{} is not the volume that was scanned",
                root.display()
            )));
        }
        Ok(Self {
            root: opened,
            root_name,
            mark,
            checked: facts.checked,
            // Where files cannot have several names, as on FAT, an id is only a place.
            lasting: facts.checked.is_some() && facts.hard_links,
            method,
        })
    }
}
