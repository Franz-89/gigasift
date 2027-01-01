//! One item of the tree on the disk: finding it with certainty, and what it is and holds.
//!
//! A path is only ever taken apart: the root is opened by its path, and each further name within
//! the folder opened before it. Every folder on the way stays open, so none can be renamed or
//! exchanged, and what is asked about an item is asked of its handle.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::ops::ControlFlow;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path};
use std::ptr;
use std::sync::{Arc, OnceLock};

use gigasift_actions::{Entry, Failure, Kind, State};
use gigasift_core::record::Flags;
use gigasift_core::scan::Method;
use gigasift_core::tree::{NodeId, Tree};
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION, ERROR_PATH_NOT_FOUND,
    ERROR_SHARING_VIOLATION, FILETIME,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_STANDARD_INFO,
    FILE_WRITE_ATTRIBUTES, FileAttributeTagInfo, FileBasicInfo, FileStandardInfo,
    GetFileInformationByHandle, GetFinalPathNameByHandleW, MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
    VOLUME_NAME_NONE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_REPARSE_POINT, FSCTL_READ_FILE_USN_DATA};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

use super::WinPlatform;
use super::hooks::{self, Step};
use crate::local::{resolve_local, starts_on_server};
use crate::ntfs::record;
use crate::relative::{SHARE_ALL, SHARE_FOLDER, child_name, open_at, reopen, reopen_through};
pub(super) use crate::reparse::is_away;
use crate::volume::QuietErrors;
use crate::walk::{
    self, BUFFER_WORDS, INVENTED_MIN, Identity, Listing, Read, VolumeFacts, flags, identity_of,
    is_remote, narrow_id, os_name, query, volume_facts,
};

/// What the scan needed too. Being allowed to list a folder is also what makes Windows mind how
/// the handle is shared: one that only asks about a folder does not keep it in its place.
pub(crate) const FOLDER_ACCESS: u32 = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;

/// Stands for the id of what has none that fits the tree. It is one of those that a scan gives
/// itself, which are never compared.
const NO_ID: u64 = INVENTED_MIN;

/// Room for the listing of one entry, whose name has at most 255 characters.
const ONE_ENTRY_WORDS: usize = 128;

/// An opened item, and the folders around it.
///
/// The folders cannot be renamed, moved or exchanged while this exists; reading and writing what
/// is in them is not hindered. Links on the way to the root are not held: whoever acts by path
/// must take it from the handles.
#[derive(Debug)]
pub struct Held {
    pub(super) item: File,
    /// Whether the folder of the item told, when this was opened, that its content is not wholly
    /// here. Some of that shows only there.
    pub(super) away: bool,
    /// Whether the item, or anything that [`WinPlatform::contents`] found in it, is not wholly
    /// here, which the Bin does not take.
    pub(super) elsewhere: Cell<bool>,
    /// Where the item was opened.
    pub(super) place: Vec<u16>,
    /// What the caller was last told of the item, and so what it agreed to act on, and when it
    /// asked.
    pub(super) seen: RefCell<Option<(Seen, i64)>>,
    /// What the Bin keeps beside the item, opened with [`Grip::SOLE`], to be deleted after it.
    /// `None` for what is not in the Bin.
    pub(super) record: Option<File>,
    /// Set by who deletes a folder for which an archive stands, right before: then nothing goes
    /// that has a stream or a reparse point, as the archive has none. The contract of a platform
    /// knows no archives, so this is how the deletion is told, and how it tells of what stayed for
    /// that after something had already gone.
    pub(super) bare: OnceCell<Arc<OnceLock<String>>>,
    /// From the root to the folder of the item.
    pub(super) around: Vec<File>,
}

impl AsRef<Held> for Held {
    fn as_ref(&self) -> &Held {
        self
    }
}

/// What an item was at one moment, finer than the caller can tell.
#[derive(PartialEq, Eq, Debug)]
pub(super) struct Seen {
    pub(super) state: State,
    /// The whole of it, where the state has only what fits the tree.
    pub(super) id: Option<[u8; 16]>,
    /// See [`link_data`]. `None` also for a link that does not tell.
    pub(super) link: Option<Vec<u8>>,
    /// As Windows counts: a second is long enough to write twice.
    written: i64,
    /// Tells a write also from a program that puts the date back. Zero on FAT and exFAT.
    changed: i64,
    /// Two writes in the same instant of the clock of Windows, which can last 15 ms, have the
    /// same dates, but each its place in the journal of the volume. Zero without a journal.
    entry: i64,
}

/// What a handle tells of which file it is of and of its last change. Two handles of one file
/// that was not written to between tell the same. The reverse holds as far as the volume tells:
/// where it gives no id, journal or time of the last change, two files can tell the same too.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(super) struct Stamped {
    id: Option<[u8; 16]>,
    changed: i64,
    entry: i64,
}

impl Stamped {
    pub(super) fn of(file: &File) -> io::Result<Self> {
        let entry = journal_entry(file);
        Ok(Self {
            changed: basic_info(file)?.ChangeTime,
            id: ask(file)?.identity.map(|identity| identity.id),
            entry,
        })
    }
}

impl Seen {
    pub(super) fn stamped(&self) -> Stamped {
        Stamped {
            id: self.id,
            changed: self.changed,
            entry: self.entry,
        }
    }

    /// Whether a file that was looked at twice, at `first` and before `last`, and was the same
    /// can have been written to between: nothing but the date tells it, and one written then can
    /// have this one too.
    ///
    /// On a server the date is by another clock, and this is only as good as they agree.
    pub(super) fn may_hide_a_write(&self, first: i64, last: i64) -> bool {
        // As far as two dates can be from each other and look the same, and more: FAT counts in
        // steps of two seconds, and the clock of Windows moves on every 15 ms.
        let step = if self.changed == 0 {
            4 * SECOND
        } else {
            SECOND / 10
        };
        self.state.kind == Kind::File
            && self.entry == 0
            && self.written > first.saturating_sub(step)
            && self.written < last.saturating_add(step)
    }
}

/// As Windows counts.
pub(super) const SECOND: i64 = 10_000_000;

/// The clock by which this computer dates what is written, counted as Windows does.
pub(super) fn now() -> i64 {
    let mut now = FILETIME::default();
    // SAFETY: the output is writable.
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    hooks::clock((i64::from(now.dwHighDateTime) << 32) | i64::from(now.dwLowDateTime))
}

impl Held {
    /// The handle of the item, which only asks.
    pub(super) fn item(&self) -> &File {
        &self.item
    }
}

/// How the handle of an item itself is opened, which decides what it can do and what others can
/// do meanwhile. [`regrip`] changes it on the very same item, whatever its path is by then.
#[derive(Clone, Copy, Debug)]
pub(super) struct Grip {
    pub(super) access: u32,
    pub(super) share: u32,
}

impl Grip {
    /// Only asks. Others can rename the item, as the Shell must to move it to the Bin, write to
    /// it and delete it: Windows does not even look at how such a handle is shared. The handle
    /// stays with the item wherever it goes, and opens also what another program keeps to
    /// itself.
    pub(super) const ASKING: Self = Self {
        access: FILE_READ_ATTRIBUTES,
        share: SHARE_ALL,
    };

    /// Can also delete and rename through the handle. Others still can too, by path, if they
    /// allow the same in turn as the system's own functions do; a program that does not finds
    /// the item in use. It cannot be had while one like that has the item open.
    #[cfg_attr(not(test), expect(dead_code, reason = "for whoever acts on the item"))]
    const ACTING: Self = Self {
        access: DELETE | FILE_READ_ATTRIBUTES,
        share: SHARE_ALL,
    };

    /// Reads the content, and hinders nobody: others can write to it, rename and delete it.
    const READING: Self = Self {
        access: FILE_GENERIC_READ,
        share: SHARE_ALL,
    };

    /// Reads, and is opened only while nothing else has the item open for writing.
    const PROBING: Self = Self {
        access: FILE_GENERIC_READ,
        share: FILE_SHARE_READ | FILE_SHARE_DELETE,
    };

    /// Can delete and rename through the handle, and nobody else can, nor open the item for
    /// writing: a file stays as its state was read. A move by path fails. It cannot be had while
    /// another program can write to the item. What is in a folder is not kept from changing.
    pub(super) const ALONE: Self = Self {
        access: DELETE | FILE_READ_ATTRIBUTES,
        share: FILE_SHARE_READ,
    };

    /// [`ALONE`](Self::ALONE) for a folder that is also listed. A program that only watches the
    /// folder, as Explorer does, does not stand in the way; one that works in it does.
    /// Files can still be made in it, but nothing can be renamed there or moved there.
    pub(super) const EMPTYING: Self = Self {
        access: Self::ALONE.access | FOLDER_ACCESS,
        share: Self::ALONE.share,
    };

    /// [`ALONE`](Self::ALONE), and nobody else even reads: it cannot be had while any program has
    /// the content open, however it shares it.
    pub(super) const SOLE: Self = Self {
        access: Self::ALONE.access,
        share: 0,
    };

    /// Lists a folder, and hinders nobody.
    pub(super) const LISTING: Self = Self {
        access: FOLDER_ACCESS,
        share: SHARE_ALL,
    };

    /// Changes the attributes, which no way of sharing keeps anyone from.
    pub(super) const MARKING: Self = Self {
        access: FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES,
        share: SHARE_ALL,
    };
}

/// What tells an open file, folder or link from any other, also from one at the same path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Same {
    /// `None` where the file system tells none.
    identity: Option<Identity>,
    /// Without an identity, the place of its entry on the disk. The date alone is not enough:
    /// exFAT counts it in steps of 10 ms, and a copy can be given that of the original.
    place: Option<u64>,
    kind: Kind,
    created: i64,
}

impl Same {
    /// Fails where nothing can tell: a server that gives no ids may give another place each
    /// time, or the same one for something else.
    pub(crate) fn of(file: &File) -> io::Result<Self> {
        let told = ask(file)?;
        let place = match told.identity {
            Some(_) => None,
            None if is_remote(file) => {
                return Err(io::Error::other(
                    "the server does not tell one file from another",
                ));
            }
            None => Some(entry_place(file)?),
        };
        Ok(Self {
            identity: told.identity,
            place,
            kind: told.kind,
            created: told.created,
        })
    }

    /// Whether it is told by an id, and not only by what another file could have too.
    pub(super) fn has_id(&self) -> bool {
        self.identity.is_some()
    }
}

/// What tells a root from another one at the same path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Mark {
    pub(super) volume: u64,
    folder: Same,
}

impl Mark {
    pub(super) fn of(folder: &File, facts: &VolumeFacts) -> io::Result<Self> {
        let folder = Same::of(folder)?;
        // Asked twice, and both must agree: one answer that is missing would turn off every
        // check by id from here on.
        let serial = folder.identity.map(|identity| identity.serial);
        if facts.ids && !facts.remote && facts.checked != serial {
            return Err(io::Error::other(
                "the volume did not tell the id of its root",
            ));
        }
        // FAT has neither. Any other volume must not count as one like it for want of an answer.
        if folder.identity.is_none() && facts.hard_links {
            return Err(io::Error::other("the volume does not tell its files apart"));
        }
        Ok(Self {
            volume: facts.id,
            folder,
        })
    }

    pub(super) fn id(&self) -> Option<[u8; 16]> {
        self.folder.identity.map(|identity| identity.id)
    }
}

pub(super) fn marked_root(path: &OsStr) -> io::Result<(File, VolumeFacts, Mark)> {
    let (folder, facts) = open_root(path)?;
    let mark = Mark::of(&folder, &facts)?;
    Ok((folder, facts, mark))
}

/// Where the entry of an open file is on the disk, on a file system without ids. A rename puts
/// it elsewhere, so the file may no longer count as the same even with its old name back.
fn entry_place(file: &File) -> io::Result<u64> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `info` is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
}

/// Opens the root of a scan by its path and holds it in place. Links are followed as the scan
/// did, but none from a path of this computer to a server: only a root that is itself on a server
/// is one that the user chose.
pub(super) fn open_root(path: &OsStr) -> io::Result<(File, VolumeFacts)> {
    let path = Path::new(path);
    let mut options = OpenOptions::new();
    options.access_mode(FOLDER_ACCESS).share_mode(SHARE_FOLDER);
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL;
    let chosen = starts_on_server(path)?;
    let folder = if chosen {
        options.custom_flags(flags).open(path)?
    } else {
        // What is found has no links left, and one that takes its place now is not followed.
        options
            .custom_flags(flags | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(resolve_local(path)?)?
    };
    let facts = volume_facts(&folder).map_err(|error| io::Error::other(error.to_string()))?;
    // Also where the volume does not say: its ids would not be relied on.
    if facts.remote && !chosen {
        return Err(io::Error::other("the folder is on a network volume"));
    }
    if !facts.told {
        return Err(io::Error::other("the volume does not tell what it can do"));
    }
    let told = ask(&folder)?;
    if told.kind != Kind::Directory {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    if told.cloud {
        return Err(io::Error::other(CLOUD_ONLY));
    }
    Ok((folder, facts))
}

/// What an open file, folder or link says of itself. Nothing of its content is read, and so
/// nothing is downloaded.
pub(crate) struct Told {
    pub(crate) identity: Option<Identity>,
    pub(crate) kind: Kind,
    pub(super) logical: u64,
    /// As Windows counts: hundreds of nanoseconds since 1601.
    written: i64,
    /// Counted in the same way.
    created: i64,
    pub(super) cloud: bool,
}

/// What an entry of an open folder is, and the id by which to know it again.
#[derive(Debug)]
pub(super) struct Listed {
    pub(super) state: State,
    pub(super) id: Option<[u8; 16]>,
}

pub(crate) fn ask(file: &File) -> io::Result<Told> {
    let basic = basic_info(file)?;
    let attributes = basic.FileAttributes;
    // Not asked for otherwise: a file system without links, such as exFAT, refuses the question.
    let tag = if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        0
    } else {
        // SAFETY: the information class fills this type, which is made of integers only.
        let info: Option<FILE_ATTRIBUTE_TAG_INFO> = unsafe { query(file, FileAttributeTagInfo) };
        info.ok_or_else(io::Error::last_os_error)?.ReparseTag
    };
    let sizes = standard_info(file)?;
    let size = u64::try_from(sizes.EndOfFile).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(Told {
        identity: hooks::identified(identity_of(file)),
        kind: kind_of(attributes, tag),
        logical: content(attributes, size),
        written: basic.LastWriteTime,
        created: basic.CreationTime,
        cloud: is_away(attributes, tag),
    })
}

pub(super) fn basic_info(file: &File) -> io::Result<FILE_BASIC_INFO> {
    // SAFETY: the information class fills this type, which is made of integers only.
    let info: Option<FILE_BASIC_INFO> = unsafe { query(file, FileBasicInfo) };
    info.ok_or_else(io::Error::last_os_error)
}

/// The number of the last entry for a file in the journal of its volume: zero if there is none, or
/// if that cannot be told.
fn journal_entry(file: &File) -> i64 {
    // The number comes after two ids, of 8 bytes each in version 2 and of 16 in version 3.
    const IDS: usize = 8;
    let mut record = [0u64; 128];
    let mut read = 0;
    // SAFETY: the handle is open and synchronous, there is no input, and both outputs are
    // writable, the first for the size passed.
    let told = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_READ_FILE_USN_DATA,
            ptr::null(),
            0,
            record.as_mut_ptr().cast(),
            mem::size_of_val(&record) as u32,
            &mut read,
            ptr::null_mut(),
        )
    };
    let version = (record[0] >> 32) as u16;
    let at = match version {
        2 => IDS + 2 * 8,
        3 => IDS + 2 * 16,
        _ => return 0,
    };
    if told == 0 || (read as usize) < at + 8 {
        return 0;
    }
    hooks::journaled(record[at / 8] as i64)
}

/// The tag of an open link and all that says where it leads, as the disk has it. `None` for what
/// is not a link.
pub(crate) fn link_data(file: &File, kind: Kind) -> io::Result<Option<Vec<u8>>> {
    if kind != Kind::Link {
        return Ok(None);
    }
    let mut data = vec![0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
    let mut read = 0;
    // SAFETY: the handle is open and synchronous, there is no input, and both outputs are
    // writable, the first for the size passed.
    let told = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            ptr::null(),
            0,
            data.as_mut_ptr().cast(),
            data.len() as u32,
            &mut read,
            ptr::null_mut(),
        )
    };
    if told == 0 {
        return Err(io::Error::last_os_error());
    }
    data.truncate(read as usize);
    Ok(Some(data))
}

fn standard_info(file: &File) -> io::Result<FILE_STANDARD_INFO> {
    // SAFETY: the information class fills this type, which is made of integers only.
    let info: Option<FILE_STANDARD_INFO> = unsafe { query(file, FileStandardInfo) };
    info.ok_or_else(io::Error::last_os_error)
}

/// Whether somebody has deleted what is still open here.
pub(super) fn is_deleted(file: &File) -> bool {
    standard_info(file).is_ok_and(|info| info.DeletePending != 0)
}

pub(super) fn kind_of(attributes: u32, tag: u32) -> Kind {
    let flags = flags(attributes, tag);
    if flags.contains(Flags::LINK) {
        Kind::Link
    } else if flags.contains(Flags::DIRECTORY) {
        Kind::Directory
    } else {
        Kind::File
    }
}

/// The size a scan gives: that of a folder is of its own bookkeeping, not of any content.
fn content(attributes: u32, size: u64) -> u64 {
    if flags(attributes, 0).contains(Flags::DIRECTORY) {
        0
    } else {
        size
    }
}

/// The same file, folder or link through a handle of its own, wherever it is by now. On a server
/// opening again can go by the path and find another one, so it is asked who it is.
pub(super) fn regrip(file: &File, grip: Grip) -> Result<File, Failure> {
    regrip_by(reopen, file, grip)
}

/// Fails with [`Failure::InUse`] while another program has the file open for writing.
pub(super) fn probe_writer(file: &File) -> Result<(), Failure> {
    regrip(file, Grip::PROBING).map(drop)
}

/// [`regrip`], with `open` to say what becomes of a reparse point.
fn regrip_by(
    open: fn(&File, u32, u32, u32) -> io::Result<File>,
    file: &File,
    grip: Grip,
) -> Result<File, Failure> {
    let same = Same::of(file).map_err(failure)?;
    let again = open(file, grip.access, grip.share, FILE_OPEN_NO_RECALL).map(hooks::reopened);
    let again = again.map_err(failure)?;
    if Same::of(&again).map_err(failure)? != same {
        return Err(refused("something else is in its place by now"));
    }
    Ok(again)
}

/// Where an open file is on its volume, spelled as on the disk: with the case each name has, and
/// long names for short ones. For a file with several names, the one it was opened by.
pub(crate) fn place_of(file: &File) -> io::Result<Vec<u16>> {
    path_of(file, VOLUME_NAME_NONE)
}

/// [`place_of`] with the volume in front, as `volume` says to name it.
pub(super) fn path_of(file: &File, volume: u32) -> io::Result<Vec<u16>> {
    let mut path = vec![0u16; 512];
    loop {
        // SAFETY: the handle is open and `path` is writable for the length passed.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                FILE_NAME_NORMALIZED | volume,
            )
        } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length < path.len() {
            path.truncate(length);
            return Ok(path);
        }
        // The length needed, which can have grown again by the next call.
        path.resize(length + 1, 0);
    }
}

/// Makes the place of a folder that of its entry `name`.
pub(crate) fn descend(place: &mut Vec<u16>, name: &OsStr) {
    let separator = u16::from(b'\\');
    if place.last() != Some(&separator) {
        place.push(separator);
    }
    place.extend(name.encode_wide());
}

/// Refuses what was opened by a name that is not its own, but another way to write it. The
/// volume need not be compared: from an open folder Windows follows no link to another one.
pub(super) fn check_place(file: &File, place: &[u16]) -> Result<(), Failure> {
    if place_of(file).map_err(failure)? == place {
        Ok(())
    } else {
        Err(another_name())
    }
}

fn another_name() -> Failure {
    refused("the disk has another name for it, or it has moved")
}

fn damaged() -> Failure {
    refused("the listing of a folder is damaged")
}

/// The name of a component as the system takes it, unless there is any doubt about it.
fn exact_name(bytes: &[u8]) -> Result<OsString, Failure> {
    let name = os_name(bytes);
    // What is not the encoding of a name does not come back as it was.
    if name.as_encoded_bytes() != bytes {
        return Err(refused("the name is not one that Windows gives"));
    }
    // Such a name can be on the disk, but most of Windows drops the ending and finds another
    // file by it.
    if matches!(bytes.last(), Some(b'.' | b' ')) {
        return Err(refused(
            "a name in its path ends in a dot or a space, which most of Windows drops and so finds \
             another file",
        ));
    }
    // In a listing these stand for other characters, and no program of Windows can use them.
    if bytes.iter().any(|byte| b"*?<>\"".contains(byte)) {
        return Err(refused("the name has a character that stands for others"));
    }
    child_name(&name).map_err(|_| refused("the name is not one of an entry"))?;
    Ok(name)
}

/// Why [`WinPlatform::open`] would refuse an entry by this name, or one in a folder of this name.
pub fn unopenable(name: &[u8]) -> Option<String> {
    exact_name(name).err().map(|why| match why {
        Failure::Other(why) => why,
        other => format!("{other:?}"),
    })
}

/// [`unopenable`] of the entry and of every folder it lies in, also of those above the scanned one:
/// a scan of the whole volume and one of a folder of it must not answer differently.
pub fn unopenable_in(tree: &Tree, node: NodeId) -> Option<String> {
    let path = tree.path(node);
    let (root, below) = path.split_first()?;
    let root = os_name(root);
    let above = Path::new(&root).components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.as_encoded_bytes()),
        _ => None,
    });
    above.chain(below.iter().copied()).find_map(unopenable)
}

pub(super) const CLOUD_ONLY: &str =
    "the folder is not all on this disk: it is in the cloud or marked as offline";

pub(super) fn refused(why: &str) -> Failure {
    Failure::Other(why.to_string())
}

/// The folder is not as its listing said a moment before.
pub(super) fn changed() -> Failure {
    refused("the folder was changed while it was being listed")
}

pub(super) fn failure(error: io::Error) -> Failure {
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Failure::Missing,
        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) => Failure::InUse,
        Some(ERROR_ACCESS_DENIED) => Failure::Denied,
        _ => Failure::Other(error.to_string()),
    }
}

/// For what answers in errors of `io`. The kind tells a file that is gone or in use.
pub(super) fn io_error(failure: Failure) -> io::Error {
    match failure {
        Failure::Missing => io::ErrorKind::NotFound.into(),
        Failure::Denied => io::ErrorKind::PermissionDenied.into(),
        Failure::InUse => io::Error::new(io::ErrorKind::ResourceBusy, "another program uses it"),
        Failure::Other(why) => io::Error::other(why),
    }
}

/// [`failure`] where an entry that has just been listed is asked about: that it is gone does not
/// mean that the item is.
pub(super) fn entry_failure(error: io::Error) -> Failure {
    match failure(error) {
        Failure::Missing => changed(),
        other => other,
    }
}

/// A folder of a listing that has been read, and those in it still to be.
struct Level {
    folder: File,
    /// How much of the current place is that of this folder.
    place: usize,
    pending: Vec<Pending>,
}

/// What to do after an entry of a listing.
pub(super) enum Next {
    End,
    Pass,
    /// Go through the folder too, which must have this id.
    Enter(Option<[u8; 16]>),
}

struct Pending {
    name: OsString,
    id: Option<[u8; 16]>,
    /// Which entry of the listing it was.
    number: u64,
}

/// [`Platform`](gigasift_actions::Platform) has what each of these promises.
impl WinPlatform {
    /// True only for ids that NTFS or ReFS give on a disk of this computer. A server may make
    /// them up, and on FAT an id is the place of an entry, which another one can have next.
    ///
    /// Where this is false, as on exFAT and for what has an id on ReFS that does not fit the
    /// tree, an item is recognised only by its path, kind, size and date, to the second. Another
    /// one put in its place on purpose, with all of them equal, goes unnoticed.
    pub fn lasting_id(&self, file_id: u64) -> bool {
        self.lasting && file_id < INVENTED_MIN
    }

    /// Whether what [`recycle`](Self::recycle) moves can be found in the Bin again, without
    /// which [`free`](crate::act::free) deletes none of it.
    pub fn finds_again_in_bin(&self) -> bool {
        self.lasting
    }

    /// As on a volume whose ids do not stay with their files.
    #[cfg(test)]
    pub(super) fn forget_lasting(&mut self) {
        self.lasting = false;
    }

    /// Names that end in a dot or a space, or have one of `*?<>"`, are always refused, even where
    /// the disk has them.
    /// So is what lies deeper than the 32,767 characters that Windows can tell a path in, and
    /// what is in a folder that only the cloud can list.
    pub fn open(&self, path: &[&[u8]]) -> Result<Held, Failure> {
        self.open_with(path, Grip::ASKING)
    }

    fn open_with(&self, path: &[&[u8]], grip: Grip) -> Result<Held, Failure> {
        let _quiet = QuietErrors::new();
        let [root_name, folders @ .., item] = path else {
            return Err(refused("the path names nothing below the root"));
        };
        if *root_name != self.root_name {
            return Err(refused("the path is not below what was scanned"));
        }
        let item = exact_name(item)?;
        let folders: Vec<OsString> = folders
            .iter()
            .map(|name| exact_name(name))
            .collect::<Result<_, _>>()?;

        let mut folder = self.hold_root()?;
        let mut place = place_of(&folder).map_err(failure)?;
        let mut around = Vec::with_capacity(path.len() - 1);
        for name in &folders {
            descend(&mut place, name);
            let inner = self.hold_folder(&folder, name, &place)?;
            around.push(folder);
            folder = inner;
        }
        descend(&mut place, &item);
        let (item, told) = self.open_entry(&folder, &item, &place, grip)?;
        around.push(folder);
        Ok(Held {
            item,
            away: told.cloud,
            elsewhere: Cell::new(told.cloud),
            place,
            seen: RefCell::new(None),
            record: None,
            bare: OnceCell::new(),
            around,
        })
    }

    /// Opens the entry `name` of a held folder that has not been listed yet, which must be at
    /// `place` and be what the folder lists.
    pub(super) fn open_entry(
        &self,
        folder: &File,
        name: &OsStr,
        place: &[u16],
        grip: Grip,
    ) -> Result<(File, Told), Failure> {
        let listed = listed(folder, name)?;
        let file = open_at(folder, name, grip.access, grip.share, FILE_OPEN_NO_RECALL);
        let file = file.map_err(failure)?;
        check_place(&file, place)?;
        let mut told = ask(&file).map_err(failure)?;
        let kind = kind_of(listed.attributes, listed.tag);
        if !self.is_listed(&told, kind, listed.file_id) {
            return Err(refused("it is not what its folder lists"));
        }
        // A handle does not tell all of it.
        told.cloud |= is_away(listed.attributes, listed.tag);
        Ok((file, told))
    }

    /// Opens the folder `name` of a held one and holds it in its place, which must be `place`.
    fn hold_folder(&self, parent: &File, name: &OsStr, place: &[u16]) -> Result<File, Failure> {
        // Asked first, as a link or file need not let itself be opened like a folder.
        let (found, told) = self.open_entry(parent, name, place, Grip::ASKING)?;
        if told.kind != Kind::Directory {
            return Err(Failure::Missing);
        }
        if told.cloud {
            return Err(refused(CLOUD_ONLY));
        }
        hooks::reached(Step::FolderAsked);
        let holding = Grip {
            access: FOLDER_ACCESS,
            share: SHARE_FOLDER,
        };
        let folder = regrip(&found, holding)?;
        // Until now it could still be moved, or become a link.
        if ask(&folder).map_err(failure)?.kind != Kind::Directory {
            return Err(refused("a folder on the way has become a link"));
        }
        check_place(&folder, place)?;
        hooks::reached(Step::FolderHeld);
        Ok(folder)
    }

    /// Whether what was opened is on the volume of the scan, as far as ids can tell: there none
    /// that is missing is taken for a good one.
    fn is_here(&self, told: &Told) -> bool {
        self.checked
            .is_none_or(|serial| told.identity.is_some_and(|found| found.serial == serial))
    }

    /// Whether what was opened is what a folder listed. Unlike a scan, which must not lose what
    /// is healthy, this takes a missing id for a difference.
    pub(super) fn is_listed(&self, told: &Told, kind: Kind, id: Option<[u8; 16]>) -> bool {
        told.kind == kind
            && self.is_here(told)
            && (self.checked.is_none() || id == told.identity.map(|found| found.id))
    }

    /// Opens the root again, which must still be what it was.
    pub(super) fn hold_root(&self) -> Result<File, Failure> {
        let (folder, _, mark) = marked_root(&self.root).map_err(|error| match failure(error) {
            // Not the item is missing, but what could tell.
            Failure::Missing => refused("what was scanned is no longer there"),
            other => other,
        })?;
        if mark != self.mark {
            return Err(refused(
                "something else is in the place of what was scanned",
            ));
        }
        Ok(folder)
    }

    /// The size is the logical one, which compression of either kind does not change: the index
    /// and the listings give the same. Of a file open for writing it is the size it has reached,
    /// and of one with several names its own, whatever the folder of each name says. A scan may
    /// have had older ones, and then the file counts as changed.
    ///
    /// Whether the content is in the cloud is what the folder of the item said when it was
    /// opened, or the item says now.
    pub fn state(&self, held: &Held) -> Result<State, Failure> {
        // First: what is written after this may not show.
        let asked = now();
        let seen = self.look(&held.item, held.away)?;
        let state = seen.state;
        held.seen.replace(Some((seen, asked)));
        Ok(state)
    }

    /// What an item is now. `away` is what its folder said of the cloud.
    pub(super) fn look(&self, item: &File, away: bool) -> Result<Seen, Failure> {
        // First, so that a write between the questions counts as one after all of them.
        let entry = journal_entry(item);
        let dates = basic_info(item).map_err(failure)?;
        let mut told = ask(item).map_err(failure)?;
        if !self.is_here(&told) {
            return Err(refused("it does not say which file of the volume it is"));
        }
        told.cloud |= away;
        Ok(Seen {
            state: self.state_of(&told),
            id: told.identity.map(|identity| identity.id),
            link: link_data(item, told.kind).unwrap_or_default(),
            written: dates.LastWriteTime,
            changed: dates.ChangeTime,
            entry,
        })
    }

    /// A handle that reads the content of a held file and holds nothing else. `filtered` is for
    /// a file whose content only the filter behind its reparse point can give.
    pub(super) fn reading(held: &Held, filtered: bool) -> Result<File, Failure> {
        let _quiet = QuietErrors::new();
        let open = if filtered { reopen_through } else { reopen };
        regrip_by(open, &held.item, Grip::READING)
    }

    /// The names in a held folder, without opening anything in it.
    pub(super) fn names(&self, held: &Held) -> Result<Vec<Vec<u8>>, Failure> {
        let _quiet = QuietErrors::new();
        let folder = self.listable(held)?;
        let mut names = Vec::new();
        let mut buffer = vec![0u64; BUFFER_WORDS];
        _ = list(&folder, &mut buffer, &mut |entry| {
            names.push(entry.name.as_encoded_bytes().to_vec());
            Ok(ControlFlow::Continue(()))
        })?;
        Ok(names)
    }

    /// A handle of its own on a held folder, to start a listing at the beginning.
    fn listable(&self, held: &Held) -> Result<File, Failure> {
        let state = self.look(&held.item, held.away)?.state;
        if state.kind != Kind::Directory {
            return Err(refused("only a folder can be listed"));
        }
        if state.cloud {
            return Err(refused(CLOUD_ONLY));
        }
        regrip(&held.item, Grip::LISTING)
    }

    /// Each entry is opened and asked, so that its state is the same that [`state`](Self::state)
    /// would give, and not what its folder was last told. A listing is out of date for a file
    /// that is open for writing, or was written to by another name, for as long as nobody opens
    /// it by this one. The tree has the real size of such a file, from the index or from the file
    /// itself, and would never match.
    ///
    /// Only what is in the cloud is taken as listed, as it must not be opened. A folder that is
    /// there, as a whole or in part, is given as such and then is an error, whatever the scan
    /// did: listing it could ask the provider, and leaving it out would look complete.
    ///
    /// An entry that is gone when its turn comes, or is something else, is an error.
    pub fn contents(
        &self,
        held: &Held,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        let _quiet = QuietErrors::new();
        let folder = self.listable(held)?;
        let mut take = |folder: &File, number, entry: &walk::Entry| {
            let found = self.entry_state(folder, entry)?;
            let Listed { state, id, .. } = found;
            if found.state.cloud {
                held.elsewhere.set(true);
            }
            let flow = visit(&Entry {
                folder: number,
                name: entry.name.as_encoded_bytes(),
                state,
            });
            Ok(match state.kind {
                _ if flow.is_break() => Next::End,
                Kind::Directory if state.cloud => return Err(refused(CLOUD_ONLY)),
                Kind::Directory => Next::Enter(id),
                _ => Next::Pass,
            })
        };
        self.go_through(folder, &mut take, &mut Err)
    }

    /// How many entries are in a folder and below it, as far as that can be told: at least so many.
    /// The folder is one that may be listed, and may have been before.
    pub(super) fn count(&self, folder: File) -> u64 {
        let mut count = 0;
        let mut take = |_: &File, _, entry: &walk::Entry| {
            count += 1;
            let folder = kind_of(entry.attributes, entry.tag) == Kind::Directory;
            Ok(if folder && !is_away(entry.attributes, entry.tag) {
                Next::Enter(entry.file_id)
            } else {
                Next::Pass
            })
        };
        let counted = self.go_through(folder, &mut take, &mut |_| Ok(()));
        debug_assert!(counted.is_ok(), "every error is passed over: {counted:?}");
        count
    }

    /// Gives `take` everything below an open folder, with the folder that holds it and the number
    /// of that folder: 0 for the first, n for the n-th entry given. What cannot be listed or
    /// entered goes to `failed`, which says whether to go on without it.
    pub(super) fn go_through(
        &self,
        mut folder: File,
        take: &mut dyn FnMut(&File, u64, &walk::Entry) -> Result<Next, Failure>,
        failed: &mut dyn FnMut(Failure) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let mut place = match place_of(&folder) {
            Ok(place) => place,
            Err(error) => return failed(failure(error)),
        };
        let mut number = 0;
        let mut count = 0;
        let mut buffer = vec![0u64; BUFFER_WORDS];
        let mut levels: Vec<Level> = Vec::new();
        loop {
            let mut pending = Vec::new();
            let listing = list(&folder, &mut buffer, &mut |entry| {
                count += 1;
                match take(&folder, number, &entry)? {
                    Next::End => return Ok(ControlFlow::Break(())),
                    Next::Pass => {}
                    Next::Enter(id) => pending.push(Pending {
                        name: entry.name,
                        id,
                        number: count,
                    }),
                }
                Ok(ControlFlow::Continue(()))
            });
            match listing {
                Ok(ControlFlow::Break(())) => return Ok(()),
                Ok(ControlFlow::Continue(())) => {}
                Err(why) => failed(why)?,
            }
            levels.push(Level {
                folder,
                place: place.len(),
                pending,
            });

            let next = loop {
                let Some(level) = levels.last_mut() else {
                    return Ok(());
                };
                let Some(next) = level.pending.pop() else {
                    levels.pop();
                    continue;
                };
                place.truncate(level.place);
                descend(&mut place, &next.name);
                match self.enter(&level.folder, &next, &place) {
                    Ok(opened) => break (opened, next.number),
                    Err(why) => failed(why)?,
                }
            };
            (folder, number) = next;
        }
    }

    /// Opens a folder that has just been listed, by the name it had, for its own listing.
    fn enter(&self, parent: &File, listed: &Pending, place: &[u16]) -> Result<File, Failure> {
        let folder = open_at(
            parent,
            &listed.name,
            FOLDER_ACCESS,
            SHARE_ALL,
            FILE_OPEN_NO_RECALL,
        )
        .map_err(entry_failure)?;
        let told = ask(&folder).map_err(entry_failure)?;
        if !self.is_listed(&told, Kind::Directory, listed.id) {
            return Err(changed());
        }
        if told.cloud {
            return Err(refused(CLOUD_ONLY));
        }
        check_place(&folder, place)?;
        Ok(folder)
    }

    /// Asks an entry of an open folder what it is, or, if its content is away, only its folder.
    pub(super) fn entry_state(
        &self,
        folder: &File,
        entry: &walk::Entry,
    ) -> Result<Listed, Failure> {
        hooks::reached(Step::EntryListed);
        let kind = kind_of(entry.attributes, entry.tag);
        if is_away(entry.attributes, entry.tag) {
            if self.checked.is_some() && entry.file_id.is_none() {
                return Err(refused("the listing does not say which file it is"));
            }
            let state = State {
                file_id: tree_id(entry.file_id),
                kind,
                logical: content(entry.attributes, entry.logical),
                modified: self.unix_time(entry.written),
                cloud: true,
            };
            return Ok(Listed {
                state,
                id: entry.file_id,
            });
        }
        let file = open_at(
            folder,
            &entry.name,
            FILE_READ_ATTRIBUTES,
            SHARE_ALL,
            FILE_OPEN_NO_RECALL,
        )
        .map_err(entry_failure)?;
        let told = ask(&file).map_err(entry_failure)?;
        if !self.is_listed(&told, kind, entry.file_id) {
            return Err(changed());
        }
        Ok(Listed {
            state: self.state_of(&told),
            id: told.identity.map(|identity| identity.id),
        })
    }

    pub(super) fn state_of(&self, told: &Told) -> State {
        State {
            file_id: tree_id(told.identity.map(|identity| identity.id)),
            kind: told.kind,
            logical: told.logical,
            modified: self.unix_time(told.written),
            cloud: told.cloud,
        }
    }

    /// A date as the scan gave it: the two ways differ on files without one.
    pub(super) fn unix_time(&self, written: i64) -> i64 {
        match self.method {
            Method::FileIndex => record::unix_time(written as u64),
            Method::Walk => walk::unix_time(written),
        }
    }
}

/// An id as the tree has it. Folder scans number folders themselves, and those numbers are never
/// compared, so the real id is given for them too.
fn tree_id(id: Option<[u8; 16]>) -> u64 {
    id.and_then(narrow_id).unwrap_or(NO_ID)
}

/// What a held folder that has not been listed yet lists as exactly `name`. Asked before the
/// entry is opened, as only this tells all about the cloud.
pub(super) fn listed(folder: &File, name: &OsStr) -> Result<walk::Entry, Failure> {
    let mut buffer = [0u64; ONE_ENTRY_WORDS];
    let mut listing = Listing::new(true);
    let mut other = false;
    loop {
        let entries = match listing.read_named(folder, name, &mut buffer) {
            Ok(Read::Entries(entries, 0)) => entries,
            Ok(Read::Entries(..)) => return Err(damaged()),
            Ok(Read::IdsRefused) => continue,
            Ok(Read::End) if other => return Err(another_name()),
            Ok(Read::End) => return Err(Failure::Missing),
            Err(error) => return Err(failure(error)),
        };
        for mut entry in entries {
            if entry.name == name {
                hooks::listed(&mut entry);
                return Ok(entry);
            }
            other = true;
        }
    }
}

/// Gives every entry of an open folder to `take`, from the first one on, until that breaks.
pub(super) fn list(
    folder: &File,
    buffer: &mut [u64],
    take: &mut dyn FnMut(walk::Entry) -> Result<ControlFlow<()>, Failure>,
) -> Result<ControlFlow<()>, Failure> {
    let mut listing = Listing::over_again();
    while let Some(entries) = next_entries(folder, &mut listing, buffer)? {
        for entry in entries {
            if take(entry)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
    }
    Ok(ControlFlow::Continue(()))
}

/// Some more entries of an open folder, maybe none; `None` at the end.
pub(super) fn next_entries(
    folder: &File,
    listing: &mut Listing,
    buffer: &mut [u64],
) -> Result<Option<Vec<walk::Entry>>, Failure> {
    match listing.read(folder, buffer).map_err(entry_failure)? {
        Read::Entries(mut entries, 0) => {
            entries.iter_mut().for_each(hooks::listed);
            Ok(Some(entries))
        }
        Read::Entries(..) => Err(damaged()),
        Read::IdsRefused => Ok(Some(Vec::new())),
        Read::End => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gigasift_core::scan::{Progress, Scanner};
    use tempfile::TempDir;
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_DISPOSITION_INFO, FILE_SHARE_WRITE,
        FileDispositionInfo, SetFileInformationByHandle,
    };
    use windows_sys::Win32::System::SystemServices::{
        IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_MOUNT_POINT,
    };

    use super::*;
    use crate::junction::turn_into_junction;
    use crate::walk::WalkScanner;

    /// `file`, `other name` of the same file, and `folder` with a file in it.
    fn some_items() -> (TempDir, WinPlatform) {
        let folder = TempDir::new().unwrap();
        let root = folder.path();
        fs::write(root.join("file"), "text").unwrap();
        fs::hard_link(root.join("file"), root.join("other name")).unwrap();
        fs::create_dir(root.join("folder")).unwrap();
        fs::write(root.join(r"folder\inner"), "text").unwrap();
        let scanner = WalkScanner {
            root: root.to_path_buf(),
            threads: 1,
        };
        let scan = scanner.scan(&Progress::default()).unwrap();
        let platform = WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method);
        (folder, platform.unwrap())
    }

    fn open_item(root: &Path, disk: &WinPlatform, name: &str, grip: Grip) -> Result<Held, Failure> {
        let root = root.as_os_str().as_encoded_bytes();
        disk.open_with(&[root, name.as_bytes()], grip)
    }

    /// Marks an open file for deletion, which its last handle carries out.
    fn delete(file: &File) -> io::Result<()> {
        let information = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        // SAFETY: the handle is open and `information` is readable for the size passed.
        let set = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const information).cast(),
                mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn rename_and_back(path: &Path) -> io::Result<()> {
        let away = path.with_extension("away");
        fs::rename(path, &away)?;
        fs::rename(away, path)
    }

    fn code(result: io::Result<()>) -> Option<u32> {
        let error = result.unwrap_err();
        error.raw_os_error().map(|code| code as u32)
    }

    /// Opens like a program that wants nobody to delete the file meanwhile.
    fn open_keeping(path: &Path, access: u32) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(access)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }

    #[test]
    fn a_handle_that_asks_hinders_nobody_and_cannot_delete() {
        let (folder, disk) = some_items();
        for name in ["file", "folder"] {
            let path = folder.path().join(name);
            let _program = open_keeping(&path, FILE_LIST_DIRECTORY).unwrap();
            let held = open_item(folder.path(), &disk, name, Grip::ASKING).unwrap();
            drop(_program);

            rename_and_back(&path).unwrap();
            open_keeping(&path, FILE_LIST_DIRECTORY).unwrap();
            assert_eq!(code(delete(&held.item)), Some(ERROR_ACCESS_DENIED));
        }
    }

    #[test]
    fn a_handle_that_acts_lets_a_move_by_path_through() {
        let (folder, disk) = some_items();
        for name in ["file", "folder"] {
            let path = folder.path().join(name);
            let program = open_keeping(&path, FILE_LIST_DIRECTORY).unwrap();
            let busy = open_item(folder.path(), &disk, name, Grip::ACTING);
            assert_eq!(busy.unwrap_err(), Failure::InUse);
            drop(program);
            let _held = open_item(folder.path(), &disk, name, Grip::ACTING).unwrap();

            rename_and_back(&path).unwrap();
            let program = open_keeping(&path, FILE_LIST_DIRECTORY).map(drop);
            assert_eq!(code(program), Some(ERROR_SHARING_VIOLATION));
        }
        let held = open_item(folder.path(), &disk, "file", Grip::ACTING).unwrap();
        fs::write(folder.path().join("file"), "written meanwhile").unwrap();
        delete(&held.item).unwrap();
        drop(held);
        assert!(!folder.path().join("file").exists());
        assert!(folder.path().join("other name").exists());
    }

    #[test]
    fn a_handle_alone_keeps_the_file_as_it_is() {
        let (folder, disk) = some_items();
        let path = folder.path().join("file");
        let writer = OpenOptions::new().append(true).open(&path).unwrap();
        let busy = open_item(folder.path(), &disk, "file", Grip::ALONE);
        assert_eq!(busy.unwrap_err(), Failure::InUse);
        drop(writer);
        let held = open_item(folder.path(), &disk, "file", Grip::ALONE).unwrap();

        let sharing = Some(ERROR_SHARING_VIOLATION);
        assert_eq!(code(fs::write(&path, "no")), sharing);
        // By its other name too.
        assert_eq!(
            code(fs::write(folder.path().join("other name"), "no")),
            sharing
        );
        assert_eq!(code(rename_and_back(&path)), sharing);
        assert_eq!(fs::read(&path).unwrap(), b"text");
        delete(&held.item).unwrap();
        drop(held);
        assert!(!path.exists());

        let held = open_item(folder.path(), &disk, "folder", Grip::ALONE).unwrap();
        assert!(rename_and_back(&folder.path().join("folder")).is_err());
        fs::write(folder.path().join(r"folder\new"), "still possible").unwrap();
        let mut listed = 0;
        let listing = disk.contents(&held, &mut |_| {
            listed += 1;
            ControlFlow::Continue(())
        });
        assert_eq!((listing, listed), (Ok(()), 2));
    }

    #[test]
    fn another_grip_is_on_the_same_name_of_the_same_file() {
        let (folder, disk) = some_items();
        let root = folder.path();
        let held = open_item(root, &disk, "other name", Grip::ASKING).unwrap();
        fs::rename(root.join("other name"), root.join("renamed")).unwrap();
        fs::write(root.join("other name"), "another file").unwrap();

        let alone = regrip(&held.item, Grip::ALONE).unwrap();
        assert_eq!(identity_of(&alone), identity_of(&held.item));
        let mut renamed = Vec::new();
        descend(&mut renamed, "renamed".as_ref());
        assert!(place_of(&alone).unwrap().ends_with(&renamed));
        delete(&alone).unwrap();
        drop((alone, held));

        assert!(!root.join("renamed").exists());
        assert_eq!(fs::read(root.join("file")).unwrap(), b"text");
        assert_eq!(fs::read(root.join("other name")).unwrap(), b"another file");
    }

    #[test]
    fn the_tag_of_a_cloud_alone_does_not_put_content_in_the_cloud() {
        let away = FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        let point = FILE_ATTRIBUTE_REPARSE_POINT;
        assert!(is_away(away, 0));
        assert!(is_away(FILE_ATTRIBUTE_RECALL_ON_OPEN | point, 0));
        assert!(is_away(FILE_ATTRIBUTE_OFFLINE, 0));
        // Downloaded: the tag alone is left.
        assert!(!is_away(point, IO_REPARSE_TAG_CLOUD));

        assert_eq!(kind_of(away | point, IO_REPARSE_TAG_CLOUD), Kind::File);
        let folder = FILE_ATTRIBUTE_DIRECTORY | point;
        assert_eq!(kind_of(folder, IO_REPARSE_TAG_CLOUD), Kind::Directory);
        assert_eq!(kind_of(folder, IO_REPARSE_TAG_MOUNT_POINT), Kind::Link);
        assert_eq!((content(folder, 4_096), content(away, 4_096)), (0, 4_096));
    }

    /// Entries that are only in the cloud cannot be made here: one that says so while nothing
    /// has its name shows that none is opened.
    #[test]
    fn what_is_in_the_cloud_is_taken_as_listed() {
        let (folder, disk) = some_items();
        let (root, _) = open_root(folder.path().as_os_str()).unwrap();
        let entry = |attributes| walk::Entry {
            name: "not there".into(),
            file_id: Some(77u128.to_le_bytes()),
            attributes,
            tag: 0,
            logical: 5_000,
            allocated: 0,
            modified: 1_700_000_000,
            written: 133_444_736_000_000_000,
            changed: 0,
        };

        for attributes in [
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
        ] {
            let state = disk.entry_state(&root, &entry(attributes)).unwrap().state;
            let expected = State {
                file_id: 77,
                kind: Kind::File,
                logical: 5_000,
                modified: 1_700_000_000,
                cloud: true,
            };
            assert_eq!(state, expected);
        }
        let gone = disk.entry_state(&root, &entry(0));
        assert_eq!(gone.unwrap_err(), changed());
    }

    #[test]
    fn an_entry_that_became_something_else_is_an_error() {
        let (folder, disk) = some_items();
        let (root, _) = open_root(folder.path().as_os_str()).unwrap();
        let mut place = place_of(&root).unwrap();
        descend(&mut place, "folder".as_ref());
        let mut buffer = vec![0u64; BUFFER_WORDS];
        let mut entries = Vec::new();
        let all = list(&root, &mut buffer, &mut |entry| {
            entries.push(entry);
            Ok(ControlFlow::Continue(()))
        });
        assert_eq!(all, Ok(ControlFlow::Continue(())));
        let file = entries.iter().position(|e| e.name == "file").unwrap();
        let file = entries.swap_remove(file);
        let inner = entries.iter().position(|e| e.name == "folder").unwrap();
        let inner = entries.swap_remove(inner);
        let pending = Pending {
            name: inner.name.clone(),
            id: inner.file_id,
            number: 1,
        };
        assert!(disk.entry_state(&root, &file).is_ok());
        assert!(disk.enter(&root, &pending, &place).is_ok());

        // Exchanged for others of the same kind and name.
        let path = |name: &str| folder.path().join(name);
        fs::rename(path("file"), path("old file")).unwrap();
        fs::write(path("file"), "text").unwrap();
        fs::rename(path("folder"), path("old folder")).unwrap();
        fs::create_dir(path("folder")).unwrap();
        assert_eq!(disk.entry_state(&root, &file).unwrap_err(), changed());
        assert_eq!(disk.entry_state(&root, &inner).unwrap_err(), changed());
        assert_eq!(disk.enter(&root, &pending, &place).unwrap_err(), changed());

        fs::remove_dir(path("folder")).unwrap();
        assert_eq!(disk.enter(&root, &pending, &place).unwrap_err(), changed());
        fs::write(path("folder"), "a file now").unwrap();
        assert_eq!(disk.entry_state(&root, &inner).unwrap_err(), changed());
        assert_eq!(disk.enter(&root, &pending, &place).unwrap_err(), changed());
    }

    #[test]
    fn dates_are_those_of_the_scanner_used() {
        let (_folder, mut disk) = some_items();
        let told = |written| Told {
            identity: None,
            kind: Kind::File,
            logical: 1,
            written,
            created: 0,
            cloud: false,
        };
        let day_one = 116_444_736_000_000_000;
        for method in [Method::Walk, Method::FileIndex] {
            disk.method = method;
            assert_eq!(disk.state_of(&told(day_one + 25_000_000)).modified, 2);
            assert_eq!(disk.state_of(&told(day_one - 1)).modified, -1);
        }
        assert_eq!(disk.state_of(&told(0)).modified, -11_644_473_600);
        disk.method = Method::Walk;
        assert_eq!(disk.state_of(&told(0)).modified, i64::MIN);
    }

    #[test]
    fn a_date_hides_a_write_only_within_its_step() {
        let (folder, disk) = some_items();
        let held = open_item(folder.path(), &disk, "file", Grip::ASKING).unwrap();
        let mut seen = disk.look(&held.item, false).unwrap();
        let (first, last) = (1_000 * SECOND, 1_010 * SECOND);
        // Of a disk that tells when a file was last changed, and of FAT.
        for (changed, step) in [(1, SECOND / 10), (0, 4 * SECOND)] {
            seen.changed = changed;
            for (written, hides) in [
                (first - step, false),
                (first - step + 1, true),
                // One dated ahead, whose time comes before the file goes.
                (first + 5 * SECOND, true),
                (last + step - 1, true),
                (last + step, false),
                (i64::MIN, false),
                (i64::MAX, false),
            ] {
                seen.written = written;
                seen.entry = 0;
                let told = seen.may_hide_a_write(first, last);
                assert_eq!(told, hides, "{changed}: {written}");
                seen.entry = 7;
                assert!(!seen.may_hide_a_write(first, last));
            }
        }
        // Where a link leads is compared itself, and what is in a folder is looked at again.
        seen.written = first;
        seen.entry = 0;
        for kind in [Kind::Link, Kind::Directory] {
            seen.state.kind = kind;
            assert!(!seen.may_hide_a_write(first, last));
        }
    }

    #[test]
    fn an_id_that_does_not_fit_the_tree_is_never_compared() {
        let (_folder, mut disk) = some_items();
        let narrow = tree_id(Some(77u128.to_le_bytes()));
        assert_eq!(narrow, 77);
        assert!(disk.lasting_id(narrow));
        for wide in [1 << 64, u128::from(INVENTED_MIN), u128::from(u64::MAX)] {
            assert!(!disk.lasting_id(tree_id(Some(wide.to_le_bytes()))));
        }
        assert!(!disk.lasting_id(tree_id(None)));
        disk.lasting = false;
        assert!(!disk.lasting_id(narrow));
    }

    /// `file` and `inner` of 4 bytes in `folder`, which becomes a link to `elsewhere` with
    /// another `inner` at the next `step`.
    fn becomes_a_link(folder: &TempDir, step: Step) {
        let path = folder.path().join("folder");
        let elsewhere = folder.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("inner"), "else").unwrap();
        hooks::at(step, move || {
            fs::remove_file(path.join("inner")).unwrap();
            turn_into_junction(&path, &elsewhere);
        });
    }

    fn hold(disk: &WinPlatform, name: &str) -> Result<File, Failure> {
        let root = disk.hold_root()?;
        let mut place = place_of(&root).unwrap();
        descend(&mut place, name.as_ref());
        disk.hold_folder(&root, name.as_ref(), &place)
    }

    #[track_caller]
    fn assert_other<T>(result: Result<T, Failure>) {
        let result = result.map(|_| "accepted");
        assert!(matches!(result, Err(Failure::Other(_))), "{result:?}");
    }

    #[test]
    fn a_folder_that_becomes_a_link_before_it_is_held_is_refused() {
        let (folder, disk) = some_items();
        assert!(hold(&disk, "folder").is_ok());
        becomes_a_link(&folder, Step::FolderAsked);
        assert_other(hold(&disk, "folder"));
    }

    #[test]
    fn nothing_is_opened_through_a_held_folder_that_becomes_a_link() {
        let (folder, disk) = some_items();
        becomes_a_link(&folder, Step::FolderHeld);
        let root = folder.path().as_os_str().as_encoded_bytes();
        let opened = disk.open(&[root, b"folder", b"inner"]);
        assert!(opened.is_err(), "{opened:?}");
    }

    /// As on a server, where opening again goes by path and can find something else.
    #[test]
    fn a_handle_opened_again_must_be_on_the_same_thing() {
        let (folder, disk) = some_items();
        let other = folder.path().join("other folder");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("theirs"), "text").unwrap();
        let open = |path: &Path| open_keeping(path, FOLDER_ACCESS).unwrap();

        let held = open_item(folder.path(), &disk, "folder", Grip::ASKING).unwrap();
        hooks::reopen_as(open(&other));
        let mut seen = Vec::new();
        let listing = disk.contents(&held, &mut |entry| {
            seen.push(entry.name.to_vec());
            ControlFlow::Continue(())
        });
        assert_eq!(seen, Vec::<Vec<u8>>::new());
        assert_other(listing);

        hooks::reopen_as(open(&other));
        assert_other(regrip(&held.item, Grip::ACTING));
        assert!(regrip(&held.item, Grip::ACTING).is_ok());
    }

    #[test]
    fn an_entry_that_does_not_say_who_it_is_is_an_error() {
        let (folder, disk) = some_items();
        let held = open_item(folder.path(), &disk, "folder", Grip::ASKING).unwrap();
        let mut ignore = |_: &Entry<'_>| ControlFlow::Continue(());
        assert_eq!(disk.contents(&held, &mut ignore), Ok(()));
        hooks::at(Step::EntryListed, || hooks::forget_ids(1));
        assert_other(disk.contents(&held, &mut ignore));

        // Nor one that is entered, or opened by itself.
        fs::create_dir(folder.path().join(r"folder\sub")).unwrap();
        fs::remove_file(folder.path().join(r"folder\inner")).unwrap();
        let entered = disk.contents(&held, &mut |_| {
            hooks::forget_ids(1);
            ControlFlow::Continue(())
        });
        assert_other(entered);
        hooks::forget_ids(1);
        assert_other(disk.state(&held));

        // Nor one that must not be opened to be asked.
        let (root, facts) = open_root(folder.path().as_os_str()).unwrap();
        let mut away = walk::Entry {
            name: "away".into(),
            file_id: Some(77u128.to_le_bytes()),
            attributes: FILE_ATTRIBUTE_RECALL_ON_OPEN,
            tag: 0,
            logical: 1,
            allocated: 0,
            modified: 0,
            written: 0,
            changed: 0,
        };
        assert!(disk.entry_state(&root, &away).is_ok());
        away.file_id = None;
        assert_other(disk.entry_state(&root, &away));

        // Nor a root, which would count as one of a volume without ids.
        assert!(Mark::of(&root, &facts).is_ok());
        hooks::forget_ids(1);
        assert!(Mark::of(&root, &facts).is_err());
    }

    #[test]
    fn one_id_that_is_not_told_never_makes_a_platform_that_checks_none() {
        let (folder, _) = some_items();
        let scanner = WalkScanner {
            root: folder.path().to_path_buf(),
            threads: 1,
        };
        let scan = scanner.scan(&Progress::default()).unwrap();
        let mut failed = 0;
        loop {
            walk::fault::fail_id(failed + 1);
            let new = WinPlatform::new(folder.path(), &scan.tree, scan.meta.volume_id, scan.method);
            if walk::fault::is_ahead() {
                walk::fault::fail_id(0);
                assert!(new.unwrap().checked.is_some());
                break;
            }
            failed += 1;
            let checked = new.map(|platform| (platform.checked, platform.lasting));
            assert!(
                matches!(checked, Err(_) | Ok((Some(_), true))),
                "question {failed}: {checked:?}"
            );
        }
        // That of the volume and that of the root itself, at least.
        assert!(failed >= 2, "{failed}");
    }

    #[test]
    fn a_date_is_the_same_listed_and_asked() {
        let (folder, mut disk) = some_items();
        let (root, _) = open_root(folder.path().as_os_str()).unwrap();
        for method in [Method::Walk, Method::FileIndex] {
            disk.method = method;
            for written in [
                0,
                -1,
                1,
                116_444_736_000_000_000 - 1,
                133_000_000_000_000_000,
            ] {
                let entry = walk::Entry {
                    name: "not there".into(),
                    file_id: Some(77u128.to_le_bytes()),
                    attributes: FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
                    tag: 0,
                    logical: 1,
                    allocated: 0,
                    modified: walk::unix_time(written),
                    written,
                    changed: 0,
                };
                let told = Told {
                    identity: None,
                    kind: Kind::File,
                    logical: 1,
                    written,
                    created: 0,
                    cloud: true,
                };
                let listed = disk.entry_state(&root, &entry).unwrap().state;
                assert_eq!(listed.modified, disk.state_of(&told).modified, "{written}");
            }
        }
    }
}
