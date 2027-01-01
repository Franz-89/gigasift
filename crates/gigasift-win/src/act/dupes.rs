//! The files of a scanned tree, as the search for duplicates reads them.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Mutex, MutexGuard, PoisonError};

use gigasift_actions::{Kind, PlaceKind};
use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::{Source, Stamp};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::{IO_REPARSE_TAG_DEDUP, IO_REPARSE_TAG_WOF};

use super::archive::{
    check_no_writer, compressed_in_place, named_streams, reparse_tag, standard_info,
};
use super::bin::is_taken_for_a_bin;
use super::hooks::{self, Step};
use super::item::{Stamped, basic_info, io_error};
use super::places::{Protected, Share};
use super::{Held, WinPlatform};
use crate::reparse::{is_away, is_cloud};

/// What says how the content of a file is to be got from what the disk holds.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(super) struct Form {
    /// The tag of its reparse point, if it has one.
    pub point: Option<u32>,
    /// Compressed into a stream of its own, which need not show as a reparse point.
    in_place: bool,
    /// Not all of its content is here: see [`is_away`].
    pub away: bool,
}

impl Form {
    pub fn of(file: &File) -> io::Result<Self> {
        let attributes = basic_info(file)?.FileAttributes;
        let point = if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            None
        } else {
            Some(reparse_tag(file, attributes)?)
        };
        Ok(Self {
            point,
            in_place: compressed_in_place(file),
            away: is_away(attributes, point.unwrap_or(0)),
        })
    }
}

/// An item and what its form asks of whoever reads it.
struct Found {
    held: Held,
    form: Form,
    /// Its content is what a filter of Windows makes of what the disk holds.
    filtered: bool,
}

/// A file open to be read. How it is read was chosen on the form it had, so [`Source::stamp`]
/// fails once it has another: what has been read through it may not be its content.
#[derive(Debug)]
pub struct DupeFile {
    node: NodeId,
    file: File,
    form: Form,
}

impl DupeFile {
    fn check_form(&self) -> io::Result<()> {
        if Form::of(&self.file)? != self.form {
            return Err(refused("its reparse point or compression has changed"));
        }
        Ok(())
    }
}

impl Read for DupeFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl Seek for DupeFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

/// The files of `tree` on the disk that `platform` was made for. Each is opened as the actions
/// open what they act on, and nothing that is only in the cloud is read.
pub struct DupeSource<'t> {
    platform: &'t WinPlatform,
    tree: &'t Tree,
    watched: Mutex<Option<Watched>>,
}

/// The one file of which is noted what it is while it is read.
struct Watched {
    node: NodeId,
    read: Sighting,
}

/// What the handle a file is read through told of it.
#[derive(Clone, Copy)]
enum Sighting {
    Not,
    As(Stamped),
    /// Two answers differed.
    Changed,
}

impl<'t> DupeSource<'t> {
    pub fn new(platform: &'t WinPlatform, tree: &'t Tree) -> Self {
        Self {
            platform,
            tree,
            watched: Mutex::default(),
        }
    }

    fn watched(&self) -> MutexGuard<'_, Option<Watched>> {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From here on notes what the file of `node` is while it is read, and forgets any before.
    pub(super) fn watch(&self, node: NodeId) {
        *self.watched() = Some(Watched {
            node,
            read: Sighting::Not,
        });
    }

    /// What the file of `node`, which is watched, was while it was read, from before its first
    /// byte to after its last, if it was read and was the same all along.
    pub(super) fn read_as(&self, node: NodeId) -> Option<Stamped> {
        match self.watched().as_ref()? {
            Watched {
                node: watched,
                read: Sighting::As(read),
            } if *watched == node => Some(*read),
            _ => None,
        }
    }

    fn note(&self, file: &DupeFile) -> io::Result<()> {
        let mut watched = self.watched();
        let Some(watched) = watched.as_mut().filter(|watched| watched.node == file.node) else {
            return Ok(());
        };
        let now = Stamped::of(&file.file)?;
        watched.read = match watched.read {
            Sighting::Not => Sighting::As(now),
            Sighting::As(before) if before == now => watched.read,
            _ => Sighting::Changed,
        };
        Ok(())
    }

    /// The item of a node, if what is at its path is still what was scanned: by its id where
    /// that stays with a file, and for a file elsewhere by its size and date.
    ///
    /// A reparse point is refused unless it is one of those whose filter Windows reads them
    /// through, or that of a cloud on a file that is wholly on the disk: what the disk holds
    /// under another need not be the content. Such a file is opened as it is on the disk, asking
    /// for no recall, and is refused as soon as it is seen to be no longer wholly there, before
    /// and after reading. A provider can still take content away between those two looks; whether
    /// a read then fails, fetches it or gives holes was not tried with a real provider.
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
            return Err(refused(
                "it is not all on this disk: in the cloud, or marked as offline",
            ));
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
        let form = Form::of(held.item())?;
        let point = form.point;
        let filtered = matches!(point, Some(IO_REPARSE_TAG_WOF | IO_REPARSE_TAG_DEDUP));
        let downloaded = point.is_some_and(is_cloud);
        if form.away || point.is_some() && !filtered && !downloaded {
            return Err(refused("what it holds is not read as a file is"));
        }
        Ok(Found {
            held,
            form,
            filtered,
        })
    }
}

impl Source for DupeSource<'_> {
    type File = DupeFile;

    /// Fails while another program has the file open for writing. Once it is open, others can go
    /// on reading, writing, renaming and deleting it.
    fn open(&self, node: NodeId) -> io::Result<DupeFile> {
        if self.tree.contains(node) && self.tree.flags(node).contains(Flags::DIRECTORY) {
            return Err(refused("a folder has no content to read"));
        }
        let found = self.held(node)?;
        check_no_writer(found.held.item())?;
        hooks::reached(Step::ReadingChosen);
        let file = WinPlatform::reading(&found.held, found.filtered).map_err(io_error)?;
        let file = DupeFile {
            node,
            file,
            form: found.form,
        };
        // It can have changed since the way to read it was chosen.
        file.check_form()?;
        Ok(file)
    }

    fn modified(&self, stamp: &Stamp) -> i64 {
        self.platform.unix_time(stamp.modified)
    }

    fn lasting_id(&self, file_id: u64) -> bool {
        self.platform.lasting_id(file_id)
    }

    /// Fails while another program has the file open for writing. Where the disk keeps no time
    /// of the last change, `changed` is zero and the size and date are all there is.
    fn stamp(&self, file: &DupeFile) -> io::Result<Stamp> {
        file.check_form()?;
        self.note(file)?;
        let file = &file.file;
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
        named_streams(found.held.item(), found.form.point.unwrap_or(0))
    }
}

fn refused(why: &str) -> io::Error {
    io::Error::other(why.to_string())
}

pub(crate) fn bins_below_the_root(tree: &Tree) -> Vec<NodeId> {
    let mut bins = Vec::new();
    let mut folders = vec![tree.root()];
    while let Some(folder) = folders.pop() {
        for child in tree.children(folder) {
            if !tree.flags(child).contains(Flags::DIRECTORY) {
                continue;
            }
            if is_taken_for_a_bin(tree.name(child), true) {
                bins.push(child);
            } else {
                folders.push(child);
            }
        }
    }
    bins
}

/// Folders the duplicate search leaves out: Windows, programs, app data, other profiles, and
/// the Bins of a share.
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
    match protected.share {
        Share::No => {}
        Share::Yes => excluded.extend(bins_below_the_root(tree)),
        Share::InABin => excluded.push(tree.root()),
    }
    excluded.sort_unstable_by_key(|node| node.0);
    excluded.dedup();
    excluded
}

/// What a search of a folder that a person chose leaves out.
#[derive(Debug, PartialEq, Eq)]
pub struct ChosenFolder {
    pub excluded: Vec<NodeId>,
    /// A search of a whole disk leaves this folder out, as programs keep their data there:
    /// whoever searches it must be told.
    pub left_out_place: bool,
}

/// Why a chosen folder is not searched at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftOut {
    /// Windows, or a program.
    Software,
    /// A folder that Windows keeps for itself, such as a Recycle Bin.
    System,
    OtherProfile,
}

/// [`excluded_from_duplicates`] for a search of the folder that was scanned because a person
/// chose it: the places that hold the folder itself do not count, unless they are Windows,
/// programs, other profiles or Bins. Those below it count as always.
pub fn excluded_from_chosen_folder(
    tree: &Tree,
    protected: &Protected,
) -> Result<ChosenFolder, LeftOut> {
    let root = tree.root();
    let holds = |kind| {
        let mut places = protected.places.iter();
        places.any(|place| place.node == root && place.kind == kind)
    };
    if holds(PlaceKind::OtherProfile) {
        return Err(LeftOut::OtherProfile);
    }
    if protected.in_software || holds(PlaceKind::Program) {
        return Err(LeftOut::Software);
    }
    if protected.share == Share::InABin || holds(PlaceKind::Locked) {
        return Err(LeftOut::System);
    }
    let mut excluded = excluded_from_duplicates(tree, protected);
    let all = excluded.len();
    excluded.retain(|&node| node != root);
    Ok(ChosenFolder {
        left_out_place: excluded.len() < all,
        excluded,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use gigasift_core::scan::{Progress, Scanner};

    use super::*;
    use crate::walk::WalkScanner;

    #[test]
    fn nothing_can_be_written_through_a_file_opened_to_be_read() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("file"), "text").unwrap();
        let scanner = WalkScanner {
            root: temp.path().to_path_buf(),
            threads: 1,
        };
        let scan = scanner.scan(&Progress::default()).unwrap();
        let platform =
            WinPlatform::new(temp.path(), &scan.tree, scan.meta.volume_id, scan.method).unwrap();
        let node = scan.tree.children(scan.tree.root()).next().unwrap();
        let mut reading = DupeSource::new(&platform, &scan.tree).open(node).unwrap();
        assert!(reading.file.write_all(b"no").is_err());
    }
}
