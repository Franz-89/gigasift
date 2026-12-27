//! The files of a scanned tree, as the search for duplicates reads them.

use std::fs::File;
use std::io;

use unhoard_actions::{Failure, Kind, PlaceKind};
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{Source, Stamp};

use super::archive::{basic_info, named_streams, reparse_holds_data, reparse_tag, standard_info};
use super::places::Protected;
use super::{Held, WinPlatform};

/// The files of `tree` on the disk that `platform` was made for. Each is opened as the actions
/// open what they act on, and nothing that is only in the cloud is read.
pub struct DupeSource<'t> {
    platform: &'t WinPlatform,
    tree: &'t Tree,
}

impl<'t> DupeSource<'t> {
    pub fn new(platform: &'t WinPlatform, tree: &'t Tree) -> Self {
        Self { platform, tree }
    }

    /// The item of a node, if what is at its path is still what was scanned: by its id where
    /// that stays with a file, and for a file elsewhere by its size and date.
    fn held(&self, node: NodeId) -> io::Result<Held> {
        if !self.tree.contains(node) || self.tree.is_unplaced(node) {
            return Err(refused("the node has no place on the disk"));
        }
        let held = self.platform.open(&self.tree.path(node)).map_err(error)?;
        let state = self.platform.state(&held).map_err(error)?;
        if state.cloud {
            return Err(refused("it is only in the cloud"));
        }
        let folder = self.tree.flags(node).contains(Flags::DIRECTORY);
        let kind = if folder { Kind::Directory } else { Kind::File };
        let id = self.tree.file_id(node);
        let same = if self.platform.lasting_id(id) {
            state.file_id == id
        } else {
            // A folder of the tree has no size or date of its own to compare.
            let totals = self.tree.totals(node);
            folder || (state.logical, state.modified) == (totals.logical, totals.newest)
        };
        if state.kind != kind || self.tree.flags(node).contains(Flags::LINK) || !same {
            return Err(refused("it is not what was scanned"));
        }
        Ok(held)
    }
}

impl Source for DupeSource<'_> {
    type File = File;

    /// Other programs can go on reading, writing, renaming and deleting the file: what they
    /// write shows in its [stamp](Source::stamp).
    fn open(&self, node: NodeId) -> io::Result<File> {
        if self.tree.contains(node) && self.tree.flags(node).contains(Flags::DIRECTORY) {
            return Err(refused("a folder has no content to read"));
        }
        WinPlatform::reading(&self.held(node)?).map_err(error)
    }

    fn stamp(&self, file: &File) -> io::Result<Stamp> {
        let basic = basic_info(file)?;
        let size = standard_info(file)?.EndOfFile;
        Ok(Stamp {
            size: u64::try_from(size).map_err(|_| io::ErrorKind::InvalidData)?,
            modified: basic.LastWriteTime,
            changed: basic.ChangeTime,
        })
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        self.platform.names(&self.held(node)?).map_err(error)
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        let held = self.held(node)?;
        let item = held.item();
        let attributes = basic_info(item)?.FileAttributes;
        let tag = reparse_tag(item, attributes)?;
        Ok(reparse_holds_data(attributes, tag) || named_streams(item)?)
    }
}

fn refused(why: &str) -> io::Error {
    io::Error::other(why.to_string())
}

/// The search tells a file that is gone by the kind of the error.
fn error(failure: Failure) -> io::Error {
    match failure {
        Failure::Missing => io::ErrorKind::NotFound.into(),
        Failure::Denied => io::ErrorKind::PermissionDenied.into(),
        Failure::InUse => io::Error::new(io::ErrorKind::ResourceBusy, "another program uses it"),
        Failure::Other(why) => io::Error::other(why),
    }
}

/// Folders the duplicate search leaves out: Windows, programs, app data, other profiles.
pub fn excluded_from_duplicates(tree: &Tree, protected: &Protected) -> Vec<NodeId> {
    let places = protected.places.iter().filter(|place| {
        matches!(
            place.kind,
            PlaceKind::Locked | PlaceKind::Program | PlaceKind::OtherProfile | PlaceKind::OwnData
        )
    });
    let mut excluded: Vec<NodeId> = places
        .map(|place| place.node)
        .chain(protected.applications.iter().copied())
        .filter(|&node| tree.contains(node))
        .collect();
    excluded.sort_unstable_by_key(|node| node.0);
    excluded.dedup();
    excluded
}
