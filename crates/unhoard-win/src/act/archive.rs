//! What archiving a folder asks of Windows.

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::mem;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;

use unhoard_archive::{Facts, Platform};
use windows_sys::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, FILETIME, SYSTEMTIME,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_STANDARD_INFO, FileAttributeTagInfo,
    FileBasicInfo, FileStandardInfo, FileStreamInfo, GetDiskFreeSpaceExW,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW, MOVEFILE_WRITE_THROUGH,
    MoveFileExW,
};
use windows_sys::Win32::System::SystemServices::{
    FILE_NAMED_STREAMS, IO_REPARSE_TAG_DEDUP, IO_REPARSE_TAG_WOF,
};
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, FileTimeToSystemTime, SystemTimeToFileTime,
    SystemTimeToTzSpecificLocalTimeEx,
};

use super::item::is_away;
use crate::relative::SHARE_ALL;
use crate::reparse::is_cloud;
use crate::volume::QuietErrors;
use crate::walk::{query, verbatim};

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

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        let _quiet = QuietErrors::new();
        let (mut from, mut to) = (wide_absolute(from)?, wide_absolute(to)?);
        from.push(0);
        to.push(0);
        // Neither replacing nor copying is asked for. The originals leave after this, so the
        // name must be on the disk.
        // SAFETY: both names are null-terminated.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// The path with no length limit and every name as it is. A relative one is not completed, as
/// that would drop dots and spaces at the end of names.
fn wide_absolute(path: &Path) -> io::Result<Vec<u16>> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path is not absolute",
        ));
    }
    Ok(verbatim(path).encode_wide().collect())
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
    if is_away(listed) {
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
        .open(verbatim(path))?;
    let basic = basic_info(&file)?;
    let attributes = basic.FileAttributes;
    if is_away(attributes) {
        return Ok(placeholder(attributes));
    }
    let standard = standard_info(&file)?;
    if standard.NumberOfLinks == 0 {
        return Err(io::Error::other("the file is being deleted"));
    }
    Ok(Facts {
        names: u64::from(standard.NumberOfLinks),
        link: reparse_holds_data(attributes, reparse_tag(&file, attributes)?),
        encrypted: (attributes | listed) & FILE_ATTRIBUTE_ENCRYPTED != 0,
        cloud: false,
        extra_streams: named_streams(&file)?,
        changed: basic.ChangeTime,
    })
}

pub(super) fn basic_info(file: &File) -> io::Result<FILE_BASIC_INFO> {
    // SAFETY: the information class fills this type, which is made of integers only.
    let info: Option<FILE_BASIC_INFO> = unsafe { query(file, FileBasicInfo) };
    info.ok_or_else(io::Error::last_os_error)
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

/// Whether an open file or folder has a stream other than its content and the mark of a
/// download.
pub(super) fn named_streams(file: &File) -> io::Result<bool> {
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
            return has_other_stream(&bytes);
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
            // A file system without named streams refuses the question.
            _ if !keeps_streams(file)? => return Ok(false),
            _ => return Err(error),
        }
    }
}

fn keeps_streams(file: &File) -> io::Result<bool> {
    let mut features = 0;
    // SAFETY: the handle is open, `features` is writable and the others may be null.
    let told = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut features,
            ptr::null_mut(),
            0,
        )
    };
    if told == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(features & FILE_NAMED_STREAMS != 0)
}

fn has_other_stream(list: &[u8]) -> io::Result<bool> {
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
        let units: Vec<u16> = name
            .ok_or_else(damaged)?
            .as_chunks()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        // Stream names, as file names, are told apart without regard to case.
        let ordinary = String::from_utf16(&units).is_ok_and(|name| {
            name == "::$DATA" || name.eq_ignore_ascii_case(":Zone.Identifier:$DATA")
        });
        if !ordinary {
            return Ok(true);
        }
        if next == 0 {
            return Ok(false);
        }
        if next < STREAM_HEADER {
            return Err(damaged());
        }
        rest = rest.get(next..).ok_or_else(damaged)?;
    }
}

/// Seconds to add to UTC to get the time of `zone` at that moment.
fn offset_at(zone: *const DYNAMIC_TIME_ZONE_INFORMATION, unix_seconds: i64) -> Option<i32> {
    /// Seconds from 1601, where Windows starts counting, to 1970.
    const EPOCH: i64 = 11_644_473_600;
    /// The last moment a zip can date, in 2107.
    const LAST: i64 = 4_354_819_198;
    let utc = (unix_seconds.clamp(0, LAST) + EPOCH) as u64 * 10_000_000;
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

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    };
    use windows_sys::Win32::System::SystemServices::{
        IO_REPARSE_TAG_APPEXECLINK, IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_DEDUP,
        IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_WOF,
    };
    use windows_sys::Win32::System::Time::EnumDynamicTimeZoneInformation;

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
        let other = |names: &[&str]| has_other_stream(&streams(names)).unwrap();
        assert!(!other(&["::$DATA"]));
        assert!(!other(&["::$DATA", ":Zone.Identifier:$DATA"]));
        assert!(!other(&[":zone.identifier:$DATA"]));
        assert!(other(&["::$DATA", ":notes:$DATA"]));
        assert!(other(&[
            ":Zone.Identifier:$DATA",
            ":Zone.Identifier2:$DATA"
        ]));
        for damaged in [&[0u8; 3][..], &streams(&["::$DATA"])[..STREAM_HEADER]] {
            assert!(has_other_stream(damaged).is_err());
        }
        let mut lost = streams(&["::$DATA", "::$DATA"]);
        lost[0] = 200;
        assert!(has_other_stream(&lost).is_err());
        lost[0] = 4;
        assert!(has_other_stream(&lost).is_err());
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
    fn a_date_that_no_clock_has_does_not_panic() {
        for seconds in [i64::MIN, -1, 0, i64::MAX] {
            let offset = ArchivePlatform.utc_offset(seconds);
            assert!(offset.abs() <= 14 * 3_600, "{offset}");
        }
    }
}
