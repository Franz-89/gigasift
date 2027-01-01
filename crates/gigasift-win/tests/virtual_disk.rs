//! Both ways of scanning on real volumes: virtual disks that CI creates and throws away.
//!
//! `.github/scripts/virtual-disk.ps1` makes the disk and says which volume it is. Everything
//! written here goes to that volume and nowhere else.
//!
//! What the scans report is checked against the list of what was created, and the space each
//! entry takes against what Windows itself says, never against our own reading of the disk.

#![cfg(windows)]

#[path = "support/ci_disk.rs"]
mod ci_disk;
#[path = "support/standard_user.rs"]
mod standard_user;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::mem::{self, offset_of};
use std::ops::ControlFlow;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use gigasift_actions::{Deletion, Failure, InPlaceOutcome, InPlacePlan, Kind, Resized, State, Way};
use gigasift_app::{
    Command as WindowCommand, Event, Submit, WindowApp,
    change_journal::{ChangeJournal, JournalError, VolumeJournal},
    host::{Host, ScanTarget},
    start_worker,
    text::Locale,
};
use gigasift_archive::{Platform, survey};
use gigasift_core::record::Flags;
use gigasift_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use gigasift_core::tree::{NodeId, Own, Totals, Tree};
use gigasift_dupes::{Options, Source, Sums, find, verify};
use gigasift_win::act::{
    ArchivePlatform, Change, DupeSource, Step, WinPlatform, at, forget, forget_ids, freeze_clock,
    misreport, operate_in_place,
};
use gigasift_win::app_host::WinHost;
use gigasift_win::locate::{Located, Refusal, node, roots};
use gigasift_win::scanner::{
    NtfsScanner, Target, choose_scanner, choose_scanner_telling, method_for,
};
use gigasift_win::store::{Opened, Store, open};
use gigasift_win::volume::{Volume, is_elevated, list_volumes, volume_of};
use gigasift_win::walk::{WalkScanner, default_threads};
use windows_sys::Win32::Foundation::{
    ERROR_GEN_FAILURE, ERROR_HANDLE_EOF, ERROR_JOURNAL_NOT_ACTIVE, ERROR_MORE_DATA, ERROR_NOT_READY,
};
use windows_sys::Win32::Storage::FileSystem::{
    DeleteVolumeMountPointW, FILE_ATTRIBUTE_SPARSE_FILE, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_STANDARD_INFO, FILE_WRITE_ATTRIBUTES, FileAttributeTagInfo, FileBasicInfo,
    FileStandardInfo, GetFileInformationByHandleEx, SetVolumeMountPointW, WofIsExternalFile,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    CREATE_USN_JOURNAL_DATA, DELETE_USN_JOURNAL_DATA, FILE_ALLOCATED_RANGE_BUFFER,
    FILE_LAYOUT_ENTRY, FSCTL_CREATE_USN_JOURNAL, FSCTL_DELETE_USN_JOURNAL, FSCTL_DISMOUNT_VOLUME,
    FSCTL_GET_COMPRESSION, FSCTL_GET_NTFS_FILE_RECORD, FSCTL_GET_NTFS_VOLUME_DATA,
    FSCTL_GET_RETRIEVAL_POINTERS, FSCTL_QUERY_ALLOCATED_RANGES, FSCTL_QUERY_FILE_LAYOUT,
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_FILE_USN_DATA, NTFS_VOLUME_DATA_BUFFER,
    QUERY_FILE_LAYOUT_FILTER_TYPE_NONE, QUERY_FILE_LAYOUT_INCLUDE_STREAMS,
    QUERY_FILE_LAYOUT_INCLUDE_STREAMS_WITH_NO_CLUSTERS_ALLOCATED, QUERY_FILE_LAYOUT_INPUT,
    QUERY_FILE_LAYOUT_OUTPUT, QUERY_FILE_LAYOUT_RESTART, READ_FILE_USN_DATA, STREAM_LAYOUT_ENTRY,
    STREAM_LAYOUT_ENTRY_NO_CLUSTERS_ALLOCATED, STREAM_LAYOUT_ENTRY_RESIDENT,
    USN_DELETE_FLAG_DELETE, USN_DELETE_FLAG_NOTIFY, USN_JOURNAL_DATA_V0,
};

use crate::ci_disk::{done, drive, expected, only_on_hosted_runners, text, wide};
use crate::standard_user::{restricted_token, run_with_token};

#[path = "support/junction.rs"]
mod junction;
#[path = "support/scanned.rs"]
mod scanned;
#[path = "support/setup.rs"]
mod setup;
#[path = "support/view.rs"]
mod view;

use junction::{junction, turn_into_junction};
use scanned::scanned_state;
use setup::{dates, make_old, new_folder, put_back};
use view::View;

const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
/// NTFS keeps its own files in the records below this one.
const FIRST_USER_RECORD: u64 = 16;
const SYSTEM_FOLDER: &str = "System Volume Information";
/// What Windows may add to the root of a new volume.
const ADDED_BY_WINDOWS: [&str; 2] = [SYSTEM_FOLDER, "$RECYCLE.BIN"];
const STREAMS: usize = 60;
const STREAM_LEN: u64 = 5_000;
const NAMES_OF_ONE_FILE: usize = 300;
/// A file that is given a second name at this size, and then grows to the next.
const SIZE_WHEN_LINKED: u64 = 100;
const SIZE_GROWN: u64 = 1 << 20;

/// A path below the root, one name per component.
type Key = Vec<Vec<u8>>;

fn write_data(path: impl AsRef<Path>, size: u64) {
    let path = path.as_ref();
    let bytes: Vec<u8> = (0..size).map(|at| (at / 512 % 7) as u8 + b'a').collect();
    fs::write(path, bytes).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
}

fn run(program: &str, args: &[&str], path: &Path) {
    let output = Command::new(program).args(args).arg(path).output().unwrap();
    assert!(
        output.status.success(),
        "{program} {args:?} {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stdout)
    );
}

fn mklink(kind: &[&str], link: &Path, target: &Path) {
    let output = Command::new("cmd")
        .args(["/d", "/c", "mklink"])
        .args(kind)
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mklink {kind:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// One name that was created.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Item {
    folder: bool,
    link: bool,
    /// The size of the file; zero for folders and links.
    size: u64,
    /// The name the file was created with: all its names share it.
    file: Key,
}

/// The test drive and the list of everything created on it that is still there.
struct Fixture {
    root: PathBuf,
    items: BTreeMap<Key, Item>,
}

impl Fixture {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            items: BTreeMap::new(),
        }
    }

    fn key(&self, path: &Path) -> Key {
        path.strip_prefix(&self.root)
            .unwrap()
            .iter()
            .map(|name| name.as_encoded_bytes().to_vec())
            .collect()
    }

    fn path(&self, key: &Key) -> PathBuf {
        let mut path = self.root.clone();
        for name in key {
            // SAFETY: the bytes of a name that came out of `as_encoded_bytes`.
            path.push(unsafe { OsStr::from_encoded_bytes_unchecked(name) });
        }
        path
    }

    fn add(&mut self, path: &Path, folder: bool, link: bool, size: u64) {
        let key = self.key(path);
        let item = Item {
            folder,
            link,
            size,
            file: key.clone(),
        };
        assert!(self.items.insert(key, item).is_none(), "{}", path.display());
    }

    fn folder(&mut self, path: PathBuf) -> PathBuf {
        fs::create_dir(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        self.add(&path, true, false, 0);
        path
    }

    fn file(&mut self, path: PathBuf, size: u64) -> PathBuf {
        write_data(&path, size);
        self.add(&path, false, false, size);
        path
    }

    fn other_name(&mut self, original: &Path, name: PathBuf) {
        fs::hard_link(original, &name).unwrap();
        let item = self.items[&self.key(original)].clone();
        let key = self.key(&name);
        assert!(self.items.insert(key, item).is_none());
    }

    fn set_size(&mut self, path: &Path, size: u64) {
        let file = self.items[&self.key(path)].file.clone();
        for item in self.items.values_mut() {
            if item.file == file {
                item.size = size;
            }
        }
    }

    /// The names of each file and folder, by the name it was created with.
    fn files(&self) -> BTreeMap<&Key, Vec<&Key>> {
        let mut files: BTreeMap<&Key, Vec<&Key>> = BTreeMap::new();
        for (key, item) in &self.items {
            files.entry(&item.file).or_default().push(key);
        }
        files
    }
}

/// What the test put on an NTFS disk that needs a closer look.
struct Made {
    in_record: Key,
    sparse: Key,
    compressed: Option<Key>,
    for_programs: Key,
    streams: Key,
    many_names: Key,
    /// The name whose folder is not told that the file grew.
    looked_at: Key,
}

fn populate(fixture: &mut Fixture, cluster: u64) -> Made {
    let base = fixture.folder(fixture.root.join("set"));

    // 5,000 files, some with a second or third name in another folder.
    let names = fixture.folder(base.join("more names"));
    for folder in 0..50 {
        let path = fixture.folder(base.join(format!("folder {folder}")));
        for file in 0..100 {
            let number = folder * 100 + file;
            let size = match file % 5 {
                0 => 0,
                1 => 100,
                2 => 700,
                3 => 4_096,
                _ => 1_000 + number * 7,
            };
            let original = fixture.file(path.join(format!("file {number}")), size);
            if number % 40 == 3 {
                fixture.other_name(&original, names.join(format!("second {number}")));
            }
            if number % 200 == 3 {
                fixture.other_name(&original, base.join(format!("third {number}")));
            }
        }
    }

    let special = fixture.folder(base.join("special"));
    fixture.file(special.join("empty"), 0);
    let in_record = fixture.file(special.join("in its record"), 200);

    let sparse = special.join("sparse");
    File::create(&sparse).unwrap();
    fixture.add(&sparse, false, false, 0);
    run("fsutil", &["sparse", "setflag"], &sparse);
    let mut file = OpenOptions::new().write(true).open(&sparse).unwrap();
    file.seek(SeekFrom::Start(8 << 20)).unwrap();
    file.write_all(&[1; 70_000]).unwrap();
    drop(file);
    fixture.set_size(&sparse, (8 << 20) + 70_000);

    // NTFS compresses only with clusters of 4 KiB or less.
    let compressed = (cluster <= 4096).then(|| {
        let path = fixture.file(special.join("compressed"), 1 << 20);
        run("compact", &["/c"], &path);
        fixture.key(&path)
    });

    let for_programs = fixture.file(special.join("compressed for programs.exe"), 1 << 20);
    run("compact", &["/c", "/exe:lzx"], &for_programs);

    // Enough streams that the file needs extension records.
    let streams = fixture.file(special.join("streams"), 10_000);
    for number in 0..STREAMS {
        let mut name = streams.clone().into_os_string();
        name.push(format!(
            ":a stream with a rather long name, number {number}"
        ));
        write_data(name, STREAM_LEN);
    }
    let one_stream = fixture.file(special.join("one stream"), 10_000);
    let mut name = one_stream.into_os_string();
    name.push(":other");
    write_data(name, STREAM_LEN);

    let many = fixture.folder(base.join("many names"));
    let first = fixture.file(many.join("name 0"), 12_345);
    for number in 1..NAMES_OF_ONE_FILE {
        fixture.other_name(&first, many.join(format!("name {number}")));
    }

    let mut deep = fixture.folder(base.join("deep"));
    for level in 0..8 {
        // Windows drops a space at the end of a name.
        deep = fixture.folder(deep.join(format!("{level}{}", " long name".repeat(5))));
    }
    let deep = fixture.file(deep.join("at the bottom"), 5_000);
    assert!(deep.as_os_str().len() > 260);

    let surrogate = OsString::from_wide(&[0x61, 0xD800, 0x62]);
    fixture.file(special.join(surrogate), 3_000);

    let junction = special.join("junction");
    junction::junction(&junction, &base.join("folder 0"));
    fixture.add(&junction, true, true, 0);
    let file_link = special.join("file link");
    mklink(&[], &file_link, &sparse);
    fixture.add(&file_link, false, true, 0);
    let folder_link = special.join("folder link");
    mklink(&["/D"], &folder_link, &base.join("folder 1"));
    fixture.add(&folder_link, true, true, 0);

    let deleted = base.join("deleted");
    fs::create_dir(&deleted).unwrap();
    for number in 0..3_000 {
        write_data(deleted.join(format!("gone {number}")), 2_000);
    }
    fs::remove_dir_all(&deleted).unwrap();

    // Last, so that nothing opens the other name afterwards: written through one name, a file
    // grows without the folder of the other being told.
    let grown = fixture.folder(base.join("grown"));
    let written = fixture.file(grown.join("written through"), SIZE_WHEN_LINKED);
    // The first of the two paths, which carries the sizes in a folder scan.
    let looked_at = grown.join("looked at");
    fixture.other_name(&written, looked_at.clone());
    write_data(&written, SIZE_GROWN);
    fixture.set_size(&written, SIZE_GROWN);

    Made {
        in_record: fixture.key(&in_record),
        sparse: fixture.key(&sparse),
        compressed,
        for_programs: fixture.key(&for_programs),
        streams: fixture.key(&streams),
        many_names: fixture.key(&first),
        looked_at: fixture.key(&looked_at),
    }
}

/// Writes what Windows still holds in memory to the disk, which the index scan reads directly.
fn flush(root: &Path) {
    let volume = OpenOptions::new()
        .read(true)
        .write(true)
        .open(device(root))
        .unwrap();
    volume.sync_all().unwrap();
}

/// `\\.\T:`, the volume itself.
fn device(root: &Path) -> String {
    format!(r"\\.\{}", &root.to_str().unwrap()[..2])
}

/// Grows the file table into holes of three clusters, so that with clusters smaller than a
/// record some records begin in one run and end in the next.
fn fragment(fixture: &mut Fixture) {
    const FILES: usize = 30_000;
    let root = fixture.root.clone();
    let holes = fixture.folder(root.join("holes"));
    let grow = fixture.folder(root.join("grow"));
    for number in 0..FILES {
        let path = holes.join(format!("{number}"));
        if number % 2 == 0 {
            write_data(path, 1_536);
        } else {
            fixture.file(path, 1_536);
        }
    }
    flush(&root);

    let filler = root.join("filler");
    let file = File::create(&filler).unwrap();
    let free = volume_of(&root).unwrap().free;
    // Nearly all that is free, so that the table finds little room outside the holes.
    let mut margin = 2 << 20;
    while let Err(error) = file.set_len(free - margin) {
        margin *= 2;
        assert!(margin < free, "cannot fill the disk: {error}");
    }
    drop(file);

    for number in (0..FILES).step_by(2) {
        fs::remove_file(holes.join(format!("{number}"))).unwrap();
    }
    flush(&root);
    for number in 0..FILES {
        fixture.file(grow.join(format!("{number}")), 0);
    }
    fs::remove_file(filler).unwrap();
}

/// Opens a file, folder or link itself, to ask about it.
fn open_to_ask(path: impl AsRef<Path>) -> File {
    let path = path.as_ref();
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// A question to a file or volume. `Ok` with the bytes written; `more` also when the answer
/// did not fit.
fn control<I>(file: &File, code: u32, input: Option<&I>, output: &mut [u64]) -> io::Result<usize> {
    let mut written = 0;
    // SAFETY: the handle is open, `input` is readable and `output` writable for the sizes
    // passed, and both outlive this call on a handle that is not overlapped.
    let asked = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            input.map_or(ptr::null(), |input| ptr::from_ref(input).cast()),
            input.map_or(0, |input| mem::size_of_val(input) as u32),
            output.as_mut_ptr().cast(),
            mem::size_of_val(output) as u32,
            &mut written,
            ptr::null_mut(),
        )
    };
    if asked == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(written as usize)
}

fn as_bytes(buffer: &[u64]) -> &[u8] {
    // SAFETY: the same memory, and every byte of an integer is a valid `u8`.
    unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), mem::size_of_val(buffer)) }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// What NTFS says about itself.
fn ntfs_data(root: &Path) -> NTFS_VOLUME_DATA_BUFFER {
    let volume = File::open(device(root)).unwrap();
    let mut buffer = [0u64; 64];
    let written = control::<()>(&volume, FSCTL_GET_NTFS_VOLUME_DATA, None, &mut buffer).unwrap();
    assert!(written >= mem::size_of::<NTFS_VOLUME_DATA_BUFFER>());
    // SAFETY: filled by the call, aligned, and a structure of integers.
    unsafe { ptr::read(buffer.as_ptr().cast()) }
}

/// One stream of a file, as Windows lays it out.
#[derive(Debug)]
struct Stream {
    /// Empty for the content, `:name:$DATA` for a named stream, `::$ATTRIBUTE_LIST` and so on.
    name: String,
    resident: bool,
    /// The clusters it takes, in bytes.
    allocated: u64,
}

/// Every stream of every file of the volume, by record number: Windows' own account.
fn file_layout(root: &Path) -> HashMap<u64, Vec<Stream>> {
    let volume = File::open(device(root)).unwrap();
    // SAFETY: a structure of integers, for which zero means "no filter".
    let mut input: QUERY_FILE_LAYOUT_INPUT = unsafe { mem::zeroed() };
    input.FilterType = QUERY_FILE_LAYOUT_FILTER_TYPE_NONE;
    input.Flags = QUERY_FILE_LAYOUT_RESTART
        | QUERY_FILE_LAYOUT_INCLUDE_STREAMS
        | QUERY_FILE_LAYOUT_INCLUDE_STREAMS_WITH_NO_CLUSTERS_ALLOCATED;
    let mut buffer = vec![0u64; 1 << 17];
    let mut files = HashMap::new();
    loop {
        match control(&volume, FSCTL_QUERY_FILE_LAYOUT, Some(&input), &mut buffer) {
            Ok(_) => {}
            Err(error) if error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) => return files,
            Err(error) => panic!("file layout: {error}"),
        }
        input.Flags &= !QUERY_FILE_LAYOUT_RESTART;
        let bytes = as_bytes(&buffer);
        let count = u32_at(bytes, offset_of!(QUERY_FILE_LAYOUT_OUTPUT, FileEntryCount));
        let mut at = u32_at(bytes, offset_of!(QUERY_FILE_LAYOUT_OUTPUT, FirstFileOffset)) as usize;
        for _ in 0..count {
            let entry = &bytes[at..];
            let number = u64_at(entry, offset_of!(FILE_LAYOUT_ENTRY, FileReferenceNumber));
            let mut streams = Vec::new();
            let mut next = u32_at(entry, offset_of!(FILE_LAYOUT_ENTRY, FirstStreamOffset)) as usize;
            let mut stream_at = 0;
            while next != 0 {
                stream_at += next;
                let stream = &entry[stream_at..];
                let flags = u32_at(stream, offset_of!(STREAM_LAYOUT_ENTRY, Flags));
                let length = u32_at(
                    stream,
                    offset_of!(STREAM_LAYOUT_ENTRY, StreamIdentifierLength),
                ) as usize;
                let name_at = offset_of!(STREAM_LAYOUT_ENTRY, StreamIdentifier);
                let name: Vec<u16> = stream[name_at..name_at + length]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&unit| u16::from_le_bytes(unit))
                    .collect();
                let none = STREAM_LAYOUT_ENTRY_RESIDENT | STREAM_LAYOUT_ENTRY_NO_CLUSTERS_ALLOCATED;
                streams.push(Stream {
                    name: text(&name),
                    resident: flags & STREAM_LAYOUT_ENTRY_RESIDENT != 0,
                    allocated: if flags & none != 0 {
                        0
                    } else {
                        u64_at(stream, offset_of!(STREAM_LAYOUT_ENTRY, AllocationSize))
                    },
                });
                next = u32_at(stream, offset_of!(STREAM_LAYOUT_ENTRY, NextStreamOffset)) as usize;
            }
            // A file with many streams can come in more than one piece.
            files
                .entry(number & RECORD_NUMBER_MASK)
                .or_insert_with(Vec::new)
                .extend(streams);
            let step = u32_at(entry, offset_of!(FILE_LAYOUT_ENTRY, NextFileOffset)) as usize;
            at += step;
        }
    }
}

/// What a file takes as Windows answers for that file alone.
fn standard_allocation(path: &Path) -> u64 {
    let file = open_to_ask(path);
    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: the handle is open and `info` is writable for the size passed.
    done(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut info).cast(),
            mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    });
    u64::try_from(info.AllocationSize).unwrap()
}

/// The bytes of a sparse file that have clusters.
fn allocated_ranges(path: &Path, length: u64) -> u64 {
    let file = File::open(path).unwrap();
    let all = FILE_ALLOCATED_RANGE_BUFFER {
        FileOffset: 0,
        Length: length as i64,
    };
    let mut buffer = [0u64; 512];
    let written = control(&file, FSCTL_QUERY_ALLOCATED_RANGES, Some(&all), &mut buffer).unwrap();
    let size = mem::size_of::<FILE_ALLOCATED_RANGE_BUFFER>();
    let length_at = offset_of!(FILE_ALLOCATED_RANGE_BUFFER, Length);
    as_bytes(&buffer)[..written]
        .chunks_exact(size)
        .map(|range| u64_at(range, length_at))
        .sum()
}

/// The NTFS compression format of a file; zero for none.
fn compression(path: &Path) -> u16 {
    let file = File::open(path).unwrap();
    let mut buffer = [0u64; 1];
    control::<()>(&file, FSCTL_GET_COMPRESSION, None, &mut buffer).unwrap();
    buffer[0] as u16
}

/// The provider and algorithm that hold the content of a file compressed for programs.
fn external_compression(path: &Path) -> Option<(u32, u32)> {
    let mut external = 0;
    let mut provider = 0;
    // The file provider answers with the algorithm and flags.
    let mut info = [0u32; 4];
    let mut length = mem::size_of_val(&info) as u32;
    // SAFETY: the path is null-terminated and every output is writable for its size.
    let result = unsafe {
        WofIsExternalFile(
            wide(path).as_ptr(),
            &mut external,
            &mut provider,
            info.as_mut_ptr().cast(),
            &mut length,
        )
    };
    assert_eq!(result, 0, "{}", path.display());
    (external != 0).then_some((provider, info[0]))
}

/// The records of the file table that begin in one of its runs and end in the next, as the
/// runs Windows reports for it say.
fn records_across_runs(root: &Path, cluster: u64, record: u64) -> (usize, BTreeSet<u64>) {
    let table = open_to_ask(root.join("$Mft"));
    let mut start = 0i64;
    let mut runs = 0;
    let mut across = BTreeSet::new();
    let mut buffer = vec![0u64; 1 << 13];
    loop {
        let more = match control(
            &table,
            FSCTL_GET_RETRIEVAL_POINTERS,
            Some(&start),
            &mut buffer,
        ) {
            Ok(_) => false,
            Err(error) if error.raw_os_error() == Some(ERROR_MORE_DATA as i32) => true,
            Err(error) => panic!("runs of the file table: {error}"),
        };
        let bytes = as_bytes(&buffer);
        // ExtentCount, padding, StartingVcn, then pairs of NextVcn and Lcn.
        let count = u32_at(bytes, 0) as usize;
        for extent in 0..count {
            let end = u64_at(bytes, 16 + 16 * extent);
            start = end as i64;
            runs += 1;
            let boundary = end * cluster;
            // The end of the last run cuts no record.
            if !boundary.is_multiple_of(record) && (more || extent + 1 < count) {
                across.insert(boundary / record);
            }
        }
        if !more {
            return (runs, across);
        }
    }
}

/// Every entry below the root, leaving out what `skip` names together with all it holds.
fn entries(tree: &Tree, skip: impl Fn(NodeId) -> bool) -> BTreeMap<Key, NodeId> {
    let mut found = BTreeMap::new();
    let mut pending: Vec<(NodeId, Key)> = vec![(tree.root(), Vec::new())];
    while let Some((folder, path)) = pending.pop() {
        for child in tree.children(folder) {
            if skip(child) {
                continue;
            }
            let mut key = path.clone();
            key.push(tree.name(child).to_vec());
            pending.push((child, key.clone()));
            assert!(
                found.insert(key.clone(), child).is_none(),
                "listed twice: {}",
                shown(&key)
            );
        }
    }
    found
}

fn shown(key: &Key) -> String {
    let names: Vec<_> = key
        .iter()
        .map(|name| String::from_utf8_lossy(name))
        .collect();
    names.join("\\")
}

/// The entries of the fixture in a tree, checked against what was created: the same paths,
/// kinds and links, the same names for each file, and the size of each on one of them.
fn check_tree(fixture: &Fixture, tree: &Tree, what: &str) -> BTreeMap<Key, NodeId> {
    let found = entries(tree, |id| {
        tree.parent(id) == Some(tree.root())
            && !fixture.items.contains_key(&vec![tree.name(id).to_vec()])
    });
    let mut differences = Vec::new();
    for key in fixture.items.keys().filter(|key| !found.contains_key(*key)) {
        differences.push(format!("{}: missing", shown(key)));
    }
    for key in found.keys().filter(|key| !fixture.items.contains_key(*key)) {
        differences.push(format!("{}: never created", shown(key)));
    }
    for (file, names) in fixture.files() {
        let item = &fixture.items[file];
        let nodes: Vec<NodeId> = names
            .iter()
            .filter_map(|&name| found.get(name).copied())
            .collect();
        if nodes.len() != names.len() {
            continue;
        }
        for (&name, &id) in names.iter().zip(&nodes) {
            let flags = tree.flags(id);
            if flags.contains(Flags::DIRECTORY) != item.folder
                || flags.contains(Flags::LINK) != item.link
            {
                differences.push(format!("{}: kind {flags:?}", shown(name)));
            }
            if item.link && tree.children(id).next().is_some() {
                differences.push(format!("{}: a link was followed", shown(name)));
            }
        }
        let mut same = tree.nodes_of(tree.file_id(nodes[0]));
        let mut all = nodes.clone();
        same.sort_unstable_by_key(|id| id.0);
        all.sort_unstable_by_key(|id| id.0);
        if same != all {
            differences.push(format!("{}: its names are not one file", shown(file)));
        }
        let (extra, carriers): (Vec<NodeId>, Vec<NodeId>) = nodes
            .iter()
            .partition(|&&id| tree.flags(id).contains(Flags::EXTRA_NAME));
        let sizes: Vec<u64> = carriers.iter().map(|&id| tree.own(id).logical).collect();
        if sizes != [item.size] {
            differences.push(format!(
                "{}: sizes {sizes:?} where {} was written",
                shown(file),
                item.size
            ));
        }
        if extra
            .iter()
            .any(|&id| tree.own(id).logical != 0 || tree.own(id).allocated != 0)
        {
            differences.push(format!("{}: a further name weighs something", shown(file)));
        }
    }
    report(what, differences);
    found
}

/// The size that the folder of `path` has for it.
fn listed_size(path: &Path) -> u64 {
    fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| Some(entry.file_name().as_os_str()) == path.file_name())
        .unwrap()
        .metadata()
        .unwrap()
        .len()
}

fn report(what: &str, mut differences: Vec<String>) {
    let count = differences.len();
    differences.truncate(40);
    assert!(
        count == 0,
        "{what}: {count} differences:\n{}",
        differences.join("\n")
    );
}

fn allocated(tree: &Tree, found: &BTreeMap<Key, NodeId>, names: &[&Key]) -> u64 {
    names
        .iter()
        .map(|&name| tree.own(found[name]).allocated)
        .sum()
}

fn walk(root: &Path, volume: &Volume) -> ScanOutcome {
    WalkScanner {
        root: root.to_path_buf(),
        threads: default_threads(volume),
    }
    .scan(&Progress::default())
    .unwrap()
}

/// Not even an administrator may list the folder where Windows keeps restore points.
fn system_folder_closed(root: &Path) -> bool {
    fs::read_dir(root.join(SYSTEM_FOLDER))
        .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
}

/// Nothing but what was created and what Windows adds.
fn check_root(fixture: &Fixture, tree: &Tree, of_file_system: impl Fn(NodeId) -> bool) {
    for id in tree.children(tree.root()) {
        let name = tree.name(id);
        let known = fixture.items.contains_key(&vec![name.to_vec()])
            || ADDED_BY_WINDOWS
                .iter()
                .any(|added| added.as_bytes() == name)
            || of_file_system(id);
        assert!(known, "unexpected: {}", String::from_utf8_lossy(name));
    }
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn index_and_walk_agree_on_ntfs() {
    let (root, volume) = drive();
    assert_eq!(volume.file_system, "NTFS");
    let data = ntfs_data(&root);
    let cluster = u64::from(data.BytesPerCluster);
    let record = u64::from(data.BytesPerFileRecordSegment);
    println!("cluster {cluster}, record {record}");

    let mut fixture = Fixture::new(&root);
    if cluster < record {
        fragment(&mut fixture);
    }
    let made = populate(&mut fixture, cluster);

    // The total is compared with the clusters in use, which must hold still meanwhile.
    let (index, data) = (0..5)
        .find_map(|_| {
            flush(&root);
            let before = ntfs_data(&root);
            let index = NtfsScanner::new(&volume)
                .scan(&Progress::default())
                .unwrap();
            let after = ntfs_data(&root);
            (before.FreeClusters == after.FreeClusters).then_some((index, after))
        })
        .expect("something keeps writing to the test disk");
    // Before anything asks about single files, which tells their folders what they missed.
    // NTFS tells only the folder of the name a file was written through: a listing, which asks
    // about no file, must still show the other at its old size, or the folder scan would have
    // nothing to correct here.
    assert_eq!(
        listed_size(&fixture.path(&made.looked_at)),
        SIZE_WHEN_LINKED,
        "the other name's folder was told"
    );
    let walk = walk(&root, &volume);

    assert_eq!(index.method, Method::FileIndex);
    assert_eq!(walk.method, Method::Walk);
    assert_eq!(index.meta.volume_id, walk.meta.volume_id);
    assert_eq!(index.unreadable, 0);
    assert!(index.tree.orphans().is_none(), "entries without a parent");
    let closed = system_folder_closed(&root);
    assert_eq!(walk.unreadable, u64::from(closed), "unreadable by the walk");

    // All that is in use belongs to some entry; what NTFS only keeps aside is not in use.
    let total = index.tree.totals(index.tree.root()).allocated;
    let in_use = (data.TotalClusters - data.FreeClusters) as u64 * cluster;
    println!("index total {total}, in use {in_use}");
    assert_eq!(total, in_use, "index total against clusters in use");

    // The files of NTFS itself show only in the index.
    let of_ntfs = |id: NodeId| index.tree.file_id(id) & RECORD_NUMBER_MASK < FIRST_USER_RECORD;
    check_root(&fixture, &index.tree, of_ntfs);
    check_root(&fixture, &walk.tree, |_| false);

    let indexed = check_tree(&fixture, &index.tree, "index");

    // The folder scan sees that the names disagree and asks the file, although the name that
    // carries the sizes is the one listed with the old size.
    let walked = check_tree(&fixture, &walk.tree, "folders");
    assert!(
        !walk
            .tree
            .flags(walked[&made.looked_at])
            .contains(Flags::EXTRA_NAME)
    );

    // Groups found in one of the trees are compared with the other: the walk makes up the ids of
    // folders, from here upwards.
    let lasting = |id| id < 0xFFFF_FFFF_0000_0000;
    let mut by_index = Sums::new(&index.tree, lasting);
    let mut by_walk = Sums::new(&walk.tree, lasting);
    let mut differences = Vec::new();
    for (key, &node) in &indexed {
        if by_index.of(node) != by_walk.of(walked[key]) {
            let told = |tree: &Tree, node| (tree.file_id(node), tree.flags(node), tree.own(node));
            let (index, walk) = (told(&index.tree, node), told(&walk.tree, walked[key]));
            differences.push(format!("{}: {index:?}, {walk:?}", shown(key)));
        }
    }
    report("what a search sees", differences);

    // The space each takes, against what Windows says. The index counts every stream that
    // has clusters; a listing only the content, or its size rounded up to 8 bytes while it
    // fits in the record.
    let layout = file_layout(&root);
    let streams = |key: &Key| {
        let number = index.tree.file_id(indexed[key]) & RECORD_NUMBER_MASK;
        layout
            .get(&number)
            .unwrap_or_else(|| panic!("{}: Windows lays out no such file", shown(key)))
    };
    for key in [
        &made.in_record,
        &made.sparse,
        &made.for_programs,
        &made.streams,
        &made.many_names,
    ]
    .into_iter()
    .chain(&made.compressed)
    {
        let mut of_file: Vec<_> = streams(key).iter().take(4).collect();
        of_file.extend(streams(key).iter().filter(|s| s.name.contains("LIST")));
        println!("{}: {of_file:?}", shown(key));
    }

    let mut differences = Vec::new();
    for (file, names) in fixture.files() {
        let item = &fixture.items[file];
        let by_windows: u64 = streams(file).iter().map(|stream| stream.allocated).sum();
        let by_index = allocated(&index.tree, &indexed, &names);
        if by_index != by_windows {
            differences.push(format!(
                "{}: takes {by_index} in the index, {by_windows} according to Windows: {:?}",
                shown(file),
                streams(file)
            ));
        }
        let by_walk = allocated(&walk.tree, &walked, &names);
        let listed = if item.folder {
            // A listing does not say what the index of a folder takes.
            0
        } else {
            standard_allocation(&fixture.path(file))
        };
        if by_walk != listed {
            differences.push(format!(
                "{}: takes {by_walk} in the folders, {listed} according to Windows",
                shown(file)
            ));
        }
    }
    report("allocated", differences);

    // What Windows added is listed by both alike.
    let added = |tree: &Tree| -> BTreeSet<(Key, bool)> {
        entries(tree, |id| {
            let parent = tree.parent(id).unwrap();
            let inside_closed = closed
                && tree.parent(parent) == Some(tree.root())
                && tree.name(parent) == SYSTEM_FOLDER.as_bytes();
            let top = parent == tree.root()
                && !ADDED_BY_WINDOWS
                    .iter()
                    .any(|added| added.as_bytes() == tree.name(id));
            inside_closed || top
        })
        .into_iter()
        .map(|(key, id)| (key, tree.flags(id).contains(Flags::DIRECTORY)))
        .collect()
    };
    assert_eq!(added(&index.tree), added(&walk.tree));

    // Every special file is what it was meant to be.
    let content = |key: &Key| streams(key).iter().find(|s| s.name.is_empty()).unwrap();
    assert!(content(&made.in_record).resident);
    let sparse = fixture.path(&made.sparse);
    let attributes =
        std::os::windows::fs::MetadataExt::file_attributes(&fs::metadata(&sparse).unwrap());
    assert_ne!(attributes & FILE_ATTRIBUTE_SPARSE_FILE, 0);
    let ranges = allocated_ranges(&sparse, fixture.items[&made.sparse].size);
    assert!((70_000..1 << 20).contains(&ranges), "{ranges}");
    if let Some(compressed) = &made.compressed {
        assert_ne!(compression(&fixture.path(compressed)), 0);
        assert_eq!(external_compression(&fixture.path(compressed)), None);
    }
    let for_programs = fixture.path(&made.for_programs);
    assert_eq!(compression(&for_programs), 0);
    // The file provider, with LZX.
    assert_eq!(external_compression(&for_programs), Some((2, 1)));
    let named: Vec<_> = streams(&made.streams)
        .iter()
        .filter(|s| s.name.ends_with(":$DATA"))
        .collect();
    assert_eq!(named.len(), STREAMS);
    assert!(
        named
            .iter()
            .all(|s| s.allocated == STREAM_LEN.next_multiple_of(cluster)),
        "{named:?}"
    );
    for key in [&made.streams, &made.many_names] {
        let list = streams(key)
            .iter()
            .find(|s| s.name.contains("$ATTRIBUTE_LIST"));
        assert!(
            list.is_some_and(|list| !list.resident && list.allocated > 0),
            "{}: {list:?}",
            shown(key)
        );
    }

    if cluster < record {
        let (runs, across) = records_across_runs(&root, cluster, record);
        let of_fixture = indexed
            .values()
            .map(|&id| index.tree.file_id(id) & RECORD_NUMBER_MASK)
            .filter(|number| across.contains(number))
            .collect::<BTreeSet<_>>()
            .len();
        println!(
            "file table: {runs} runs, {} records across two, {of_fixture} of them of the fixture",
            across.len()
        );
        assert!(of_fixture > 0, "no record of the fixture is split");
    }
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn exfat_and_refs_use_walk() {
    let (root, volume) = drive();
    assert!(
        ["exFAT", "ReFS"].contains(&volume.file_system.as_str()),
        "{}",
        volume.file_system
    );

    let mut fixture = Fixture::new(&root);
    let base = fixture.folder(root.join("set"));
    for folder in 0..10 {
        let path = fixture.folder(base.join(format!("folder {folder}")));
        for file in 0..100 {
            fixture.file(path.join(format!("file {file}")), file * 100);
        }
    }
    let mut deep = fixture.folder(base.join("deep"));
    for level in 0..8 {
        deep = fixture.folder(deep.join(format!("{level}{}", " long name".repeat(5))));
    }
    fixture.file(deep.join("at the bottom"), 5_000);
    fixture.file(base.join(OsString::from_wide(&[0x61, 0xD800, 0x62])), 3_000);
    fixture.file(base.join("large"), 3 << 20);
    if volume.file_system == "ReFS" {
        let original = fixture.file(base.join("two names"), 100_000);
        fixture.other_name(&original, base.join("the second name"));
    }

    let target = Target::Volume(volume.clone());
    assert_eq!(method_for(&target, true), Method::Walk);
    let outcome = choose_scanner(&target).scan(&Progress::default()).unwrap();
    let tree = &outcome.tree;

    assert_eq!(outcome.method, Method::Walk);
    assert_eq!(outcome.unreadable, u64::from(system_folder_closed(&root)));
    check_root(&fixture, tree, |_| false);
    let found = check_tree(&fixture, tree, "folders");

    let mut differences = Vec::new();
    for (file, names) in fixture.files() {
        if fixture.items[file].folder {
            continue;
        }
        let by_walk = allocated(tree, &found, &names);
        let by_windows = standard_allocation(&fixture.path(file));
        if by_walk != by_windows {
            differences.push(format!(
                "{}: takes {by_walk} in the folders, {by_windows} according to Windows",
                shown(file)
            ));
        }
    }
    report("allocated", differences);
}

fn window_event(app: &mut WindowApp, wake: &Receiver<()>, matches: impl Fn(&Event) -> bool) {
    loop {
        while let Some(message) = app.try_event() {
            assert!(
                !matches!(message.event, Event::Failed { .. } | Event::Stopped),
                "{:?}",
                message.event
            );
            if matches(&message.event) {
                return;
            }
        }
        wake.recv_timeout(Duration::from_secs(30))
            .expect("window worker did not answer");
    }
}

struct WindowWorker {
    app: Option<WindowApp>,
    wake: Receiver<()>,
}

impl Drop for WindowWorker {
    fn drop(&mut self) {
        drop(self.app.take());
        // The worker owns the sender and can finish a pending save before stopping.
        loop {
            match self.wake.recv_timeout(Duration::from_secs(30)) {
                Ok(()) => {}
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    window_cleanup(Err(io::Error::other("window worker did not stop")));
                    return;
                }
            }
        }
    }
}

fn open_window_volume(root: &Path, store: Option<Store>, method: Method) -> WindowWorker {
    let (wake, events) = mpsc::channel();
    let app = start_worker(
        Box::new(WinHost::with_store(store)),
        Locale::En,
        Box::new(move || {
            let _ = wake.send(());
        }),
    )
    .unwrap();
    let mut worker = WindowWorker {
        app: Some(app),
        wake: events,
    };
    let app = worker.app.as_mut().unwrap();
    assert_eq!(app.submit(WindowCommand::ListVolumes), Submit::Accepted);
    window_event(app, &worker.wake, |event| {
        matches!(event, Event::Volumes { .. })
    });
    let view = app.view();
    assert_eq!(view.elevated, is_elevated());
    let root = gigasift_win::display::disk(root);
    let key = view
        .volumes
        .volumes
        .iter()
        .find(|volume| volume.root == root)
        .unwrap()
        .key;
    assert_eq!(
        app.submit(WindowCommand::Open(ScanTarget::Volume { key })),
        Submit::Accepted
    );
    window_event(app, &worker.wake, |event| matches!(event, Event::Ready(_)));
    assert_eq!(app.view().scan.unwrap().method, method);
    worker
}

fn window_sample(
    app: &mut WindowApp,
    wake: &Receiver<()>,
    name: &str,
) -> (u64, Vec<(String, u64)>) {
    let sample = |app: &WindowApp| {
        let page = app.view().page.unwrap();
        page.rows
            .into_iter()
            .find(|row| row.depth == 0 && row.cells.name == name)
            .unwrap()
    };
    let folder = sample(app);
    if !folder.open {
        assert_eq!(
            app.submit(WindowCommand::SetOpen {
                row: folder.key,
                open: true
            }),
            Submit::Accepted
        );
        window_event(app, wake, |event| matches!(event, Event::Page { .. }));
    }
    let folder = sample(app);
    assert!(folder.open);
    let page = app.view().page.unwrap();
    let mut files: Vec<_> = page
        .rows
        .into_iter()
        .skip_while(|row| row.key != folder.key)
        .skip(1)
        .take_while(|row| row.depth == 1)
        .map(|row| (row.cells.name, row.allocated))
        .collect();
    files.sort_unstable();
    assert_eq!(
        folder.allocated,
        files.iter().map(|(_, bytes)| bytes).sum::<u64>()
    );
    (folder.allocated, files)
}

fn check_window_refresh(root: &Path, sample: &Path, store: Store, method: Method) {
    let sample_name = sample.file_name().unwrap().to_str().unwrap();
    write_data(sample.join("first.bin"), 8192);
    write_data(sample.join("second.bin"), 16384);
    if method == Method::FileIndex {
        flush(root);
    }
    let mut worker = open_window_volume(
        root,
        Some(Store {
            dir: store.dir.clone(),
        }),
        method,
    );
    let app = worker.app.as_mut().unwrap();
    let wake = &worker.wake;
    if method == Method::FileIndex {
        window_event(app, wake, |event| {
            let Event::SaveFinished { warning, saved_at } = event else {
                return false;
            };
            assert!(warning.is_none() && saved_at.is_some(), "{event:?}");
            true
        });
        let (_, meta) = store.load(volume_of(root).unwrap().volume_id).unwrap();
        assert!(!meta.cursor.is_empty());
    }
    let (_, before) = window_sample(app, wake, sample_name);
    assert_eq!(
        before
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["first.bin", "second.bin"]
    );

    write_data(sample.join("third.bin"), 32768);
    if method == Method::FileIndex {
        flush(root);
    }
    assert_eq!(app.submit(WindowCommand::Refresh), Submit::Accepted);
    window_event(app, wake, |event| matches!(event, Event::Ready(_)));
    assert_eq!(app.view().scan.unwrap().method, method);
    if method == Method::FileIndex {
        assert_eq!(app.view().scan.unwrap().full_scan_reason, None);
    }
    let refreshed = window_sample(app, wake, sample_name);
    assert_eq!(
        refreshed
            .1
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["first.bin", "second.bin", "third.bin"]
    );
    drop(worker);
    let mut full = open_window_volume(root, None, method);
    assert_eq!(
        refreshed,
        window_sample(full.app.as_mut().unwrap(), &full.wake, sample_name)
    );
}

fn window_cleanup(result: io::Result<()>) {
    if let Err(error) = result {
        if thread::panicking() {
            eprintln!("window test cleanup: {error}");
        } else {
            panic!("window test cleanup: {error}");
        }
    }
}

struct WindowTestFolder(PathBuf);

impl Drop for WindowTestFolder {
    fn drop(&mut self) {
        window_cleanup(match fs::remove_dir_all(&self.0) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        });
    }
}

struct WindowJournal;

impl Drop for WindowJournal {
    fn drop(&mut self) {
        window_cleanup(remove_journal());
    }
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn window_host_refresh_matches_a_full_scan() {
    let (root, volume) = drive();
    let store_root = root.join("window-store");
    let store = || Store {
        dir: store_root.join("scans"),
    };
    let unprivileged = root.join("window-no-admin");
    let restricted = env::args().any(|argument| argument == AS_STANDARD_USER);
    if restricted {
        assert!(!is_elevated());
        check_window_refresh(&root, &unprivileged, store(), Method::Walk);
        std::process::exit(PASSED as i32);
    }
    assert!(is_elevated());
    assert!(!store_root.try_exists().unwrap() && !unprivileged.try_exists().unwrap());
    let (method, _journal_guard) = match volume.file_system.as_str() {
        "NTFS" => match query_journal() {
            Ok(_) => (Method::FileIndex, None),
            Err(error) if error.raw_os_error() == Some(ERROR_JOURNAL_NOT_ACTIVE as i32) => {
                create_journal();
                (Method::FileIndex, Some(WindowJournal))
            }
            Err(error) => panic!("could not query the journal: {error}"),
        },
        "exFAT" | "ReFS" => (Method::Walk, None),
        _ => panic!("unexpected file system"),
    };
    // The parent owns cleanup for both processes, including when the child exits early.
    let _store_guard = WindowTestFolder(store_root.clone());
    let _restricted_guard = WindowTestFolder(unprivileged.clone());
    // Leave room under the journal refresh limit for the sample and store writes.
    let padding = tempfile::tempdir_in(&root).unwrap();
    if method == Method::FileIndex {
        for index in 0..256 {
            File::create_new(padding.path().join(format!("entry-{index:03}"))).unwrap();
        }
    }
    let sample = tempfile::tempdir_in(&root).unwrap();
    check_window_refresh(&root, sample.path(), store(), method);
    if method == Method::Walk {
        assert!(!store_root.try_exists().unwrap());
        return;
    }
    fs::remove_dir_all(&store_root).unwrap();
    new_folder(&unprivileged);
    assert!(
        Command::new("icacls")
            .arg(&unprivileged)
            .args(["/grant", "*S-1-5-11:(OI)(CI)M"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let code = run_with_token(
        &restricted_token(),
        &format!(
            "--exact window_host_refresh_matches_a_full_scan --ignored --nocapture --skip {AS_STANDARD_USER}"
        ),
        Duration::from_secs(60),
    );
    assert_eq!(
        code, PASSED,
        "the window run without administrator rights failed"
    );
    assert!(!store_root.try_exists().unwrap());
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn the_change_journal_only_grows() {
    let (root, volume) = drive();
    assert_eq!(volume.file_system, "NTFS");
    let mut host = WinHost::with_store(None);
    host.volumes();
    let letter = root.to_str().unwrap()[..2].to_owned();
    let mut shown = || {
        let mut journals = host.change_journals().into_iter();
        journals.find(|of| of.root.starts_with(&letter)).unwrap()
    };
    if env::args().any(|argument| argument == AS_STANDARD_USER) {
        assert!(!is_elevated());
        let shown = shown();
        assert_eq!(shown.journal, Err(JournalError::Denied));
        let forged = VolumeJournal {
            journal: Ok(ChangeJournal { id: 1, limit: 1 }),
            ..shown
        };
        let asked = forged.enlarge(64 << 20).unwrap();
        assert_eq!(host.enlarge_journal(&asked), Err(JournalError::Denied));
        std::process::exit(PASSED as i32);
    }

    if query_journal().is_ok() {
        delete_journal();
    }
    assert_eq!(shown().journal, Err(JournalError::Absent));
    assert!(shown().sizes().is_empty());

    create_journal();
    let _journal = WindowJournal;
    let id = journal().UsnJournalID;
    let before = shown();
    let limit = 64 << 20;
    assert_eq!(before.journal, Ok(ChangeJournal { id, limit }));
    assert_eq!(before.sizes()[0], 128 << 20);

    let store_root = root.join("journal-store");
    let _store_guard = WindowTestFolder(store_root.clone());
    let store = || {
        Some(Store {
            dir: store_root.join("scans"),
        })
    };
    let mut worker = open_window_volume(&root, store(), Method::FileIndex);
    window_event(worker.app.as_mut().unwrap(), &worker.wake, |event| {
        matches!(event, Event::SaveFinished { warning: None, .. })
    });
    drop(worker);

    // What was shown is not what is there, or is smaller than it.
    let forged = VolumeJournal {
        journal: Ok(ChangeJournal {
            id,
            limit: 32 << 20,
        }),
        ..before.clone()
    };
    let refused = forged.enlarge(64 << 20).unwrap();
    assert_eq!(host.enlarge_journal(&refused), Err(JournalError::Changed));
    assert_eq!(journal().MaximumSize, limit);

    let asked = before.enlarge(128 << 20).unwrap();
    let limit = 128 << 20;
    assert_eq!(
        host.enlarge_journal(&asked),
        Ok(ChangeJournal { id, limit })
    );
    let now = journal();
    assert_eq!((now.UsnJournalID, now.MaximumSize), (id, limit));
    assert_eq!(host.enlarge_journal(&asked), Err(JournalError::Changed));
    assert_eq!(journal().MaximumSize, limit);

    // The saved scan is brought up to date, not made again.
    write_data(root.join("after-enlarging.bin"), 8192);
    flush(&root);
    let worker = open_window_volume(&root, store(), Method::FileIndex);
    let scan = worker.app.as_ref().unwrap().view().scan.unwrap();
    assert_eq!(scan.full_scan_reason, None);
    drop(worker);
    fs::remove_file(root.join("after-enlarging.bin")).unwrap();

    let code = run_with_token(
        &restricted_token(),
        &format!(
            "--exact the_change_journal_only_grows --ignored --nocapture --skip {AS_STANDARD_USER}"
        ),
        Duration::from_secs(60),
    );
    assert_eq!(code, PASSED, "the run without administrator rights failed");
}

/// A drive letter or a share that stands for a folder of the test disk, until this is dropped.
struct Alias {
    program: &'static str,
    remove: Vec<String>,
}

impl Alias {
    fn new<const N: usize>(program: &'static str, add: &[&str], remove: [&str; N]) -> Self {
        drive();
        let status = Command::new(program).args(add).status().unwrap();
        assert!(status.success(), "{program} {add:?}: {status}");
        Self {
            program,
            remove: remove.map(String::from).to_vec(),
        }
    }
}

impl Drop for Alias {
    fn drop(&mut self) {
        let arguments = self.remove.iter().filter(|argument| !argument.is_empty());
        let _ = Command::new(self.program).args(arguments).status();
    }
}

fn free_drive() -> String {
    ('H'..='R')
        .map(|letter| format!("{letter}:"))
        .find(|drive| !Path::new(&format!("{drive}\\")).exists())
        .expect("no free drive letter")
}

/// The volume at `root` scanned folder by folder, as on any file system but NTFS and by
/// anyone who is not an administrator. Fails unless the file made for the test is found.
fn walk_volume_at(root: &str, path: &[&str]) -> Result<(), ScanError> {
    // Listed for a drive, as the program has it; asked for a folder or a share, which are not.
    let listed = list_volumes()
        .into_iter()
        .find(|volume| volume.root.eq_ignore_ascii_case(root));
    let mut volume = match listed {
        Some(volume) => volume,
        None => volume_of(Path::new(root))?,
    };
    assert!(volume.root.eq_ignore_ascii_case(root), "{}", volume.root);
    volume.file_system = "walked".to_string();
    let outcome = choose_scanner(&Target::Volume(volume)).scan(&Progress::default())?;
    assert_eq!(outcome.method, Method::Walk);
    let tree = &outcome.tree;
    let found = path.iter().try_fold(tree.root(), |parent, name| {
        tree.children(parent)
            .find(|&id| tree.name(id) == name.as_bytes())
    });
    assert!(found.is_some(), "{root}: {path:?} is not there");
    Ok(())
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn a_volume_is_walked_however_it_is_reached_but_not_once_gone() {
    let (root, volume) = drive();
    let folder = root.join("reached");
    fs::create_dir_all(folder.join("inside")).unwrap();
    write_data(folder.join(r"inside\file"), 100);
    let from_root = ["reached", "inside", "file"];
    let from_folder = ["inside", "file"];
    walk_volume_at(&volume.root, &from_root).unwrap();

    let temporary = tempfile::TempDir::new().unwrap();
    let mounted = Mounted::new(temporary.path());
    walk_volume_at(&mounted.0, &from_root).unwrap();

    let substituted = free_drive();
    let _substituted = Alias::new(
        "subst",
        &[&substituted, folder.to_str().unwrap()],
        [&substituted, "/d", ""],
    );
    walk_volume_at(&format!("{substituted}\\"), &from_folder).unwrap();

    let name = "gigasift-walked";
    let _share = Alias::new(
        "net",
        &["share", &format!("{name}={}", folder.display())],
        ["share", name, "/delete", "/y"],
    );
    let share = format!(r"\\localhost\{name}");
    walk_volume_at(&format!("{share}\\"), &from_folder).unwrap();
    let mapped = free_drive();
    let _mapped = Alias::new(
        "net",
        &["use", &mapped, &share, "/persistent:no"],
        ["use", &mapped, "/delete", "/y"],
    );
    walk_volume_at(&format!("{mapped}\\"), &from_folder).unwrap();

    // Listed while it was there, scanned once it is not.
    let mut listed = volume_of(Path::new(&mounted.0)).unwrap();
    listed.file_system = "walked".to_string();
    drop(mounted);
    let scan = choose_scanner(&Target::Volume(listed)).scan(&Progress::default());
    let scan = scan.map(|outcome| outcome.tree.len());
    assert!(matches!(scan, Err(ScanError::NotFound)), "{scan:?}");
}

/// Says that the scan has ended when dropped, also if it ended in a panic.
struct Ended<'a>(&'a AtomicBool);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Scans until the first entries are counted. Returns why the index was given up, if told.
fn scan_until_listing(
    build: impl FnOnce(Box<dyn Fn(&ScanError) + Send + Sync>) -> Box<dyn Scanner>,
) -> Option<String> {
    let reason = Arc::new(Mutex::new(None));
    let told = Arc::clone(&reason);
    let scanner = build(Box::new(move |error: &ScanError| {
        *told.lock().unwrap() = Some(error.to_string());
    }));
    let progress = Progress::default();
    let ended = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            // The index counts nothing before it is open, so what is counted is listed.
            while progress.items() == 0 && !ended.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
            progress.cancel();
        });
        let _ended = Ended(&ended);
        scanner.scan(&progress)
    });
    assert!(progress.items() > 0, "no folder was listed: {result:?}");
    match result {
        Err(ScanError::Cancelled) => {}
        Ok(outcome) => assert_eq!(outcome.method, Method::Walk),
        Err(error) => panic!("{error}"),
    }
    reason.lock().unwrap().clone()
}

/// Marks the run of this program that has the restricted token.
const AS_STANDARD_USER: &str = "as-standard-user";
/// What that run exits with once all it checks holds.
const PASSED: u32 = 42;

/// The runner has no standard user, so the test runs itself again in a process with the token
/// an administrator has without elevation: no rights of the administrators.
///
/// It scans the system drive, and only reads it: a new virtual disk lets everyone read its
/// volume, so no standard user would be refused there. Listing that whole drive takes many
/// minutes, so each scan is cancelled as soon as the folders have given their first entries.
#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn standard_user_falls_back_to_walk() {
    let system = env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let volume = volume_of(Path::new(&format!("{system}\\"))).unwrap();
    assert_eq!(volume.file_system, "NTFS");

    // `--skip` with a name no test has only carries the mark.
    if !env::args().any(|argument| argument == AS_STANDARD_USER) {
        // Only where the other tests run: this is not a test for anyone's own PC.
        drive();
        let code = run_with_token(
            &restricted_token(),
            &format!(
                "--exact standard_user_falls_back_to_walk --ignored --nocapture \
                 --skip {AS_STANDARD_USER}"
            ),
            Duration::from_secs(300),
        );
        assert_eq!(code, PASSED, "the run without administrator rights failed");
        return;
    }

    // It only reads, but the same holds.
    only_on_hosted_runners();
    assert!(!is_elevated(), "the restricted token counts as elevated");
    let refused = File::open(format!(r"\\.\{system}"))
        .map(drop)
        .map_err(|error| error.kind());
    assert_eq!(refused, Err(io::ErrorKind::PermissionDenied));

    // The choice the program makes: straight to the folders, with nothing to give up.
    let target = Target::Volume(volume.clone());
    assert_eq!(method_for(&target, is_elevated()), Method::Walk);
    let reason = scan_until_listing(|tell| choose_scanner_telling(&target, tell));
    assert_eq!(reason, None, "the index was tried");

    // And if the index is tried all the same, the refusal leads to the folders.
    let reason = scan_until_listing(|tell| Box::new(NtfsScanner::new(&volume).on_fallback(tell)));
    assert_eq!(reason, Some(ScanError::AccessDenied.to_string()));
    println!("both scans without administrator rights listed folders");
    std::process::exit(PASSED as i32);
}

/// The volume by its own name, not by its letter, for what changes the volume itself. Only for
/// the disk that `drive` has checked.
fn made_volume() -> File {
    drive();
    let name = expected("GIGASIFT_TEST_VOLUME");
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(name.trim_end_matches('\\'))
        .unwrap()
}

/// A new volume may have no change journal. The program never makes one.
fn create_journal() {
    let input = CREATE_USN_JOURNAL_DATA {
        MaximumSize: 64 << 20,
        AllocationDelta: 8 << 20,
    };
    control(
        &made_volume(),
        FSCTL_CREATE_USN_JOURNAL,
        Some(&input),
        &mut [0u64; 1],
    )
    .unwrap();
}

fn journal() -> USN_JOURNAL_DATA_V0 {
    query_journal().unwrap()
}

fn query_journal() -> io::Result<USN_JOURNAL_DATA_V0> {
    let mut buffer = [0u64; 16];
    let written = control::<()>(&made_volume(), FSCTL_QUERY_USN_JOURNAL, None, &mut buffer)?;
    assert!(written >= mem::size_of::<USN_JOURNAL_DATA_V0>());
    // SAFETY: filled by the call, aligned, and a structure of integers.
    Ok(unsafe { ptr::read(buffer.as_ptr().cast()) })
}

/// Returns once the journal is gone.
fn delete_journal() {
    remove_journal().unwrap();
}

fn remove_journal() -> io::Result<()> {
    let input = DELETE_USN_JOURNAL_DATA {
        UsnJournalID: query_journal()?.UsnJournalID,
        DeleteFlags: USN_DELETE_FLAG_DELETE | USN_DELETE_FLAG_NOTIFY,
    };
    control(
        &made_volume(),
        FSCTL_DELETE_USN_JOURNAL,
        Some(&input),
        &mut [0u64; 1],
    )
    .map(|_| ())
}

/// What the test has on the disk while it keeps changing it. Every method does to the disk
/// what it does to the list.
struct Model {
    root: PathBuf,
    /// Whether the name is a folder, and which file it is a name of.
    names: BTreeMap<Key, (bool, usize)>,
    /// The size of each file, by its number here.
    sizes: Vec<u64>,
    changes: usize,
}

impl Model {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            names: BTreeMap::new(),
            sizes: Vec::new(),
            changes: 0,
        }
    }

    fn key(&self, path: &Path) -> Key {
        Fixture::new(&self.root).key(path)
    }

    fn add(&mut self, path: &Path, folder: bool, size: u64) {
        let key = self.key(path);
        let file = self.sizes.len();
        self.sizes.push(size);
        assert!(self.names.insert(key, (folder, file)).is_none());
        self.changes += 1;
    }

    fn folder(&mut self, path: PathBuf) -> PathBuf {
        fs::create_dir(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        self.add(&path, true, 0);
        path
    }

    fn file(&mut self, path: PathBuf, size: u64) -> PathBuf {
        write_data(&path, size);
        self.add(&path, false, size);
        path
    }

    /// Takes note of the size a file was given.
    fn set_size(&mut self, path: &Path, size: u64) {
        let (_, file) = self.names[&self.key(path)];
        self.sizes[file] = size;
        self.changes += 1;
    }

    fn write(&mut self, path: &Path, size: u64) {
        write_data(path, size);
        self.set_size(path, size);
    }

    fn link(&mut self, original: &Path, name: PathBuf) {
        fs::hard_link(original, &name).unwrap();
        let item = self.names[&self.key(original)];
        assert!(self.names.insert(self.key(&name), item).is_none());
        self.changes += 1;
    }

    fn remove(&mut self, path: &Path) {
        fs::remove_file(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert!(self.names.remove(&self.key(path)).is_some());
        self.changes += 1;
    }

    /// A file or a folder with all it holds.
    fn rename(&mut self, from: &Path, to: &Path) {
        fs::rename(from, to).unwrap_or_else(|error| panic!("{}: {error}", from.display()));
        let (from, to) = (self.key(from), self.key(to));
        let moved: Vec<Key> = self
            .names
            .range(from.clone()..)
            .map(|(key, _)| key)
            .take_while(|key| key.starts_with(&from))
            .cloned()
            .collect();
        assert!(!moved.is_empty());
        for key in moved {
            let item = self.names.remove(&key).unwrap();
            let mut new = to.clone();
            new.extend_from_slice(&key[from.len()..]);
            assert!(self.names.insert(new, item).is_none());
        }
        self.changes += 1;
    }

    /// The list as the checks of the other tests take it.
    fn fixture(&self) -> Fixture {
        let mut fixture = Fixture::new(&self.root);
        let mut first: HashMap<usize, &Key> = HashMap::new();
        for (key, &(folder, file)) in &self.names {
            let item = Item {
                folder,
                link: false,
                size: self.sizes[file],
                file: (*first.entry(file).or_insert(key)).clone(),
            };
            fixture.items.insert(key.clone(), item);
        }
        fixture
    }
}

const FOLDERS: u64 = 400;
/// Enough files that the changes stay below the share at which a refresh gives up.
const FILES_PER_FOLDER: u64 = 320;
/// Names or separate pieces that do not fit in one record.
const MANY_NAMES: u64 = 200;
const MANY_PIECES: u64 = 1_000;

/// The files of the first content, by a number that says what will happen to each.
struct Files {
    base: PathBuf,
}

impl Files {
    /// Where a file that kept its name is once the folders have been renamed.
    fn path_afterwards(&self, number: u64) -> PathBuf {
        let folder = number / FILES_PER_FOLDER;
        assert!(folder < FOLDERS - 10, "moved with its folder");
        match folder {
            0 => self.base.join("folder zero").join(format!("file {number}")),
            _ => self.path(number),
        }
    }

    fn path(&self, number: u64) -> PathBuf {
        let folder = self
            .base
            .join(format!("folder {}", number / FILES_PER_FOLDER));
        folder.join(format!("file {number}"))
    }

    /// `count` files of which no other group has any, spread over the folders.
    fn group(&self, group: u64, count: u64) -> impl Iterator<Item = (u64, PathBuf)> {
        (0..count).map(move |at| {
            let number = at * 64 + group;
            (number, self.path(number))
        })
    }
}

const GROWN: u64 = 1;
const SHRUNK: u64 = 2;
const RENAMED: u64 = 3;
const MOVED: u64 = 4;
const DELETED: u64 = 5;
const LINKED_BEFORE: u64 = 6;
const LINKED_AFTER: u64 = 7;
const GIVEN_STREAMS: u64 = 8;
const COMPRESSED: u64 = 9;
const MADE_SPARSE: u64 = 10;

/// How many further records each of these records has, as the records themselves say.
fn further_records(root: &Path, of: &[u64]) -> Vec<usize> {
    let data = ntfs_data(root);
    let record = u64::from(data.BytesPerFileRecordSegment);
    let volume = File::open(device(root)).unwrap();
    // The answer: the number of the record, its length, and the record itself.
    const RECORD_AT: usize = 12;
    /// Where a further record names the one it belongs to.
    const BASE_AT: usize = 0x20;
    let mut buffer = [0u64; 1024];
    let mut counts = vec![0; of.len()];
    let mut number = data.MftValidDataLength / record as i64 - 1;
    // Asked for a record that is not in use, NTFS hands out the nearest one before it.
    while number > 0 {
        control(
            &volume,
            FSCTL_GET_NTFS_FILE_RECORD,
            Some(&number),
            &mut buffer,
        )
        .unwrap();
        let bytes = as_bytes(&buffer);
        let found = u64_at(bytes, 0) & RECORD_NUMBER_MASK;
        assert!(found <= number as u64, "record {found} for {number}");
        let base = u64_at(bytes, RECORD_AT + BASE_AT) & RECORD_NUMBER_MASK;
        if let Some(at) = of.iter().position(|&wanted| wanted == base) {
            counts[at] += 1;
        }
        number = found as i64 - 1;
    }
    counts
}

/// The files whose names or pieces come to need further records, or stop needing them.
const GAINING: [&str; 2] = ["gains names", "gains pieces"];
const LOSING: [&str; 2] = ["loses names", "loses pieces"];

/// Whether each of those files has a list of further records, and how many it has.
fn records_of(root: &Path, tree: &Tree, special: &Path, names: &[&str]) -> Vec<(bool, usize)> {
    let found = entries(tree, |_| false);
    let ids: Vec<NodeId> = names
        .iter()
        .map(|name| found[&Fixture::new(root).key(&special.join(name))])
        .collect();
    let numbers: Vec<u64> = ids
        .iter()
        .map(|&id| tree.file_id(id) & RECORD_NUMBER_MASK)
        .collect();
    let layout = file_layout(root);
    ids.iter()
        .map(|&id| has_list(&layout, tree, id))
        .zip(further_records(root, &numbers))
        .collect()
}

/// The files that were given a stream, compressed or made sparse really are so.
fn check_kinds(root: &Path, tree: &Tree, files: &Files, cluster: u64) {
    let found = entries(tree, |_| false);
    let layout = file_layout(root);
    let streams_of = |path: &Path| {
        let id = found[&Fixture::new(root).key(path)];
        &layout[&(tree.file_id(id) & RECORD_NUMBER_MASK)]
    };

    let mut added = 0;
    for (number, _) in files.group(GIVEN_STREAMS, 100) {
        let streams = streams_of(&files.path_afterwards(number));
        assert!(
            streams.iter().any(|s| s.name == ":added:$DATA"),
            "{number}: {streams:?}"
        );
        added += 1;
    }

    let (mut by_ntfs, mut for_programs) = (0, 0);
    for (at, (number, _)) in files.group(COMPRESSED, 13).enumerate() {
        let path = files.path_afterwards(number);
        if at >= 10 {
            // The file provider, with LZX.
            assert_eq!(compression(&path), 0, "{number}");
            assert_eq!(external_compression(&path), Some((2, 1)), "{number}");
            for_programs += 1;
        } else if cluster <= 4096 {
            assert_ne!(compression(&path), 0, "{number}");
            assert_eq!(external_compression(&path), None, "{number}");
            by_ntfs += 1;
        } else {
            // NTFS cannot compress with clusters this large: these files were only written.
            assert_eq!(compression(&path), 0, "{number}");
        }
    }

    let mut sparse = 0;
    for (number, _) in files.group(MADE_SPARSE, 20) {
        let path = files.path_afterwards(number);
        let attributes =
            std::os::windows::fs::MetadataExt::file_attributes(&fs::metadata(&path).unwrap());
        assert_ne!(attributes & FILE_ATTRIBUTE_SPARSE_FILE, 0, "{number}");
        let ranges = allocated_ranges(&path, 1 << 20);
        assert!((1..1 << 20).contains(&ranges), "{number}: {ranges}");
        sparse += 1;
    }
    println!(
        "{added} files with an added stream, {by_ntfs} compressed by NTFS, {for_programs} for \
         programs, {sparse} sparse"
    );
}

/// A sparse file of `pieces` separate runs of clusters; returns its size.
fn write_pieces(path: &Path, pieces: u64, cluster: u64) -> u64 {
    File::create(path).unwrap();
    run("fsutil", &["sparse", "setflag"], path);
    // Twice the unit in which NTFS gives a sparse file its clusters.
    let step = 2 * cluster.max(1 << 16);
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    for piece in 0..pieces {
        file.seek(SeekFrom::Start(piece * step)).unwrap();
        file.write_all(&[1]).unwrap();
    }
    (pieces - 1) * step + 1
}

fn first_content(model: &mut Model, cluster: u64) -> Files {
    // Its own folder: the other tests of a job leave theirs on the same disk.
    let base = model.folder(model.root.join("changed"));
    let files = Files { base: base.clone() };
    for folder in 0..FOLDERS {
        let path = model.folder(base.join(format!("folder {folder}")));
        for file in 0..FILES_PER_FOLDER {
            let number = folder * FILES_PER_FOLDER + file;
            let size = match number % 64 {
                SHRUNK => 5_000,
                _ if number.is_multiple_of(5) => 100,
                _ => 0,
            };
            model.file(path.join(format!("file {number}")), size);
        }
    }

    let links = model.folder(base.join("links"));
    for (number, path) in files.group(LINKED_BEFORE, 200) {
        model.link(&path, links.join(format!("before {number}")));
    }

    let special = model.folder(base.join("special"));
    model.file(special.join("gains names"), 1_000);
    model.file(special.join("gains pieces"), 0);
    let loses_names = model.file(special.join("loses names"), 1_000);
    for number in 0..MANY_NAMES {
        model.link(&loses_names, links.join(format!("to lose {number}")));
    }
    let loses_pieces = special.join("loses pieces");
    let size = write_pieces(&loses_pieces, MANY_PIECES, cluster);
    model.add(&loses_pieces, false, size);
    files
}

/// Everything that happens between the two scans, to files and folders that the first had.
fn change(model: &mut Model, files: &Files, cluster: u64) {
    let base = files.base.clone();
    let new = model.folder(base.join("new"));
    let moved = model.folder(base.join("moved"));
    let links = base.join("links");
    let special = base.join("special");

    // Deleted first, so that new files take their records.
    for (_, path) in files.group(DELETED, 2_000) {
        model.remove(&path);
    }
    for number in 0..2_200 {
        model.file(new.join(format!("new {number}")), number % 3 * 700);
    }
    for (_, path) in files.group(GROWN, 1_500) {
        model.write(&path, 3_000);
    }
    for (number, path) in files.group(SHRUNK, 1_000) {
        let size = number % 2 * 100;
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(size).unwrap();
        model.set_size(&path, size);
    }
    for (number, path) in files.group(RENAMED, 1_500) {
        model.rename(&path, &path.with_file_name(format!("renamed {number}")));
    }
    for (number, path) in files.group(MOVED, 1_000) {
        model.rename(&path, &moved.join(format!("file {number}")));
    }

    // Some lose the second name, some the first.
    for (at, (number, path)) in files.group(LINKED_BEFORE, 150).enumerate() {
        if at < 100 {
            model.remove(&links.join(format!("before {number}")));
        } else {
            model.remove(&path);
        }
    }
    for (number, path) in files.group(LINKED_AFTER, 200) {
        model.link(&path, links.join(format!("after {number}")));
    }

    for (_, path) in files.group(GIVEN_STREAMS, 100) {
        let mut name = path.into_os_string();
        name.push(":added");
        write_data(name, STREAM_LEN);
        model.changes += 1;
    }
    for (at, (_, path)) in files.group(COMPRESSED, 13).enumerate() {
        model.write(&path, 200_000);
        // NTFS compresses only with clusters of 4 KiB or less.
        if at >= 10 {
            run("compact", &["/c", "/exe:lzx"], &path);
        } else if cluster <= 4096 {
            run("compact", &["/c"], &path);
        }
    }
    for (_, path) in files.group(MADE_SPARSE, 20) {
        model.write(&path, 1 << 20);
        run("fsutil", &["sparse", "setflag"], &path);
        let output = Command::new("fsutil")
            .args(["sparse", "setrange"])
            .arg(&path)
            .args(["0", "524288"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let gains_names = special.join("gains names");
    for number in 0..MANY_NAMES {
        model.link(&gains_names, links.join(format!("gained {number}")));
    }
    for number in 0..MANY_NAMES {
        model.remove(&links.join(format!("to lose {number}")));
    }
    let gains_pieces = special.join("gains pieces");
    let size = write_pieces(&gains_pieces, MANY_PIECES, cluster);
    model.set_size(&gains_pieces, size);
    model.write(&special.join("loses pieces"), 100);

    // Folders with all they hold, after the changes inside them.
    let elsewhere = model.folder(new.join("folders"));
    for folder in FOLDERS - 10..FOLDERS {
        let name = format!("folder {folder}");
        model.rename(&base.join(&name), &elsewhere.join(format!("was {name}")));
    }
    model.rename(&base.join("folder 0"), &base.join("folder zero"));
}

type Entry = (Flags, u64, Own, Totals, Option<u64>);

/// Every entry of a tree with all the tree says of it.
fn contents(tree: &Tree) -> BTreeMap<Key, Entry> {
    let of = |id| {
        (
            tree.flags(id),
            tree.file_id(id),
            tree.own(id),
            tree.totals(id),
            tree.adopted_parent_id(id),
        )
    };
    let mut contents: BTreeMap<Key, Entry> = entries(tree, |_| false)
        .into_iter()
        .map(|(key, id)| (key, of(id)))
        .collect();
    contents.insert(Vec::new(), of(tree.root()));
    contents
}

fn same_trees(what: &str, tree: &Tree, other: &Tree) {
    let (ours, theirs) = (contents(tree), contents(other));
    let mut differences = Vec::new();
    for (key, entry) in &ours {
        match theirs.get(key) {
            None => differences.push(format!("{}: only in the first, {entry:?}", shown(key))),
            Some(other) if other != entry => {
                differences.push(format!("{}: {entry:?} against {other:?}", shown(key)));
            }
            Some(_) => {}
        }
    }
    for (key, entry) in theirs.iter().filter(|(key, _)| !ours.contains_key(*key)) {
        differences.push(format!("{}: only in the second, {entry:?}", shown(key)));
    }
    report(what, differences);
    assert_eq!(tree.len(), other.len(), "{what}: entries");
    assert_eq!(tree.skipped(), other.skipped(), "{what}: skipped");
}

fn open_disk(volume: &Volume, store: &Store) -> Opened {
    let target = Target::Volume(volume.clone());
    let opened = open(&target, Some(store), false, &Progress::default()).unwrap();
    assert_eq!(opened.outcome.method, Method::FileIndex);
    assert!(opened.save_error.is_none(), "{:?}", opened.save_error);
    opened
}

fn index_scan(volume: &Volume) -> ScanOutcome {
    NtfsScanner::new(volume).scan(&Progress::default()).unwrap()
}

/// The test disk mounted in an empty folder as well, until this is dropped.
struct Mounted(String);

impl Mounted {
    fn new(folder: &Path) -> Self {
        drive();
        let root = format!("{}\\", folder.display());
        let volume = wide(expected("GIGASIFT_TEST_VOLUME"));
        // SAFETY: both names are null-terminated.
        done(unsafe { SetVolumeMountPointW(wide(&root).as_ptr(), volume.as_ptr()) });
        Self(root)
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        // SAFETY: the name is null-terminated.
        unsafe { DeleteVolumeMountPointW(wide(&self.0).as_ptr()) };
    }
}

/// Acts in place on the folder `pressed` of the disk, as `opened` has it.
fn press(root: &Path, opened: &ScanOutcome, way: Way) -> io::Result<InPlaceOutcome> {
    let tree = &opened.tree;
    let platform = WinPlatform::new(root, tree, opened.meta.volume_id, opened.method).unwrap();
    let folder = node(tree, &root.join("pressed")).expect("the folder is not in the scan");
    let plan = InPlacePlan::new(tree, &[], way, &[folder]).unwrap();
    assert_eq!(plan.items()[0].files.len(), 3);
    operate_in_place(&platform, &plan, &Progress::default())
}

fn files_to_press(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let folder = root.join("pressed");
    new_folder(&folder);
    let files = (0..3).map(|number| {
        let path = folder.join(format!("{number}.dll"));
        let line = format!("line of file {number}, again and again\n");
        let content = line.repeat(20_000).into_bytes();
        fs::write(&path, &content).unwrap();
        (path, content)
    });
    files.collect()
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn a_refresh_sees_what_was_compressed() {
    let (root, volume) = drive();
    create_journal();
    let files = files_to_press(&root);
    flush(&root);
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let store = Store {
        dir: temporary.path().join("Gigasift").join("scans"),
    };
    let first = open_disk(&volume, &store);
    let taken = |tree: &Tree| tree.totals(node(tree, &root.join("pressed")).unwrap());
    let full = taken(&first.outcome.tree);

    let mut before = first.outcome;
    for way in [Way::Compress, Way::Decompress] {
        if way == Way::Decompress {
            // Only a scan that has seen them compressed knows which to bring back.
            before = open_disk(&volume, &store).outcome;
        }
        let outcome = press(&root, &before, way).unwrap();
        assert!(outcome.stopped.is_none(), "{outcome:?}");
        let done = &outcome.results[0];
        assert_eq!((done.files, done.left.len()), (3, 0), "{outcome:?}");
        flush(&root);

        let refreshed = open_disk(&volume, &store);
        assert_eq!(refreshed.full_scan_reason, None);
        let (index, walked) = (index_scan(&volume), walk(&root, &volume));
        for tree in [&refreshed.outcome.tree, &index.tree, &walked.tree] {
            let now = taken(tree);
            assert_eq!(now.logical, full.logical);
            assert_eq!(
                now.allocated,
                full.allocated - done_less(done, way),
                "{way:?}"
            );
        }
        for (path, content) in &files {
            assert_eq!(&fs::read(path).unwrap(), content);
        }
    }
}

/// How much less than at first the files take after it.
fn done_less(done: &Resized, way: Way) -> u64 {
    match way {
        Way::Compress => {
            assert!(done.after < done.before / 2, "{done:?}");
            done.before - done.after
        }
        Way::Decompress => 0,
    }
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn only_ntfs_compresses_in_place() {
    let (root, volume) = drive();
    assert_ne!(volume.file_system, "NTFS");
    let files = files_to_press(&root);
    let scan = walk(&root, &volume);
    let error = press(&root, &scan, Way::Compress).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    for (path, content) in &files {
        assert_eq!(&fs::read(path).unwrap(), content);
    }
}

/// Refreshes the saved scan with what was prepared alone: once it is, the volume leaves the
/// folder it was opened at, where another try finds nothing.
fn refresh_as_prepared(volume: &Volume, mounted: Mounted, store: &Store) -> (Tree, Refresh) {
    let (mut tree, mut meta) = store.load(volume.volume_id).unwrap();
    let progress = Progress::default();
    let scanner = NtfsScanner::new(&Volume {
        root: mounted.0.clone(),
        rotational: Some(false),
        ..volume.clone()
    });
    let prepared = scanner.prepare(&progress).expect("nothing was prepared");
    drop(mounted);
    let refresh = prepared.refresh(&mut tree, &mut meta, &progress).unwrap();

    let (mut other, mut meta) = store.load(volume.volume_id).unwrap();
    let without = scanner.refresh(&mut other, &mut meta, &progress).unwrap();
    let not_there = Refresh::FullScanNeeded(FullScanReason::NotSupported);
    assert_eq!(without, not_there, "the volume is still in the folder");
    // The folder it has left is empty, which is not what was asked for.
    let scan = scanner.scan(&progress).map(|outcome| outcome.method);
    assert!(matches!(scan, Err(ScanError::NotFound)), "{scan:?}");
    (tree, refresh)
}

/// Refreshes the saved scan as on a disk that seeks, where nothing is prepared.
fn refresh_unprepared(volume: &Volume, store: &Store) -> (Tree, Refresh) {
    let (mut tree, mut meta) = store.load(volume.volume_id).unwrap();
    let progress = Progress::default();
    let scanner = NtfsScanner::new(&Volume {
        rotational: Some(true),
        ..volume.clone()
    });
    assert!(scanner.prepare(&progress).is_none());
    let refresh = scanner.refresh(&mut tree, &mut meta, &progress).unwrap();
    (tree, refresh)
}

/// The records of the files with an attribute list, which have further records.
fn has_list(layout: &HashMap<u64, Vec<Stream>>, tree: &Tree, id: NodeId) -> bool {
    layout[&(tree.file_id(id) & RECORD_NUMBER_MASK)]
        .iter()
        .any(|stream| stream.name.contains("$ATTRIBUTE_LIST"))
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn refresh_equals_full_scan_after_10000_changes() {
    let (root, volume) = drive();
    // Whatever the virtual disk says of itself, so that its refreshes are prepared.
    let volume = Volume {
        rotational: Some(false),
        ..volume
    };
    assert_eq!(volume.file_system, "NTFS");
    let cluster = u64::from(ntfs_data(&root).BytesPerCluster);
    create_journal();

    let mut model = Model::new(&root);
    let files = first_content(&mut model, cluster);
    flush(&root);

    // Outside the test disk, which the saving must not change.
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let store = Store {
        dir: temporary.path().join("Gigasift").join("scans"),
    };
    let first = open_disk(&volume, &store);
    assert_eq!(first.full_scan_reason, Some(FullScanReason::NoSnapshot));
    assert!(first.save_due);
    let saved = store.dir.join(format!("{:016x}.unhd", volume.volume_id));
    let first_saved = fs::read(&saved).unwrap();

    let special = files.base.join("special");
    let gaining = records_of(&root, &first.outcome.tree, &special, &GAINING);
    assert_eq!(gaining, [(false, 0); 2], "{GAINING:?}");
    let losing = records_of(&root, &first.outcome.tree, &special, &LOSING);
    assert!(
        losing.iter().all(|&(list, further)| list && further > 0),
        "{LOSING:?}: {losing:?}"
    );

    model.changes = 0;
    change(&mut model, &files, cluster);
    println!("{} changes", model.changes);
    assert!(model.changes >= 10_000);

    // The two scans are compared only if nothing wrote to the disk between them.
    let (refreshed, full, data) = (0..5)
        .find_map(|_| {
            fs::write(&saved, &first_saved).unwrap();
            flush(&root);
            let before = (ntfs_data(&root).FreeClusters, journal().NextUsn);
            let refreshed = open_disk(&volume, &store);
            let full = index_scan(&volume);
            let data = ntfs_data(&root);
            (before == (data.FreeClusters, journal().NextUsn)).then_some((refreshed, full, data))
        })
        .expect("something keeps writing to the test disk");
    assert_eq!(refreshed.full_scan_reason, None, "not refreshed");
    assert!(refreshed.seconds.refresh.is_some() && refreshed.seconds.scan.is_none());
    assert!(refreshed.save_due);
    println!(
        "seconds {:?}, full scan {:?}",
        refreshed.seconds, first.seconds.scan
    );

    let tree = &refreshed.outcome.tree;
    same_trees("refresh against full scan", tree, &full.tree);
    assert_eq!(refreshed.outcome.unreadable, full.unreadable);
    assert_eq!(full.unreadable, 0);
    let in_use = (data.TotalClusters - data.FreeClusters) as u64 * cluster;
    assert_eq!(
        tree.totals(tree.root()).allocated,
        in_use,
        "total against clusters in use"
    );
    let fixture = model.fixture();
    check_tree(&fixture, tree, "refresh");

    // The changes were what they were meant to be.
    let gained = records_of(&root, tree, &special, &GAINING);
    println!("{GAINING:?}: (list, further records) {gaining:?}, then {gained:?}");
    assert!(
        gained.iter().all(|&(list, further)| list && further > 0),
        "{GAINING:?}: {gained:?}"
    );
    // NTFS may keep the list of a file that no longer needs it, so it is the records that
    // tell.
    let lost = records_of(&root, tree, &special, &LOSING);
    println!("{LOSING:?}: (list, further records) {losing:?}, then {lost:?}");
    assert!(
        lost.iter()
            .zip(&losing)
            .all(|(after, before)| after.1 < before.1),
        "{LOSING:?}: {losing:?}, then {lost:?}"
    );
    check_kinds(&root, tree, &files, cluster);
    let numbers = |tree: &Tree| -> HashMap<u64, u64> {
        entries(tree, |_| false)
            .values()
            .map(|&id| (tree.file_id(id) & RECORD_NUMBER_MASK, tree.file_id(id)))
            .collect()
    };
    let before = numbers(&first.outcome.tree);
    let used_again = numbers(tree)
        .iter()
        .filter(|(number, id)| before.get(number).is_some_and(|old| old != *id))
        .count();
    println!("{used_again} record numbers used again");
    assert!(used_again > 0);

    // Each way on its own, with a proof that it was the one taken.
    let folder = temporary.path().join("mounted");
    fs::create_dir(&folder).unwrap();
    for prepared in [true, false] {
        let (tree, refresh, full) = (0..5)
            .find_map(|_| {
                fs::write(&saved, &first_saved).unwrap();
                let mounted = prepared.then(|| Mounted::new(&folder));
                flush(&root);
                let before = (ntfs_data(&root).FreeClusters, journal().NextUsn);
                let (tree, refresh) = match mounted {
                    Some(mounted) => refresh_as_prepared(&volume, mounted, &store),
                    None => refresh_unprepared(&volume, &store),
                };
                let full = index_scan(&volume);
                let after = (ntfs_data(&root).FreeClusters, journal().NextUsn);
                (before == after).then_some((tree, refresh, full))
            })
            .expect("something keeps writing to the test disk");
        assert!(
            matches!(refresh, Refresh::Updated { changed } if changed > 0),
            "prepared {prepared}: {refresh:?}"
        );
        same_trees(&format!("prepared {prepared}"), &tree, &full.tree);
    }

    // A second refresh right after one, again only judged if nothing wrote to the disk.
    let (saved_tree, again, outcome, second) = (0..5)
        .find_map(|_| {
            // Sampled before anything reads the disk, so that no write is missed.
            flush(&root);
            let before = (ntfs_data(&root).FreeClusters, journal().NextUsn);
            let latest = open_disk(&volume, &store).outcome;
            store.save(&latest.tree, &latest.meta).unwrap();
            let (mut again, mut meta) = store.load(volume.volume_id).unwrap();
            let outcome = NtfsScanner::new(&volume)
                .refresh(&mut again, &mut meta, &Progress::default())
                .unwrap();
            let second = open_disk(&volume, &store);
            let after = (ntfs_data(&root).FreeClusters, journal().NextUsn);
            (before == after).then_some((latest.tree, again, outcome, second))
        })
        .expect("something keeps writing to the test disk");
    assert_eq!(outcome, Refresh::Updated { changed: 0 });
    same_trees("a second refresh", &again, &saved_tree);
    assert_eq!(second.full_scan_reason, None);
    assert!(!second.save_due);

    // Another journal does not tell what happened since the scan.
    delete_journal();
    create_journal();
    let anew = open_disk(&volume, &store);
    assert_eq!(anew.full_scan_reason, Some(FullScanReason::HistoryLost));
    assert!(anew.save_due);
    check_tree(&fixture, &anew.outcome.tree, "after another journal");
    assert_eq!(open_disk(&volume, &store).full_scan_reason, None);

    // What was prepared is of no use once the volume was dismounted. Windows does not mount it
    // again as long as the handle that dismounted it is open, and lets nobody open it: a refresh
    // fails then, prepared or not.
    let progress = Progress::default();
    let scanner = NtfsScanner::new(&volume);
    let prepare = || scanner.prepare(&progress).expect("nothing was prepared");
    let (while_dismounted, once_mounted) = (prepare(), prepare());
    let name = expected("GIGASIFT_TEST_VOLUME");
    let from_before = File::open(name.trim_end_matches('\\')).unwrap();
    let is_dead = |handle: &File| {
        let mut answer = [0u64; 16];
        control::<()>(handle, FSCTL_QUERY_USN_JOURNAL, None, &mut answer).is_err()
    };
    assert!(!is_dead(&from_before));
    let dismounting = made_volume();
    control::<()>(&dismounting, FSCTL_DISMOUNT_VOLUME, None, &mut [0u64; 1]).unwrap();

    let (mut tree, mut meta) = store.load(volume.volume_id).unwrap();
    let with = while_dismounted.refresh(&mut tree, &mut meta, &progress);
    let without = scanner.refresh(&mut tree, &mut meta, &progress);
    for result in [with, without] {
        let Err(ScanError::Io(error)) = &result else {
            panic!("a volume that cannot be opened: {result:?}");
        };
        assert_eq!(error.raw_os_error(), Some(ERROR_NOT_READY as i32));
    }
    let target = Target::Volume(volume.clone());
    let opened = open(&target, Some(&store), false, &progress);
    let opened = opened.map(|opened| opened.outcome.method);
    assert!(matches!(opened, Err(ScanError::Io(_))), "{opened:?}");

    // From then on it can be opened anew, but the handles from before stay dead.
    drop(dismounting);
    let refresh = once_mounted.refresh(&mut tree, &mut meta, &progress);
    assert!(is_dead(&from_before), "the prepared handle may still work");
    let refresh = refresh.unwrap();
    assert!(matches!(refresh, Refresh::Updated { .. }), "{refresh:?}");
    check_tree(&fixture, &tree, "after the volume was dismounted");
}

/// Opens everything of the fixture, which is in the folder `items` of the scanned root, and holds
/// it against the scan: listed with its folder, and each entry as an item of its own.
fn check_opened(fixture: &Fixture, scan: &ScanOutcome, root: &Path, what: &str) {
    let tree = &scan.tree;
    let platform = WinPlatform::new(root, tree, scan.meta.volume_id, scan.method).unwrap();
    let open = |below: &Key| {
        let mut path = vec![tree.name(tree.root()), &b"items"[..]];
        path.extend(below.iter().map(Vec::as_slice));
        platform.open(&path)
    };
    let mut expected = entries(tree, |id| {
        tree.parent(id) == Some(tree.root()) && tree.name(id) != b"items"
    });
    let top = expected.remove(&vec![b"items".to_vec()]).unwrap();
    let expected: BTreeMap<Key, State> = expected
        .into_iter()
        .map(|(mut key, id)| {
            key.remove(0);
            (key, scanned_state(tree, id))
        })
        .collect();
    assert_eq!(expected.len(), fixture.items.len(), "{what}");

    // The index has the id and date of everything. A folder scan numbers folders itself, and has
    // the dates of folders and links as their own folders were last told them.
    let same = |scanned: &State, found: &State| match scan.method {
        Method::FileIndex => scanned == found && platform.lasting_id(found.file_id),
        Method::Walk => {
            let file = scanned.kind == Kind::File;
            (scanned.kind, scanned.logical, scanned.cloud)
                == (found.kind, found.logical, found.cloud)
                && (!file || scanned.modified == found.modified)
                && (!platform.lasting_id(scanned.file_id) || scanned.file_id == found.file_id)
        }
    };
    let held = open(&Vec::new()).unwrap();
    let state = platform.state(&held).unwrap();
    let scanned = scanned_state(tree, top);
    assert!(same(&scanned, &state), "{what}: {state:?}, {scanned:?}");

    let mut found = BTreeMap::new();
    let mut folders = vec![Key::new()];
    let listing = platform.contents(&held, &mut |entry| {
        let mut key = folders[entry.folder as usize].clone();
        key.push(entry.name.to_vec());
        folders.push(key.clone());
        assert!(found.insert(key, entry.state).is_none(), "listed twice");
        ControlFlow::Continue(())
    });
    assert_eq!(listing, Ok(()), "{what}");

    let mut differences = Vec::new();
    for (key, scanned) in &expected {
        match found.get(key) {
            Some(state) if same(scanned, state) => {}
            state => differences.push(format!(
                "{}: listed {state:?}, scanned {scanned:?}",
                shown(key)
            )),
        }
    }
    for (key, listed) in &found {
        if !expected.contains_key(key) {
            differences.push(format!("{}: not in the scan", shown(key)));
        }
        let state = open(key).and_then(|held| platform.state(&held));
        if state.as_ref() != Ok(listed) {
            differences.push(format!(
                "{}: opened {state:?}, listed {listed:?}",
                shown(key)
            ));
        }
    }
    println!("{what}: {} entries opened", found.len());
    report(what, differences);
}

/// Ids that are said to last stay the same in another folder, as in the Bin.
fn check_ids_last(root: &Path, scan: &ScanOutcome, last: Option<bool>) {
    let platform = WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method).unwrap();
    let state = |names: &[&str]| {
        let mut path = vec![scan.tree.name(scan.tree.root())];
        path.extend(names.iter().map(|name| name.as_bytes()));
        platform.state(&platform.open(&path).unwrap()).unwrap()
    };
    let ids = root.join("ids");
    fs::create_dir_all(ids.join("elsewhere")).unwrap();
    fs::create_dir(ids.join("folder")).unwrap();
    write_data(ids.join("file"), 5_000);
    for name in ["file", "folder"] {
        let before = state(&["ids", name]);
        fs::rename(ids.join(name), ids.join("elsewhere").join(name)).unwrap();
        let after = state(&["ids", "elsewhere", name]);
        let lasting = platform.lasting_id(before.file_id);
        println!(
            "{name}: id {:x}, then {:x}, lasting {lasting}",
            before.file_id, after.file_id
        );
        if lasting {
            assert_eq!(before.file_id, after.file_id, "{name}");
        }
        assert_eq!(platform.lasting_id(after.file_id), lasting);
        assert!(last.is_none_or(|last| last == lasting), "{name}: {lasting}");
    }
}

/// Another folder in the place of a scanned one is told from it on every file system.
fn check_replaced_root(root: &Path, volume: &Volume) {
    let folder = root.join("scanned");
    fs::create_dir(&folder).unwrap();
    write_data(folder.join("file"), 100);
    let scan = walk(&folder, volume);
    let platform = WinPlatform::new(&folder, &scan.tree, scan.meta.volume_id, scan.method).unwrap();
    let path = [scan.tree.name(scan.tree.root()), b"file"];
    assert!(platform.open(&path).is_ok());

    let created = fs::metadata(&folder).unwrap().created().unwrap();
    fs::rename(&folder, root.join("scanned before")).unwrap();
    fs::create_dir(&folder).unwrap();
    // The date of the first, as a copy or a backup can have.
    let replaced = OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&folder)
        .unwrap();
    let date = fs::FileTimes::new().set_created(created);
    replaced.set_times(date).unwrap();
    drop(replaced);
    assert_eq!(fs::metadata(&folder).unwrap().created().unwrap(), created);
    write_data(folder.join("file"), 100);
    let opened = platform.open(&path);
    assert!(matches!(opened, Err(Failure::Other(_))), "{opened:?}");
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn opened_items_match_the_scans() {
    let (root, volume) = drive();
    let items = root.join("items");
    fs::create_dir(&items).unwrap();
    let mut fixture = Fixture::new(&items);
    if volume.file_system != "NTFS" {
        for folder in 0..5 {
            let path = fixture.folder(items.join(format!("folder {folder}")));
            for file in 0..100 {
                fixture.file(path.join(format!("file {file}")), file * 100);
            }
        }
        fixture.file(
            items.join(OsString::from_wide(&[0x61, 0xD800, 0x62])),
            3_000,
        );
        if volume.file_system == "ReFS" {
            let original = fixture.file(items.join("two names"), 100_000);
            fixture.other_name(&original, items.join("the second name"));
        }
        let scan = walk(&root, &volume);
        check_opened(&fixture, &scan, &root, "folders");
        // On FAT an id is only the place of an entry; on ReFS most do not fit the tree.
        let last = (volume.file_system == "exFAT").then_some(false);
        check_ids_last(&root, &scan, last);
        check_replaced_root(&root, &volume);
        return;
    }

    let made = populate(&mut fixture, u64::from(ntfs_data(&root).BytesPerCluster));
    flush(&root);
    let index = index_scan(&volume);
    assert_eq!(index.method, Method::FileIndex);
    // A listing alone would have an old size here.
    assert_eq!(
        listed_size(&fixture.path(&made.looked_at)),
        SIZE_WHEN_LINKED
    );
    check_opened(&fixture, &index, &root, "index");
    let scan = walk(&root, &volume);
    check_opened(&fixture, &scan, &root, "folders");
    check_ids_last(&root, &index, Some(true));
    check_replaced_root(&root, &volume);
    check_mounted_in_a_folder(&volume);
}

/// A volume mounted in a folder is the root there, and the folder it leaves is not.
fn check_mounted_in_a_folder(volume: &Volume) {
    let folder = tempfile::TempDir::new().unwrap();
    let mounted = Mounted::new(folder.path());
    let root = PathBuf::from(&mounted.0);
    let index = index_scan(&Volume {
        root: mounted.0.clone(),
        ..volume.clone()
    });
    let new = || WinPlatform::new(&root, &index.tree, index.meta.volume_id, index.method);
    let platform = new().unwrap();
    let path = [index.tree.name(index.tree.root()), b"items"];
    assert!(platform.open(&path).is_ok());

    drop(mounted);
    fs::create_dir(folder.path().join("items")).unwrap();
    let opened = platform.open(&path);
    assert!(matches!(opened, Err(Failure::Other(_))), "{opened:?}");
    assert!(new().is_err());
}

/// The volume of the temporary folders and the test disk with the same paths: these do not tell
/// what is on one from what is on the other.
struct TwoVolumes {
    _folder: tempfile::TempDir,
    here: PathBuf,
    there: PathBuf,
    scan: ScanOutcome,
    platform: WinPlatform,
}

impl TwoVolumes {
    /// `top\sub` with `file` and the folder `inner` on both, and `inner\foreign` on the test disk.
    fn new(root: &Path, volume: &Volume) -> Self {
        let folder = tempfile::TempDir::new().unwrap();
        // Without short names, and as people write it.
        let real = setup::verbatim(folder.path());
        let here = PathBuf::from(real.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let there = root.join(here.to_str().unwrap().get(3..).unwrap());
        for place in [&here, &there] {
            fs::create_dir_all(place.join(r"top\sub\inner")).unwrap();
            write_data(place.join(r"top\sub\file"), 100);
        }
        write_data(there.join(r"top\sub\inner\foreign"), 100);
        let scan = walk(&here, volume);
        let platform = WinPlatform::new(&here, &scan.tree, scan.meta.volume_id, scan.method);
        Self {
            _folder: folder,
            here,
            there,
            scan,
            platform: platform.unwrap(),
        }
    }

    fn open(&self, below: &[&str]) -> Result<gigasift_win::act::Held, Failure> {
        let mut path = vec![self.scan.tree.name(self.scan.tree.root())];
        path.extend(below.iter().map(|name| name.as_bytes()));
        self.platform.open(&path)
    }

    /// Empties `top\sub` and makes it lead to the folder of the same path on the test disk.
    fn swap(&self) -> impl Fn() + use<> {
        let away = self.here.join("away");
        let (here, there) = (self.here.join(r"top\sub"), self.there.join(r"top\sub"));
        move || {
            fs::create_dir(&away).unwrap();
            for name in ["file", "inner"] {
                fs::rename(here.join(name), away.join(name)).unwrap();
            }
            turn_into_junction(&here, &there);
            assert!(here.join(r"inner\foreign").exists());
        }
    }
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn the_same_path_on_another_volume_is_not_the_item() {
    let (root, volume) = drive();

    // An item is opened below a folder that is already held.
    let volumes = TwoVolumes::new(&root, &volume);
    assert!(volumes.open(&["top", "sub", "file"]).is_ok());
    at(Step::FolderHeld, || {});
    at(Step::FolderHeld, volumes.swap());
    let opened = volumes.open(&["top", "sub", "file"]);
    let state = opened.map(|held| volumes.platform.state(&held));
    println!("opened: {state:?}");
    let on_another = matches!(&state, Err(Failure::Other(_) | Failure::Missing));

    // A folder is entered that was listed before.
    let volumes = TwoVolumes::new(&root, &volume);
    let held = volumes.open(&["top"]).unwrap();
    let swap = volumes.swap();
    let mut seen = Vec::new();
    let listing = volumes.platform.contents(&held, &mut |entry| {
        seen.push(String::from_utf8_lossy(entry.name).into_owned());
        // The last of the two in `sub`, in the order of their names.
        if entry.name == b"inner" {
            swap();
        }
        ControlFlow::Continue(())
    });
    println!("listed: {listing:?}, {seen:?}");

    assert!(on_another, "{state:?}");
    assert!(matches!(listing, Err(Failure::Other(_))), "{listing:?}");
    assert!(!seen.contains(&"foreign".to_string()), "{seen:?}");
}

/// A share is what the user chose to scan, unlike a link to one. It is acted on if it gives ids.
#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn a_chosen_share_is_opened_like_a_folder() {
    let (root, volume) = drive();
    let folder = root.join("shared items");
    fs::create_dir_all(folder.join("sub")).unwrap();
    write_data(folder.join(r"sub\file"), 5_000);
    let name = "gigasift-items";
    let _share = Alias::new(
        "net",
        &["share", &format!("{name}={}", folder.display())],
        ["share", name, "/delete", "/y"],
    );
    let root = PathBuf::from(format!(r"\\localhost\{name}"));
    let scan = walk(&root, &volume);
    let new = || WinPlatform::new(&root, &scan.tree, scan.meta.volume_id, scan.method);
    // Nothing there is zipped: a server may answer the time of the last change with another.
    let shared = root.join(r"sub\file");
    let told = ArchivePlatform.facts(&shared, &fs::symlink_metadata(&shared).unwrap());
    assert_eq!(told.unwrap_err().kind(), io::ErrorKind::Unsupported);
    if volume.file_system == "exFAT" {
        // It has no ids to give, and nothing tells what is opened again from another.
        let why = new().map(|_| ()).unwrap_err().to_string();
        assert!(why.contains("does not tell"), "{why}");
        return;
    }
    let platform = new().unwrap();
    let tree = &scan.tree;
    let root_name = tree.name(tree.root());
    let sub = tree.children(tree.root()).next().unwrap();
    let file = tree.children(sub).next().unwrap();
    // A folder scan makes up some ids.
    let expected = |node| State {
        file_id: 0,
        ..scanned_state(tree, node)
    };
    let without_id = |state| State {
        file_id: 0,
        ..state
    };

    let held = platform.open(&[root_name, b"sub", b"file"]).unwrap();
    let state = platform.state(&held).unwrap();
    assert_eq!(without_id(state), expected(file));
    assert!(!platform.lasting_id(state.file_id));
    let held = platform.open(&[root_name, b"sub"]).unwrap();
    assert_eq!(without_id(platform.state(&held).unwrap()), expected(sub));
    let contents = || {
        let mut seen = Vec::new();
        let listing = platform.contents(&held, &mut |entry| {
            seen.push((entry.name.to_vec(), without_id(entry.state)));
            ControlFlow::Continue(())
        });
        listing.map(|()| seen)
    };
    assert_eq!(contents(), Ok(vec![(b"file".to_vec(), expected(file))]));

    // As from a server that stops giving ids.
    forget_ids(u32::MAX);
    let (again, listing) = (new().map(|_| ()), contents());
    forget_ids(0);
    let why = again.unwrap_err().to_string();
    assert!(why.contains("does not tell"), "{why}");
    assert!(matches!(listing, Err(Failure::Other(_))), "{listing:?}");
}

/// A folder of its own on the test disk, scanned, and what acts on it.
fn scanned_folder(
    root: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> (PathBuf, Tree, WinPlatform) {
    let folder = root.join(name);
    fs::create_dir(&folder).unwrap();
    for (file, content) in files {
        fs::write(folder.join(file), content).unwrap();
    }
    let scanner = WalkScanner {
        root: folder.clone(),
        threads: 1,
    };
    let scan = scanner.scan(&Progress::default()).unwrap();
    let platform = WinPlatform::new(&folder, &scan.tree, scan.meta.volume_id, scan.method).unwrap();
    (folder, scan.tree, platform)
}

fn child(tree: &Tree, name: &str) -> NodeId {
    tree.children(tree.root())
        .find(|&child| tree.name(child) == name.as_bytes())
        .unwrap()
}

/// What the disk itself answers for the time of the last change.
fn change_time(path: &Path) -> i64 {
    let file = File::open(path).unwrap();
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: the handle is open and `info` is writable for the size passed.
    done(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut info).cast(),
            mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    });
    info.ChangeTime
}

/// Minutes pass between reading a folder for its archive and the last look at it, so that only a
/// disk that records changes will do. The copies of a duplicate are read again right before one
/// is moved, and need none.
#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn no_zip_without_a_time_of_last_change() {
    let (root, volume) = drive();
    let text: &[u8] = b"the same content";
    let (folder, tree, platform) =
        scanned_folder(&root, "changes", &[("one", text), ("two", text)]);
    let one = folder.join("one");
    eprintln!(
        "{} answers {} for the time of the last change",
        volume.file_system,
        change_time(&one)
    );
    let fat = ["FAT32", "exFAT"].contains(&volume.file_system.as_str());

    let metadata = fs::symlink_metadata(&one).unwrap();
    let facts = ArchivePlatform.facts(&one, &metadata);
    let surveyed = survey(&folder, &ArchivePlatform, &Progress::default());
    if fat {
        assert_eq!(facts.unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert!(surveyed.is_err());
    } else {
        let facts = facts.unwrap();
        assert!(facts.changed > 0);
        assert_eq!(
            (facts.names, facts.extra_streams, facts.link),
            (1, false, false)
        );
        surveyed.unwrap();
    }

    let source = DupeSource::new(&platform, &tree);
    let options = Options {
        min_size: 1,
        ..Options::default()
    };
    let report = find(&tree, &source, &options, &[], &Progress::default()).unwrap();
    assert!(report.unread.is_empty(), "{:?}", report.unread);
    let [group] = &report.groups[..] else {
        panic!("{:?}", report.groups);
    };
    let (keep, doomed) = (group.members[0], group.members[1]);
    let progress = Progress::default();
    let checked = verify(&tree, &source, group, keep, &[doomed], &progress).unwrap();
    assert!(checked[0].outcome.is_ok(), "{checked:?}");

    let reading = source.open(child(&tree, "one")).unwrap();
    let stamp = source.stamp(&reading).unwrap();
    assert_eq!(stamp.size, text.len() as u64);
    assert_eq!(stamp.changed > 0, !fat);
    let writer = OpenOptions::new().write(true).open(&one).unwrap();
    let busy = source.stamp(&reading).unwrap_err();
    assert_eq!(busy.kind(), io::ErrorKind::ResourceBusy, "{busy}");
    drop(writer);
    source.stamp(&reading).unwrap();
}

fn set_read_only(path: &Path) {
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions).unwrap();
}

fn is_read_only(path: &Path) -> bool {
    fs::metadata(path).unwrap().permissions().readonly()
}

/// Whether its folder lists it, even if it can no longer be opened.
fn is_listed(path: &Path) -> bool {
    let mut entries = fs::read_dir(path.parent().unwrap()).unwrap();
    entries.any(|entry| entry.unwrap().path() == path)
}

/// More files than one answer to a listing holds, some of them read-only and in a folder that is,
/// and what deletes them if `approve` says so for each name.
struct Doomed {
    root: PathBuf,
    platform: WinPlatform,
    root_name: Vec<u8>,
}

impl Doomed {
    /// `made` and `seen` are the same folder, just made and still empty.
    fn new(made: &Path, seen: &Path) -> Self {
        new_folder(&made.join("item"));
        new_folder(&made.join(r"item\sub"));
        for number in 0..2_000 {
            fs::write(made.join(format!(r"item\sub\{number}")), "text").unwrap();
        }
        for name in ["read-only", "mapped", "used", "kept", "plain"] {
            fs::write(made.join("item").join(name), name).unwrap();
            fs::write(made.join(name), name).unwrap();
            make_old(&made.join(name));
        }
        for name in ["read-only", "mapped", "used", "kept", r"sub\7", "sub", ""] {
            set_read_only(&made.join("item").join(name));
        }
        set_read_only(&made.join("read-only"));
        let scanner = WalkScanner {
            root: seen.to_path_buf(),
            threads: 1,
        };
        let scan = scanner.scan(&Progress::default()).unwrap();
        let platform = WinPlatform::new(seen, &scan.tree, scan.meta.volume_id, scan.method);
        Self {
            root: made.to_path_buf(),
            platform: platform.unwrap(),
            root_name: scan.tree.name(scan.tree.root()).to_vec(),
        }
    }

    fn checked(&self, name: &str) -> gigasift_win::act::Held {
        let path = [self.root_name.as_slice(), name.as_bytes()];
        let held = self.platform.open(&path).unwrap();
        if self.platform.state(&held).unwrap().kind == Kind::Directory {
            let mut ignore = |_: &gigasift_actions::Entry<'_>| ControlFlow::Continue(());
            self.platform.contents(&held, &mut ignore).unwrap();
        }
        held
    }

    fn delete(&self, name: &str, approve: impl Fn(&[u8]) -> bool) -> Result<Deletion, Failure> {
        let held = self.checked(name);
        self.platform.delete(held, &mut |entry| approve(entry.name))
    }

    /// Goes through all that depends on the file system. Tells whether read-only had to be lifted.
    /// `local` is false through a share.
    fn check(&self, local: bool) -> bool {
        at(Step::ReadOnlyLifted, || {});
        let path = |name: &str| self.root.join(name);

        // One by one.
        for name in ["read-only", "plain"] {
            assert_eq!(self.delete(name, |_| false), Ok(Deletion::Whole), "{name}");
            assert!(!is_listed(&path(name)), "{name}");
        }
        let reader = File::open(path("used")).unwrap();
        let view = View::of(&path("mapped"));
        for name in ["used", "mapped"] {
            let deletion = self.delete(name, |_| true);
            assert_eq!(deletion, Err(Failure::InUse), "{name}");
            assert_eq!(fs::read(path(name)).unwrap(), name.as_bytes());
        }
        drop((reader, view));
        let held = self.checked("kept");
        fs::write(path("kept"), "KEPT").unwrap();
        let deletion = self.platform.delete(held, &mut |_| true);
        assert!(matches!(deletion, Err(Failure::Other(_))), "{deletion:?}");
        assert_eq!(fs::read(path("kept")).unwrap(), b"KEPT");
        let same = self.write_twice();
        println!("two writes with the same date: {same}");
        assert!(same || !local);

        // Marked by the disk, and yet a driver on the way reports an error.
        let marked = path("marked");
        fs::write(&marked, "text").unwrap();
        make_old(&marked);
        set_read_only(&marked);
        let failing = misreport(Change::Mark, u32::MAX, ERROR_GEN_FAILURE);
        let deletion = self.delete("marked", |_| true);
        assert!(matches!(deletion, Err(Failure::Other(_))), "{deletion:?}");
        assert_eq!(fs::read(&marked).unwrap(), b"text");
        assert!(is_read_only(&marked));
        drop(failing);
        assert_eq!(self.delete("marked", |_| true), Ok(Deletion::Whole));

        // All together, but for what is refused, in use or new.
        let reader = File::open(path(r"item\used")).unwrap();
        let view = View::of(&path(r"item\mapped"));
        let new = path(r"item\sub\new");
        at(Step::FolderEmptied, move || fs::write(new, "new").unwrap());
        let deletion = self.delete("item", |name| name != b"kept");
        assert_eq!(deletion, Ok(Deletion::Partial { left: 6 }));
        drop((reader, view));
        for name in ["used", "mapped", "kept"] {
            let path = path("item").join(name);
            assert_eq!(fs::read(&path).unwrap(), name.as_bytes());
            assert!(is_read_only(&path), "{name}");
        }
        assert!(is_read_only(&path(r"item\sub")));
        assert_eq!(fs::read(path(r"item\sub\new")).unwrap(), b"new");
        assert_eq!(fs::read_dir(path("item")).unwrap().count(), 4);
        assert_eq!(fs::read_dir(path(r"item\sub")).unwrap().count(), 1);

        assert_eq!(self.delete("item", |_| true), Ok(Deletion::Whole));
        assert!(!is_listed(&path("item")));
        !forget(Step::ReadOnlyLifted)
    }

    /// Two writes to a file with a look at it between them, the second with the dates of the
    /// first. Tells whether the disk took them: through a share it may not.
    fn write_twice(&self) -> bool {
        let path = self.root.join("twice");
        fs::write(&path, "1").unwrap();
        let first = dates(&path);
        // Where only the dates tell, the file is one written a moment ago, however long it takes.
        let _now = freeze_clock(first.written);
        let held = self.checked("twice");
        fs::write(&path, "2").unwrap();
        put_back(&path, first);
        let same = dates(&path) == first;
        let deletion = self.platform.delete(held, &mut |_| true);
        assert!(
            matches!(deletion, Err(Failure::Other(_))),
            "{deletion:?}, with the same date: {same}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"2");
        same
    }
}

/// Windows refuses the question if this is not on a multiple of 4 bytes, which its own type does
/// not say.
#[repr(C, align(4))]
struct Versions(READ_FILE_USN_DATA);

/// What the disk answers for the last entry of a file in its journal: the version of the entry
/// and its number.
fn last_entry(path: &Path, versions: Option<&Versions>) -> io::Result<(u16, u64)> {
    let mut entry = [0u64; 128];
    let file = open_to_ask(path);
    control(&file, FSCTL_READ_FILE_USN_DATA, versions, &mut entry)?;
    let version = (entry[0] >> 32) as u16;
    // After the length and version, and two ids of 8 or 16 bytes.
    Ok((version, entry[if version == 2 { 3 } else { 5 }]))
}

/// Nothing is deleted but what the test has just made on the disk made for it, in a folder that
/// was not there.
#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn deletes_for_good_on_every_file_system() {
    let (root, volume) = drive();
    let system = volume.file_system.as_str();
    let base = root.join("doomed");
    new_folder(&base);
    let folder = base.join("here");
    new_folder(&folder);
    let doomed = Doomed::new(&folder, &folder);
    let has_links = ["NTFS", "ReFS"].contains(&system);
    if has_links {
        create_journal();
        let written = base.join("written");
        fs::write(&written, "text").unwrap();
        let versions = Versions(READ_FILE_USN_DATA {
            MinMajorVersion: 2,
            MaxMajorVersion: 3,
        });
        let (plain, asked) = (
            last_entry(&written, None),
            last_entry(&written, Some(&versions)),
        );
        println!("{system}: entry in the journal: {plain:?}, version 3 allowed: {asked:?}");
        let number = plain.unwrap().1;
        assert!(number > 0 && asked.unwrap().1 == number);
        fs::hard_link(folder.join(r"item\read-only"), base.join("other name")).unwrap();
        new_folder(&base.join("target"));
        fs::write(base.join(r"target\file"), "kept").unwrap();
        junction(&folder.join(r"item\sub\link"), &base.join("target"));
    }
    let lifted = doomed.check(true);
    println!("{system}: read-only was lifted: {lifted}");
    match system {
        "NTFS" => assert!(!lifted),
        "FAT32" | "exFAT" => assert!(lifted),
        _ => {}
    }
    if has_links {
        assert!(is_read_only(&base.join("other name")));
        assert_eq!(fs::read(base.join("other name")).unwrap(), b"read-only");
        assert_eq!(fs::read(base.join(r"target\file")).unwrap(), b"kept");
    }

    // One just written goes only if the journal could tell that it was written once more.
    let fresh = folder.join("fresh");
    fs::write(&fresh, "text").unwrap();
    if !has_links {
        let date = fs::metadata(&fresh).unwrap().modified().unwrap();
        let ahead = date.duration_since(SystemTime::now());
        println!("{system}: the date of a new file is ahead: {ahead:?}");
        let deletion = doomed.delete("fresh", |_| true);
        assert!(matches!(deletion, Err(Failure::Other(_))), "{deletion:?}");
        assert_eq!(fs::read(&fresh).unwrap(), b"text");
        // The four seconds count from its date.
        thread::sleep(Duration::from_millis(4_100) + ahead.unwrap_or_default());
    }
    assert_eq!(doomed.delete("fresh", |_| true), Ok(Deletion::Whole));
    assert!(!is_listed(&fresh));

    // Somebody who only asks about a file can keep its name there for a while.
    fs::write(folder.join("asked"), "text").unwrap();
    make_old(&folder.join("asked"));
    let asking = open_to_ask(folder.join("asked"));
    let deletion = doomed.delete("asked", |_| true).unwrap();
    let listed = is_listed(&folder.join("asked"));
    println!("{system}: {deletion:?} while a program asks about the file, listed: {listed}");
    assert_eq!(deletion == Deletion::Whole, !listed);
    drop(asking);
    assert!(!is_listed(&folder.join("asked")));

    // The same through a share, where Windows may not know all it does on a disk of its own.
    if !has_links {
        return;
    }
    let shared = base.join("shared");
    new_folder(&shared);
    let name = "gigasift-doomed";
    let _share = Alias::new(
        "net",
        &[
            "share",
            &format!("{name}={}", shared.display()),
            "/grant:everyone,full",
        ],
        ["share", name, "/delete", "/y"],
    );
    let doomed = Doomed::new(&shared, Path::new(&format!(r"\\localhost\{name}")));
    let other = base.join("other name of a shared file");
    fs::hard_link(shared.join(r"item\read-only"), &other).unwrap();
    let lifted = doomed.check(false);
    assert!(is_read_only(&other));
    assert_eq!(fs::read(&other).unwrap(), b"read-only");
    println!("{system}, shared: read-only was lifted: {lifted}");
}

/// Two names that differ only in case, where the file system lets a folder keep both: what is
/// opened for one is never the other. Told in the log of the job, for each file system.
#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn names_that_differ_only_in_case_are_never_taken_for_one_another() {
    let (root, volume) = drive();
    let folder = root.join("names by case");
    let cs = folder.join("cs");
    fs::create_dir_all(&cs).unwrap();
    let told = Command::new("fsutil")
        .args(["file", "setCaseSensitiveInfo"])
        .arg(&cs)
        .arg("enable")
        .status()
        .unwrap();
    let files = [("Makefile", "upper"), ("makefile", "the lower one")];
    for (name, content) in files {
        fs::write(cs.join(name), content).unwrap();
    }
    let two = fs::read_dir(&cs).unwrap().count() == 2;
    let system = &volume.file_system;
    println!("{system}: fsutil {told}, two files {two}");
    assert_eq!(two, told.success());
    // Where the property is kept, it was really set.
    assert!(two || !matches!(system.as_str(), "NTFS" | "ReFS"));
    if !two {
        fs::remove_dir_all(&folder).unwrap();
        return;
    }
    let name = "gigasift-case";
    let made = Alias::new(
        "net",
        &["share", &format!("{name}={}", folder.display())],
        ["share", name, "/delete", "/y"],
    );
    let share = PathBuf::from(format!(r"\\localhost\{name}"));
    for (way, path, exact) in [
        ("directly", &folder, true),
        ("through a share", &share, false),
    ] {
        let scan = walk(path, &volume);
        let platform =
            WinPlatform::new(path, &scan.tree, scan.meta.volume_id, scan.method).unwrap();
        let root_name = scan.tree.name(scan.tree.root());
        for (name, content) in files {
            let found = platform
                .open(&[root_name, b"cs", name.as_bytes()])
                .and_then(|held| platform.state(&held));
            println!("{system}, {way}, {name}: {found:?}");
            match found {
                Ok(state) if exact => {
                    assert_eq!(state.logical, content.len() as u64, "{way}, {name}")
                }
                // Windows refuses to say through a share which of the two is meant.
                Err(Failure::Other(why)) if !exact => {
                    assert!(why.contains("os error 442"), "{way}, {name}: {why}")
                }
                other => panic!("{way}, {name}: {other:?}"),
            }
        }
    }
    drop(made);
    // The disk is that of the other tests too, which know what is on it.
    fs::remove_dir_all(&folder).unwrap();
}

/// Why the tag of an entry is asked only where its attributes show a reparse point.
#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn exfat_refuses_to_tell_the_tag_of_a_reparse_point() {
    let (root, volume) = drive();
    assert_eq!(volume.file_system, "exFAT");
    let path = root.join("no reparse point");
    fs::write(&path, "x").unwrap();
    let file = open_to_ask(&path);
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: the handle is open and `tag` is writable for the size passed.
    let told = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut tag).cast(),
            size_of_val(&tag) as u32,
        )
    };
    let error = io::Error::last_os_error();
    println!("asked for the tag: {told}, {error}");
    drop(file);
    // The disk is that of the other tests too, which know what is on it.
    fs::remove_file(&path).unwrap();
    assert_eq!(told, 0);
}

/// A volume mounted in a folder, whatever its name holds, until this is dropped.
struct MountedAs(Vec<u16>);

impl MountedAs {
    fn new(mut root: OsString) -> Self {
        drive();
        root.push("\\");
        let root = wide(root);
        let volume = wide(expected("GIGASIFT_TEST_VOLUME"));
        // SAFETY: both names are null-terminated.
        done(unsafe { SetVolumeMountPointW(root.as_ptr(), volume.as_ptr()) });
        Self(root)
    }
}

impl Drop for MountedAs {
    fn drop(&mut self) {
        // SAFETY: the name is null-terminated.
        unsafe { DeleteVolumeMountPointW(self.0.as_ptr()) };
    }
}

/// The test disk without its letter, which it gets back when this is dropped.
struct Unlettered(Vec<u16>);

impl Unlettered {
    fn new(letter: &Path) -> Self {
        assert_eq!(drive().0, letter);
        let letter = wide(letter);
        // SAFETY: the name is null-terminated.
        done(unsafe { DeleteVolumeMountPointW(letter.as_ptr()) });
        Self(letter)
    }
}

impl Drop for Unlettered {
    fn drop(&mut self) {
        let volume = wide(expected("GIGASIFT_TEST_VOLUME"));
        // SAFETY: both names are null-terminated.
        done(unsafe { SetVolumeMountPointW(self.0.as_ptr(), volume.as_ptr()) });
    }
}

/// That the path, as typed, is found as `item`, to be scanned from `root`, and is in that scan.
#[track_caller]
fn assert_typed(volume: &Volume, typed: &Path, root: &Path, item: &Path) {
    let (found, failed) = roots(&[typed.to_path_buf()]);
    assert!(failed.is_empty(), "{}: {failed:?}", volume.file_system);
    let expected = Located {
        root: root.to_path_buf(),
        items: vec![item.to_path_buf()],
    };
    // Paths that differ in case are equal to the standard library on no system, but say so.
    let text = |found: &Located| format!("{found:?}");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(text(&found[0]), text(&expected), "{}", volume.file_system);
    let tree = walk(&found[0].root, volume).tree;
    assert!(node(&tree, &found[0].items[0]).is_some(), "{found:?}");
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn typed_paths_are_found_on_every_file_system() {
    let (root, volume) = drive();
    let folder = root.join("typed paths");
    let sub = folder.join("Some Folder");
    fs::create_dir_all(&sub).unwrap();
    let file = sub.join("Read Me.txt");
    let at_root = root.join("At The Root.txt");
    fs::write(&file, "content").unwrap();
    fs::write(&at_root, "content").unwrap();
    let upper = |path: &Path| PathBuf::from(path.to_str().unwrap().to_uppercase());
    let lower = |path: &Path| PathBuf::from(path.to_str().unwrap().to_lowercase());

    assert_typed(&volume, &upper(&file), &sub, &file);
    assert_typed(&volume, &lower(&at_root), &root, &at_root);

    // A mount folder whose name is no text, beside the one that it would become as text.
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let real = fs::canonicalize(temporary.path()).unwrap();
    let real = PathBuf::from(real.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let half: Vec<u16> = "mount-".encode_utf16().chain([0xD800]).collect();
    let mount = real.join(OsString::from_wide(&half));
    let decoy = real.join("mount-\u{FFFD}");
    fs::create_dir(&mount).unwrap();
    fs::create_dir_all(decoy.join(r"typed paths\Some Folder")).unwrap();
    fs::write(decoy.join(r"typed paths\Some Folder\Read Me.txt"), "decoy").unwrap();
    let mounted = MountedAs::new(mount.clone().into_os_string());
    let through = mount.join(r"typed paths\some folder\read me.txt");

    // With a letter the volume is told by it, however it was reached.
    assert_typed(&volume, &through, &sub, &file);
    let (found, failed) = roots(std::slice::from_ref(&mount));
    assert!(found.is_empty(), "{found:?}");
    let why = failed[0]
        .1
        .get_ref()
        .and_then(|why| why.downcast_ref::<Refusal>());
    assert_eq!(why, Some(&Refusal::MountedVolume), "{failed:?}");

    let unlettered = Unlettered::new(&root);
    let inside = mount.join("typed paths").join("Some Folder");
    assert_typed(&volume, &through, &inside, &inside.join("Read Me.txt"));
    let mut top = mount.clone().into_os_string();
    top.push("\\");
    let typed = mount.join("at the root.txt");
    assert_typed(
        &volume,
        &typed,
        Path::new(&top),
        &mount.join("At The Root.txt"),
    );
    drop(unlettered);
    drop(mounted);

    // The disk is that of the other tests too, which know what is on it.
    fs::remove_dir_all(&folder).unwrap();
    fs::remove_file(&at_root).unwrap();
}
