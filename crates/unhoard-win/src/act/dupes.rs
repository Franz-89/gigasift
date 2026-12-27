//! The files of a scanned tree, as the search for duplicates reads them.

use std::fs::File;
use std::io;

use unhoard_actions::{Kind, PlaceKind};
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{Source, Stamp};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::{IO_REPARSE_TAG_DEDUP, IO_REPARSE_TAG_WOF};

use super::archive::{check_no_writer, named_streams, reparse_tag, standard_info};
use super::hooks::{self, Step};
use super::item::{basic_info, io_error};
use super::places::Protected;
use super::{Held, WinPlatform};

/// An item and what its reparse point, if it has one, asks of whoever reads it.
struct Found {
    held: Held,
    point: Option<u32>,
    /// Its content is what a filter of Windows makes of what the disk holds.
    filtered: bool,
}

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
    ///
    /// A reparse point is refused unless it is one of those whose filter Windows reads them
    /// through: what the disk holds under another need not be the content.
    fn held(&self, node: NodeId) -> io::Result<Found> {
        if !self.tree.contains(node) || self.tree.is_unplaced(node) {
            return Err(refused("the node has no place on the disk"));
        }
        let held = self
            .platform
            .open(&self.tree.path(node))
            .map_err(io_error)?;
        let state = self.platform.state(&held).map_err(io_error)?;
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
        let point = reparse_point(held.item())?;
        let filtered = matches!(point, Some(IO_REPARSE_TAG_WOF | IO_REPARSE_TAG_DEDUP));
        if point.is_some() && !filtered {
            return Err(refused("what it holds is not read as a file is"));
        }
        Ok(Found {
            held,
            point,
            filtered,
        })
    }
}

/// The tag of the reparse point of an open item, if it has one.
fn reparse_point(file: &File) -> io::Result<Option<u32>> {
    let attributes = basic_info(file)?.FileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(None);
    }
    reparse_tag(file, attributes).map(Some)
}

impl Source for DupeSource<'_> {
    type File = File;

    /// Fails while another program has the file open for writing. Once it is open, others can go
    /// on reading, writing, renaming and deleting it.
    fn open(&self, node: NodeId) -> io::Result<File> {
        if self.tree.contains(node) && self.tree.flags(node).contains(Flags::DIRECTORY) {
            return Err(refused("a folder has no content to read"));
        }
        let found = self.held(node)?;
        check_no_writer(found.held.item())?;
        hooks::reached(Step::ReadingChosen);
        let file = WinPlatform::reading(&found.held, found.filtered).map_err(io_error)?;
        // It can have got a tag since the way to read it was chosen.
        if reparse_point(&file)? != found.point {
            return Err(refused("its reparse point has changed"));
        }
        Ok(file)
    }

    /// Fails while another program has the file open for writing. Where the disk keeps no time
    /// of the last change, `changed` is zero and the size and date are all there is.
    fn stamp(&self, file: &File) -> io::Result<Stamp> {
        check_no_writer(file)?;
        let basic = basic_info(file)?;
        let size = standard_info(file)?.EndOfFile;
        Ok(Stamp {
            size: u64::try_from(size).map_err(|_| io::ErrorKind::InvalidData)?,
            modified: basic.LastWriteTime,
            // Whatever is answered, also by FAT or a server, where it may be no more than the
            // time of the last write: one more value to compare can only refuse more.
            changed: basic.ChangeTime.max(0),
        })
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        self.platform
            .names(&self.held(node)?.held)
            .map_err(io_error)
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        let found = self.held(node)?;
        named_streams(found.held.item(), found.point.unwrap_or(0))
    }
}

fn refused(why: &str) -> io::Error {
    io::Error::other(why.to_string())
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
