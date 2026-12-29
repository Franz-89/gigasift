//! What archiving a folder asks of Windows.

use std::ffi::OsString;
use std::fmt::Display;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::mem;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;

use unhoard_actions::Failure;
use unhoard_archive::{Facts, Platform};
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_MODE_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT, FILE_WRITE_THROUGH, FileModeInformation,
    NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL,
    ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED, FILETIME, SYSTEMTIME,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_STANDARD_INFO, FileAttributeTagInfo,
    FileStandardInfo, FileStreamInfo, GetDiskFreeSpaceExW, GetFileInformationByHandleEx,
    GetVolumeInformationByHandleW, WOF_PROVIDER_FILE,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_EXTERNAL_BACKING, WOF_CURRENT_VERSION};
use windows_sys::Win32::System::SystemServices::{
    FILE_NAMED_STREAMS, IO_REPARSE_TAG_DEDUP, IO_REPARSE_TAG_WOF,
};
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, FileTimeToSystemTime, SystemTimeToFileTime,
    SystemTimeToTzSpecificLocalTimeEx,
};

use super::delete::mark_surely;
use super::item::{basic_info, io_error, is_away, probe_writer};
use crate::relative::{SHARE_ALL, nt_result, rename_into};
use crate::reparse::is_cloud;
use crate::volume::QuietErrors;
use crate::walk::{identity_of, is_remote, narrow_id, query, verbatim, volume_facts};

/// Where a name of `FILE_STREAM_INFO` starts, after its two lengths and two sizes.
const STREAM_HEADER: usize = 24;
/// Far more than the streams of any file take.
const MOST_STREAM_WORDS: usize = 1 << 21;

/// Windows, as the archives of folders see it.
pub struct ArchivePlatform;

impl Platform for ArchivePlatform {
    fn facts(&self, path: &Path, metadata: &Metadata) -> io::Result<Facts> {
        facts_of(path, metadata.file_attributes())
    }

    fn free_space(&self, folder: &Path) -> io::Result<u64> {
        let _quiet = QuietErrors::new();
        let mut folder = wide_absolute(folder)?;
        // A share is taken only with it.
        if folder.last() != Some(&u16::from(b'\\')) {
            folder.push(u16::from(b'\\'));
        }
        folder.push(0);
        // What this user may still write, which a quota can make less than what is free.
        let mut free = 0;
        // SAFETY: `folder` is null-terminated, `free` is writable and the others may be null.
        let told = unsafe {
            GetDiskFreeSpaceExW(folder.as_ptr(), &mut free, ptr::null_mut(), ptr::null_mut())
        };
        if told == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(free)
    }

    /// Zero where Windows cannot say, which only moves the local date of an entry: its UTC
    /// date is kept beside it.
    fn utc_offset(&self, unix_seconds: i64) -> i32 {
        // Null stands for the zone of this PC, with the rules it had in each year.
        offset_at(ptr::null(), unix_seconds).unwrap_or(0)
    }

    /// The file must have been opened with the right to delete.
    fn rename_new(&self, file: &File, _: &Path, to: &Path) -> io::Result<()> {
        let _quiet = QuietErrors::new();
        let to = PathBuf::from(OsString::from_wide(&wide_absolute(to)?));
        let (Some(folder), Some(name)) = (to.parent(), to.file_name()) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let folder = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL)
            .open(folder)?;
        // The originals leave after this, so the name must be on the disk.
        write_through(file)?;
        rename_into(file, &folder, name)
    }

    /// The file must have been opened with the right to delete.
    fn remove(&self, file: &File, _: &Path) -> io::Result<()> {
        let _quiet = QuietErrors::new();
        mark_surely(file).map_err(io_error)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        let _quiet = QuietErrors::new();
        // As a platform for actions has it for what it lists.
        let facts = volume_facts(file).ok()?;
        let identity = identity_of(file).filter(|_| facts.lasting_ids())?;
        narrow_id(identity.id)
    }
}

/// From here on what is done through the handle is on the disk before the answer.
fn write_through(file: &File) -> io::Result<()> {
    let mode = FILE_MODE_INFORMATION {
        // The second says how the handle was opened, which has to be said again.
        Mode: FILE_WRITE_THROUGH | FILE_SYNCHRONOUS_IO_NONALERT,
    };
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open, and the information class takes this type.
    let result = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut status,
            (&raw const mode).cast(),
            mem::size_of_val(&mode) as u32,
            FileModeInformation,
        )
    };
    nt_result(result)
}

/// The path with no length limit and every name as it is, for every function that takes one.
/// Only `/` is rewritten. A relative path is not completed, as that would drop dots and spaces
/// at the end of names, and `.` and `..` are not worked out.
fn wide_absolute(path: &Path) -> io::Result<Vec<u16>> {
    let refused = |why| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    if !path.is_absolute() {
        return refused("the path is not absolute");
    }
    let separator = u16::from(b'\\');
    let units: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|unit| match unit {
            0x2F => separator,
            unit => unit,
        })
        .collect();
    // Windows would stop at it, and act on what the start of the path names.
    if units.contains(&0) {
        return refused("the path has a null in it");
    }
    let dot = u16::from(b'.');
    let mut names = units.split(|&unit| unit == separator);
    if names.any(|name| name == [dot] || name == [dot, dot]) {
        return refused("the path has a . or .. in it");
    }
    let path = OsString::from_wide(&units);
    Ok(verbatim(Path::new(&path)).encode_wide().collect())
}

/// Fails while another program has the file open for writing. It is asked by opening the file to
/// read without sharing writing, for that instant alone. A program that wrote through a mapping
/// and then closed the file is not seen: Windows does not tell.
///
/// Never to be asked of a placeholder.
pub(super) fn check_no_writer(file: &File) -> io::Result<()> {
    probe_writer(file).map_err(|failure| match failure {
        Failure::InUse => io::Error::new(
            io::ErrorKind::ResourceBusy,
            "another program has it open for writing",
        ),
        other => io_error(other),
    })
}

/// `listed` are the attributes that the listing of the folder gave.
fn facts_of(path: &Path, listed: u32) -> io::Result<Facts> {
    // Nothing is asked of a placeholder, and nothing unasked reads as harmless.
    let placeholder = |attributes: u32| Facts {
        names: u64::MAX,
        link: false,
        encrypted: attributes & FILE_ATTRIBUTE_ENCRYPTED != 0,
        cloud: true,
        extra_streams: true,
        changed: 0,
    };
    let path = OsString::from_wide(&wide_absolute(path)?);
    if is_away(listed, 0) {
        return Ok(placeholder(listed));
    }
    let _quiet = QuietErrors::new();
    // Asking only, which no other program can hinder, and of a link itself.
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(path)?;
    if is_remote(&file) {
        return Err(unfit(NoArchive::Network));
    }
    let basic = basic_info(&file)?;
    let attributes = basic.FileAttributes;
    if is_away(attributes, 0) {
        return Ok(placeholder(attributes));
    }
    let standard = standard_info(&file)?;
    if standard.NumberOfLinks == 0 {
        return Err(io::Error::other("the file is being deleted"));
    }
    let tag = reparse_tag(&file, attributes)?;
    if is_away(attributes, tag) {
        return Ok(placeholder(attributes));
    }
    let link = reparse_holds_data(attributes, tag);
    let encrypted = (attributes | listed) & FILE_ATTRIBUTE_ENCRYPTED != 0;
    // What is encrypted is refused anyway, and its content may be closed to this user.
    if !encrypted && !link && attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        check_no_writer(&file)?;
    }
    // Minutes can pass before the folder is looked at again, and size and date can be put back.
    let changed = recorded_change(basic.ChangeTime, &volume_of_file(&file)?.name);
    let changed = changed.ok_or_else(|| unfit(NoArchive::NoChangeTime))?;
    Ok(Facts {
        names: u64::from(standard.NumberOfLinks),
        link,
        encrypted,
        cloud: false,
        // A link is refused as one, and need not answer anything more.
        extra_streams: not_archived(&file, attributes, tag)?.is_some(),
        changed,
    })
}

/// Why no archive is made of anything on a volume.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoArchive {
    /// It is, or may be, on another computer: a server may answer the time of the last change
    /// with that of the last write, and has no Bin for the original either.
    Network,
    /// The disk keeps no time of the last change.
    NoChangeTime,
}

fn unfit(why: NoArchive) -> io::Error {
    let why = match why {
        NoArchive::Network => {
            "it is, or may be, on a network volume, where no change could be ruled out"
        }
        NoArchive::NoChangeTime => {
            "the disk keeps no time of the last change, so no change could be ruled out"
        }
    };
    io::Error::new(io::ErrorKind::Unsupported, why)
}

/// Why no archive would be made of this folder, as making one would find out only once asked to.
/// It reads nothing but what the folder and its volume say of themselves.
pub fn no_archive(folder: &Path) -> io::Result<Option<NoArchive>> {
    let _quiet = QuietErrors::new();
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(folder)?;
    if is_remote(&file) {
        return Ok(Some(NoArchive::Network));
    }
    let changed = recorded_change(basic_info(&file)?.ChangeTime, &volume_of_file(&file)?.name);
    Ok(changed.is_none().then_some(NoArchive::NoChangeTime))
}

/// The time of the last change, if it is one. FAT and exFAT keep none, whatever is answered for
/// them, and nobody can set the zero that stands for none.
pub(super) fn recorded_change(value: i64, file_system: &str) -> Option<i64> {
    let kept = !["FAT", "FAT32", "exFAT"]
        .iter()
        .any(|without| file_system.eq_ignore_ascii_case(without));
    (kept && value > 0).then_some(value)
}

pub(super) fn standard_info(file: &File) -> io::Result<FILE_STANDARD_INFO> {
    // SAFETY: the information class fills this type, which is made of integers only.
    let info: Option<FILE_STANDARD_INFO> = unsafe { query(file, FileStandardInfo) };
    info.ok_or_else(io::Error::last_os_error)
}

/// Zero for what is no reparse point.
pub(super) fn reparse_tag(file: &File, attributes: u32) -> io::Result<u32> {
    // Not asked for otherwise: a file system without them refuses the question.
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(0);
    }
    // SAFETY: the information class fills this type, which is made of integers only.
    let info: Option<FILE_ATTRIBUTE_TAG_INFO> = unsafe { query(file, FileAttributeTagInfo) };
    Ok(info.ok_or_else(io::Error::last_os_error)?.ReparseTag)
}

/// Links of every kind, and every other reparse point whose point may be all there is to it,
/// as that of the alias of an app. The known ones only change where the content is kept.
pub(super) fn reparse_holds_data(attributes: u32, tag: u32) -> bool {
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        && !(is_cloud(tag) || tag == IO_REPARSE_TAG_DEDUP || tag == IO_REPARSE_TAG_WOF)
}

/// What an open file or folder, with these attributes and this reparse tag, has that no archive
/// has.
fn not_archived(file: &File, attributes: u32, tag: u32) -> io::Result<Option<&'static str>> {
    if reparse_holds_data(attributes, tag) {
        return Ok(Some("a reparse point"));
    }
    Ok(named_streams(file, tag)?.then_some("a stream"))
}

/// Fails if an open file or folder has something that an archive of it would not have, or does not
/// tell. The survey of a folder goes by the same rule.
pub(super) fn check_bare(file: &File, name: impl Display) -> Result<(), Failure> {
    let attributes = basic_info(file).map(|basic| basic.FileAttributes);
    let more = attributes.and_then(|attributes| {
        let tag = reparse_tag(file, attributes)?;
        not_archived(file, attributes, tag)
    });
    Err(Failure::Other(match more {
        Ok(None) => return Ok(()),
        Ok(Some(what)) => format!("{name} has {what}, which its archive does not have"),
        Err(error) => format!("{name} does not tell whether its archive has all of it: {error}"),
    }))
}

/// Whether an open file or folder, whose reparse point has `tag`, has a stream other than its
/// content and the mark of a download.
pub(super) fn named_streams(file: &File, tag: u32) -> io::Result<bool> {
    let mut buffer = vec![0u64; 512];
    loop {
        // SAFETY: the handle is open and `buffer` is writable for the size passed.
        let told = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStreamInfo,
                buffer.as_mut_ptr().cast(),
                mem::size_of_val(buffer.as_slice()) as u32,
            )
        };
        if told != 0 {
            let bytes: Vec<u8> = buffer.iter().flat_map(|word| word.to_le_bytes()).collect();
            let in_place = tag == IO_REPARSE_TAG_WOF && compressed_in_place(file);
            return has_other_stream(&bytes, in_place);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_MORE_DATA | ERROR_INSUFFICIENT_BUFFER)
                if buffer.len() < MOST_STREAM_WORDS =>
            {
                buffer.resize(buffer.len() * 2, 0);
            }
            // A folder without any.
            Some(ERROR_HANDLE_EOF) => return Ok(false),
            _ => return streams_refused(error, || keeps_streams(file)),
        }
    }
}

/// Whether Windows holds the content of the file compressed in a stream of the file itself. With
/// an image of Windows behind it, or with no filter to say, a stream of that name is other data.
pub(super) fn compressed_in_place(file: &File) -> bool {
    // The version and the provider, then what the provider adds.
    let mut backing = [0u32; 32];
    let mut length = 0;
    // SAFETY: the handle is open and synchronous, `backing` is writable for the size passed and
    // there is no input.
    let told = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_GET_EXTERNAL_BACKING,
            ptr::null(),
            0,
            backing.as_mut_ptr().cast(),
            mem::size_of_val(&backing) as u32,
            &mut length,
            ptr::null_mut(),
        )
    };
    told != 0 && backing[..2] == [WOF_CURRENT_VERSION, WOF_PROVIDER_FILE]
}

/// What the failure to list the streams says: there are none where the question is one that a
/// file system without named streams does not know. Anything else is no answer.
fn streams_refused(error: io::Error, keeps: impl FnOnce() -> io::Result<bool>) -> io::Result<bool> {
    let unsupported = matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(
            ERROR_INVALID_PARAMETER
                | ERROR_NOT_SUPPORTED
                | ERROR_INVALID_LEVEL
                | ERROR_INVALID_FUNCTION
        )
    );
    if unsupported && !keeps()? {
        Ok(false)
    } else {
        Err(error)
    }
}

fn keeps_streams(file: &File) -> io::Result<bool> {
    Ok(volume_of_file(file)?.features & FILE_NAMED_STREAMS != 0)
}

/// What the volume of an open file says of itself.
pub(super) struct FileSystem {
    pub(super) name: String,
    features: u32,
}

pub(super) fn volume_of_file(file: &File) -> io::Result<FileSystem> {
    let mut features = 0;
    let mut name = [0u16; 64];
    // SAFETY: the handle is open, `features` and `name` are writable for the length passed and
    // the others may be null.
    let told = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut features,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if told == 0 {
        return Err(io::Error::last_os_error());
    }
    let length = name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len());
    Ok(FileSystem {
        name: String::from_utf16_lossy(&name[..length]),
        features,
    })
}

/// `in_place` says that the file is compressed into a stream of its own.
fn has_other_stream(list: &[u8], in_place: bool) -> io::Result<bool> {
    let damaged = || io::Error::new(io::ErrorKind::InvalidData, "the list of streams is damaged");
    let number = |entry: &[u8], at: usize| -> io::Result<usize> {
        let bytes = entry.get(at..at + 4).ok_or_else(damaged)?;
        Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| damaged())?) as usize)
    };
    let mut rest = list;
    loop {
        let (next, length) = (number(rest, 0)?, number(rest, 4)?);
        let name = rest
            .get(STREAM_HEADER..)
            .and_then(|name| name.get(..length));
        let (pairs, half) = name.ok_or_else(damaged)?.as_chunks();
        if !half.is_empty() || next != 0 && next < STREAM_HEADER + length {
            return Err(damaged());
        }
        let units: Vec<u16> = pairs.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        // Stream names, as file names, are told apart without regard to case.
        let ordinary = String::from_utf16(&units).is_ok_and(|name| {
            name == "::$DATA"
                || name.eq_ignore_ascii_case(":Zone.Identifier:$DATA")
                // Where the content of a compressed program is kept, which is read as content.
                || in_place
                    && name.eq_ignore_ascii_case(":WofCompressedData:$DATA")
        });
        if !ordinary {
            return Ok(true);
        }
        if next == 0 {
            return Ok(false);
        }
        rest = rest.get(next..).ok_or_else(damaged)?;
    }
}

/// Seconds to add to UTC to get the time of `zone` at that moment.
fn offset_at(zone: *const DYNAMIC_TIME_ZONE_INFORMATION, unix_seconds: i64) -> Option<i32> {
    /// Seconds from 1601, where Windows starts counting, to 1970.
    const EPOCH: i64 = 11_644_473_600;
    /// The second day of 1601, the first that every zone can say.
    const FIRST: i64 = 86_400 - EPOCH;
    /// The last moment a zip can date, in 2107.
    const LAST: i64 = 4_354_819_198;
    let utc = (unix_seconds.clamp(FIRST, LAST) + EPOCH) as u64 * 10_000_000;
    let time = FILETIME {
        dwLowDateTime: utc as u32,
        dwHighDateTime: (utc >> 32) as u32,
    };
    let mut universal = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    let mut there = FILETIME::default();
    // SAFETY: every pointer is to a value of its type, and `zone` is null or one too.
    let converted = unsafe {
        FileTimeToSystemTime(&time, &mut universal) != 0
            && SystemTimeToTzSpecificLocalTimeEx(zone, &universal, &mut local) != 0
            && SystemTimeToFileTime(&local, &mut there) != 0
    };
    if !converted {
        return None;
    }
    let there = u64::from(there.dwHighDateTime) << 32 | u64::from(there.dwLowDateTime);
    i32::try_from((there as i64 - utc as i64) / 10_000_000).ok()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use windows_sys::Wdk::Storage::FileSystem::NtQueryInformationFile;
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL, ERROR_INVALID_PARAMETER,
        ERROR_IO_DEVICE, ERROR_NOT_SUPPORTED,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_GENERIC_READ,
    };
    use windows_sys::Win32::System::SystemServices::{
        IO_REPARSE_TAG_APPEXECLINK, IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_DEDUP,
        IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_WOF,
    };
    use windows_sys::Win32::System::Time::EnumDynamicTimeZoneInformation;

    use super::super::hooks::{self, Change};
    use super::*;

    /// Nothing has this path, so only an answer that opens nothing can be given.
    #[test]
    fn a_placeholder_is_told_from_its_listing_without_being_opened() {
        let nowhere = Path::new(r"C:\no such folder\no such file");
        for away in [
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
        ] {
            let facts = facts_of(nowhere, away | FILE_ATTRIBUTE_ENCRYPTED).unwrap();
            assert!(facts.cloud);
            assert!(facts.encrypted);
            // What was not asked never reads as harmless.
            assert!(facts.extra_streams);
            assert_ne!(facts.names, 1);
        }
        let error = facts_of(nowhere, FILE_ATTRIBUTE_ARCHIVE).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn what_the_listing_says_is_encrypted_is_encrypted() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("file");
        fs::write(&file, "text").unwrap();
        assert!(!facts_of(&file, FILE_ATTRIBUTE_ARCHIVE).unwrap().encrypted);
        assert!(facts_of(&file, FILE_ATTRIBUTE_ENCRYPTED).unwrap().encrypted);
    }

    #[test]
    fn a_reparse_point_holds_data_unless_reading_the_file_gives_all_of_it() {
        let point = FILE_ATTRIBUTE_REPARSE_POINT;
        for tag in [IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_APPEXECLINK, 0x42] {
            assert!(reparse_holds_data(point, tag), "{tag:x}");
            let folder = point | FILE_ATTRIBUTE_DIRECTORY;
            assert!(reparse_holds_data(folder, tag), "{tag:x}");
        }
        for tag in [
            IO_REPARSE_TAG_CLOUD,
            IO_REPARSE_TAG_DEDUP,
            IO_REPARSE_TAG_WOF,
        ] {
            assert!(!reparse_holds_data(point, tag), "{tag:x}");
        }
        assert!(!reparse_holds_data(FILE_ATTRIBUTE_ARCHIVE, 0x42));
    }

    /// A list of streams as Windows lays it out.
    fn streams(names: &[&str]) -> Vec<u8> {
        let mut list = Vec::new();
        for (number, name) in names.iter().enumerate() {
            let units: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let size = (STREAM_HEADER + units.len()).next_multiple_of(8);
            let next = if number + 1 < names.len() { size } else { 0 };
            let start = list.len();
            list.extend((next as u32).to_le_bytes());
            list.extend((units.len() as u32).to_le_bytes());
            list.extend([0; 16]);
            list.extend(units);
            list.resize(start + size, 0);
        }
        list
    }

    #[test]
    fn only_the_content_and_the_download_mark_are_no_extra_stream() {
        let other = |names: &[&str]| has_other_stream(&streams(names), false).unwrap();
        assert!(!other(&["::$DATA"]));
        assert!(!other(&["::$DATA", ":Zone.Identifier:$DATA"]));
        assert!(!other(&[":zone.identifier:$DATA"]));
        assert!(other(&["::$DATA", ":notes:$DATA"]));
        assert!(other(&[
            ":Zone.Identifier:$DATA",
            ":Zone.Identifier2:$DATA"
        ]));
        for damaged in [&[0u8; 3][..], &streams(&["::$DATA"])[..STREAM_HEADER]] {
            assert!(has_other_stream(damaged, false).is_err());
        }
        let mut lost = streams(&["::$DATA", "::$DATA"]);
        lost[0] = 200;
        assert!(has_other_stream(&lost, false).is_err());
        lost[0] = 4;
        assert!(has_other_stream(&lost, false).is_err());
    }

    #[test]
    fn the_stream_of_compression_is_content_only_of_a_file_compressed_into_it() {
        let list = streams(&["::$DATA", ":WofCompressedData:$DATA"]);
        assert!(!has_other_stream(&list, true).unwrap());
        assert!(has_other_stream(&list, false).unwrap());
        let more = streams(&[":WofCompressedData:$DATA", ":notes:$DATA"]);
        assert!(has_other_stream(&more, true).unwrap());
    }

    #[test]
    fn windows_says_which_file_it_holds_compressed_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("program");
        fs::write(&path, b"abcdefgh".repeat(12_800)).unwrap();
        let file = File::open(&path).unwrap();
        assert!(!compressed_in_place(&file));
        drop(file);
        let made = Command::new("compact")
            .args(["/c", "/exe:xpress4k"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(compressed_in_place(&File::open(&path).unwrap()));
    }

    /// Whatever Windows answers, what is told is what became of the file.
    #[test]
    fn a_removal_is_told_as_it_went() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("partial");
        let make = || {
            fs::write(&path, "text").unwrap();
            let mut options = OpenOptions::new();
            let options = options.access_mode(DELETE | FILE_GENERIC_READ);
            options.share_mode(SHARE_ALL).open(&path).unwrap()
        };

        let file = make();
        let refused = hooks::refuse(Change::Mark, 9);
        let refused_too = hooks::refuse(Change::Unmark, 9);
        assert!(ArchivePlatform.remove(&file, &path).is_err());
        drop((refused, refused_too, file));
        assert!(path.exists());

        let file = make();
        let misreported = hooks::misreport(Change::Mark, 9, ERROR_IO_DEVICE);
        ArchivePlatform.remove(&file, &path).unwrap();
        drop((misreported, file));
        assert!(!path.exists());

        // Without the right to delete.
        fs::write(&path, "text").unwrap();
        let file = File::open(&path).unwrap();
        assert!(ArchivePlatform.remove(&file, &path).is_err());
        drop(file);
        assert!(path.exists());
    }

    #[test]
    fn a_name_cut_in_half_or_run_over_is_damage() {
        let mut odd = streams(&["::$DATA"]);
        odd[4] -= 1;
        assert!(has_other_stream(&odd, false).is_err());
        // The next entry starts within the name of this one.
        let mut overlapping = streams(&["::$DATA", "::$DATA"]);
        overlapping[0] = STREAM_HEADER as u8;
        assert!(has_other_stream(&overlapping, false).is_err());
    }

    #[test]
    fn only_a_question_that_is_not_supported_means_there_are_no_streams() {
        let asked = |code: u32, keeps: bool| {
            streams_refused(io::Error::from_raw_os_error(code as i32), || Ok(keeps))
        };
        for code in [
            ERROR_INVALID_PARAMETER,
            ERROR_NOT_SUPPORTED,
            ERROR_INVALID_LEVEL,
            ERROR_INVALID_FUNCTION,
        ] {
            assert!(!asked(code, false).unwrap(), "{code}");
            assert!(asked(code, true).is_err(), "{code}");
        }
        for code in [ERROR_ACCESS_DENIED, ERROR_IO_DEVICE, ERROR_MORE_DATA] {
            assert!(asked(code, false).is_err(), "{code}");
        }
        let unknown = io::Error::from_raw_os_error(ERROR_NOT_SUPPORTED as i32);
        let silent = || Err(io::ErrorKind::PermissionDenied.into());
        assert!(streams_refused(unknown, silent).is_err());
    }

    /// As on a server, where opening again goes by path and can find something else.
    #[test]
    fn the_writer_is_asked_after_on_the_very_file() {
        let temp = tempfile::tempdir().unwrap();
        let (one, other) = (temp.path().join("one"), temp.path().join("other"));
        fs::write(&one, "text").unwrap();
        fs::write(&other, "text").unwrap();
        let held = File::open(&one).unwrap();
        hooks::reopen_as(File::open(&other).unwrap());
        assert!(check_no_writer(&held).is_err());
        check_no_writer(&held).unwrap();
    }

    #[test]
    fn an_encrypted_file_is_told_without_opening_its_content() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, "text").unwrap();
        // Its content cannot be opened beside a writer, which a question about it would tell.
        let _writer = OpenOptions::new().write(true).open(&path).unwrap();
        assert!(facts_of(&path, 0).is_err());
        let told = facts_of(&path, FILE_ATTRIBUTE_ENCRYPTED).unwrap();
        assert!(told.encrypted && !told.cloud, "{told:?}");
    }

    #[test]
    fn every_path_is_checked_and_spelled_in_one_way() {
        let spelled = |path: &str| {
            wide_absolute(Path::new(path)).map(|wide| String::from_utf16(&wide).unwrap())
        };
        assert_eq!(spelled("C:/a/b. ").unwrap(), r"\\?\C:\a\b. ");
        assert_eq!(
            spelled("//server/share/a").unwrap(),
            r"\\?\UNC\server\share\a"
        );
        assert_eq!(spelled(r"\\?\C:\a").unwrap(), r"\\?\C:\a");
        for path in [
            "a",
            r"C:a",
            r"\a",
            "C:\\a\0b",
            r"C:\a\..\b",
            r"C:\a\.\b",
            "C:/a/..",
        ] {
            let refused = spelled(path).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{path:?}");
            let facts = facts_of(Path::new(path), FILE_ATTRIBUTE_RECALL_ON_OPEN);
            assert!(facts.is_err(), "{path:?}");
        }
    }

    #[test]
    fn a_name_is_given_through_a_handle_that_waits_for_the_disk() {
        let temp = tempfile::tempdir().unwrap();
        let (from, to) = (temp.path().join("from"), temp.path().join("to"));
        fs::write(&from, "text").unwrap();
        let file = OpenOptions::new()
            .access_mode(FILE_GENERIC_READ | DELETE)
            .open(&from)
            .unwrap();
        let mode = || {
            let mut mode = FILE_MODE_INFORMATION::default();
            let mut status = IO_STATUS_BLOCK::default();
            // SAFETY: the handle is open, and `mode` is writable and of the type of the class.
            let result = unsafe {
                NtQueryInformationFile(
                    file.as_raw_handle(),
                    &mut status,
                    (&raw mut mode).cast(),
                    mem::size_of_val(&mode) as u32,
                    FileModeInformation,
                )
            };
            nt_result(result).unwrap();
            mode.Mode & FILE_WRITE_THROUGH
        };
        assert_eq!(mode(), 0);
        ArchivePlatform.rename_new(&file, &from, &to).unwrap();
        assert_eq!(mode(), FILE_WRITE_THROUGH);
        assert_eq!(fs::read(&to).unwrap(), b"text");
        assert!(!from.exists());
    }

    #[test]
    fn the_number_of_a_file_is_the_one_the_disk_lists() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, "text").unwrap();
        let folder = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(temp.path())
            .unwrap();
        let listed = super::super::item::listed(&folder, "file".as_ref()).unwrap();
        let told = ArchivePlatform.lasting_id(&File::open(&path).unwrap());
        assert!(told.is_some());
        assert_eq!(told, listed.file_id.and_then(narrow_id));
    }

    #[test]
    fn nothing_keeps_a_zip_from_the_disk_of_the_tests() {
        let folder = tempfile::tempdir().unwrap();

        assert_eq!(no_archive(folder.path()).unwrap(), None);
        assert!(no_archive(&folder.path().join("missing")).is_err());
    }

    #[test]
    fn a_change_time_counts_only_where_the_disk_keeps_one() {
        assert_eq!(recorded_change(7, "NTFS"), Some(7));
        assert_eq!(recorded_change(7, "ReFS"), Some(7));
        for name in ["FAT", "FAT32", "exFAT"] {
            assert_eq!(recorded_change(7, name), None, "{name}");
        }
        assert_eq!(recorded_change(0, "NTFS"), None);
        assert_eq!(recorded_change(-1, "NTFS"), None);
    }

    fn zone(key: &str) -> DYNAMIC_TIME_ZONE_INFORMATION {
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
        for number in 0.. {
            // SAFETY: `zone` is writable.
            let status = unsafe { EnumDynamicTimeZoneInformation(number, &mut zone) };
            assert_eq!(status, 0, "{key} is not a time zone of this Windows");
            let name = &zone.TimeZoneKeyName;
            let length = name
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(name.len());
            if String::from_utf16_lossy(&name[..length]) == key {
                break;
            }
        }
        zone
    }

    #[test]
    fn the_offset_is_that_of_the_date() {
        let rome = zone("W. Europe Standard Time");
        let pacific = zone("Pacific Standard Time");
        // Noon UTC of 15 January and of 15 July 2024.
        assert_eq!(offset_at(&rome, 1_705_320_000), Some(3_600));
        assert_eq!(offset_at(&rome, 1_721_044_800), Some(7_200));
        // 20 March: the United States moved their clocks in April until 2006.
        assert_eq!(offset_at(&pacific, 1_142_856_000), Some(-28_800));
        assert_eq!(offset_at(&pacific, 1_174_392_000), Some(-25_200));
    }

    #[test]
    fn the_hour_that_comes_twice_and_dates_before_1970_have_their_offset() {
        let rome = zone("W. Europe Standard Time");
        // 00:30 and 01:30 UTC of 27 October 2024 are both half past two in Rome.
        assert_eq!(offset_at(&rome, 1_729_989_000), Some(7_200));
        assert_eq!(offset_at(&rome, 1_729_992_600), Some(3_600));
        // 15 July 1969.
        assert_eq!(offset_at(&rome, -14_644_800), Some(7_200));
    }

    #[test]
    fn a_date_that_no_clock_has_does_not_panic() {
        for seconds in [i64::MIN, -1, 0, i64::MAX] {
            let offset = ArchivePlatform.utc_offset(seconds);
            assert!(offset.abs() <= 14 * 3_600, "{offset}");
        }
    }
}
