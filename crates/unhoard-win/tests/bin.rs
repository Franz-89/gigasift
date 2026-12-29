//! How the Recycle Bin of Windows behaves, found out on virtual disks that CI creates and
//! throws away. What is found is written in `docs/recycle-bin.md`.
//!
//! Every deletion happens in a process of its own (`worker`), as the Shell keeps settings in
//! memory and may wait for an answer to a window that nobody sees.

#![cfg(windows)]

#[path = "support/ci_disk.rs"]
mod ci_disk;
#[allow(dead_code, reason = "other tests use the rest")]
#[path = "support/junction.rs"]
mod junction;
#[path = "bin/operate.rs"]
mod operate;
#[path = "bin/ours.rs"]
mod ours;
#[path = "support/setup.rs"]
mod setup;
#[path = "support/standard_user.rs"]
mod standard_user;
#[path = "support/view.rs"]
mod view;

use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::fmt::{self, Display};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::mem::{self, offset_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, ptr, slice};

use unhoard_win::volume::{is_elevated, volume_of};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree,
};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SHEmptyRecycleBinW,
    SHQUERYRBINFO, SHQueryRecycleBinW, SIGDN_DESKTOPABSOLUTEPARSING,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, implement};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, FileRenameInformation, NtCreateFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_BAD_PATHNAME, ERROR_CANT_RESOLVE_FILENAME,
    ERROR_DIR_NOT_EMPTY, ERROR_INVALID_FUNCTION, ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER,
    ERROR_NO_MORE_FILES, ERROR_SHARING_VIOLATION, LocalFree, OBJ_CASE_INSENSITIVE,
    RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, OWNER_SECURITY_INFORMATION,
    SetFileSecurityW,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FileBasicInfo, FileDispositionInfo,
    FileDispositionInfoEx, FileFullDirectoryInfo, FileRenameInfo, FileRenameInfoEx,
    GetDiskFreeSpaceExW, GetDriveTypeW, GetFileInformationByHandle, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW, READ_CONTROL, SYNCHRONIZE, SetFileInformationByHandle, VOLUME_NAME_DOS,
    VOLUME_NAME_GUID,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, RRF_RT_REG_DWORD, RegDeleteKeyValueW,
    RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};

use crate::ci_disk::{done, drive, expected, text, wide};
use crate::junction::{junction, set_junction};
use crate::standard_user::{restricted_token, run_with_token};
use crate::view::View;

const NO_WINDOWS: u32 = 0x4 | 0x10 | 0x200 | 0x400;
const NUKE_WARNING: u32 = 0x4000;
const RECYCLE_ON_DELETE: u32 = 0x8_0000;
const USUAL: u32 = NO_WINDOWS | RECYCLE_ON_DELETE;
const TSF_DELETE_RECYCLE_IF_POSSIBLE: u32 = 0x80;
const E_ABORT: u32 = 0x8000_4004;
const E_FAIL: u32 = 0x8000_4005;
/// `ERROR_PATH_NOT_FOUND` as an `HRESULT`.
const ERROR_NO_BIN: u32 = 0x8007_0003;
/// What `PostDeleteItem` is told of a folder that is gone through piece by piece.
const PIECE_BY_PIECE: u32 = 0x0027_0003;

const BIT_BUCKET: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket";
const POLICIES: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
const MB: u64 = 1 << 20;
const ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const NO_DELETE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

// The settings of the Bin.

fn set(hive: HKEY, key: &str, name: &str, value: u32) {
    // SAFETY: the names are null-terminated and the value is readable for its size.
    let error = unsafe {
        RegSetKeyValueW(
            hive,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            REG_DWORD,
            (&raw const value).cast(),
            4,
        )
    };
    assert_eq!(error, 0, "{key} {name}");
}

fn get(hive: HKEY, key: &str, name: &str) -> Option<u32> {
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: the names are null-terminated and the value is writable for its size.
    let error = unsafe {
        RegGetValueW(
            hive,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (error == 0).then_some(value)
}

fn forget(hive: HKEY, key: &str, name: &str) {
    // SAFETY: the names are null-terminated.
    unsafe { RegDeleteKeyValueW(hive, wide(key).as_ptr(), wide(name).as_ptr()) };
}

fn volume_key() -> String {
    let name = expected("UNHOARD_TEST_VOLUME");
    let guid = &name[name.find('{').unwrap()..=name.find('}').unwrap()];
    format!(r"{BIT_BUCKET}\Volume\{guid}")
}

fn set_volume(name: &str, value: u32) {
    set(HKEY_CURRENT_USER, &volume_key(), name, value);
}

/// Runs a script of Windows PowerShell. `None` if it did not end by itself: then a window waits
/// for an answer.
fn answer(script: &str, argument: &str, seconds: u64) -> Option<String> {
    let text = attempt(script, argument, seconds)?;
    Some(text.unwrap_or_else(|text| panic!("{script}: {text}")))
}

/// The same for a script that may fail, or take its process down.
fn attempt(script: &str, argument: &str, seconds: u64) -> Option<Result<String, String>> {
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("UNHOARD_ARGUMENT", argument)
        // The one of PowerShell 7, which runs these tests, hides the modules of this one.
        .env_remove("PSModulePath")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let text = read_all(child.stdout.take().unwrap());
    let status = wait(&mut child, seconds)?;
    let text = text.join().unwrap().trim().to_owned();
    Some(if status.success() {
        Ok(text)
    } else {
        Err(text)
    })
}

fn powershell(script: &str, argument: &str) -> String {
    answer(script, argument, 120).unwrap()
}

fn read_all(mut output: impl Read + Send + 'static) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut text = Vec::new();
        output.read_to_end(&mut text).unwrap();
        String::from_utf8_lossy(&text).into_owned()
    })
}

/// Waits for the end of a process of ours, and ends it when the time is over.
fn wait(child: &mut Child, seconds: u64) -> Option<ExitStatus> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(seconds) {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    None
}

/// The owner and the access list, as they are on the disk: other calls, `Get-Acl` included, work
/// the inheritance out again from the folder around.
fn access(path: &Path) -> String {
    access_of(&hold(path, READ_CONTROL, ALL).unwrap())
}

/// [`access`] of what is open with at least `READ_CONTROL`.
fn access_of(file: &File) -> String {
    let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut buffer = [0u64; 512];
    let descriptor = buffer.as_mut_ptr().cast();
    let mut text = ptr::null_mut();
    let mut needed = 0;
    // SAFETY: the buffer is aligned and writable for the size passed, and the text that Windows
    // allocates is null-terminated and freed once copied.
    unsafe {
        let size = size_of_val(&buffer) as u32;
        done(GetKernelObjectSecurity(
            file.as_raw_handle(),
            what,
            descriptor,
            size,
            &mut needed,
        ));
        done(ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            what,
            &mut text,
            ptr::null_mut(),
        ));
        let copy = PCWSTR(text).to_string().unwrap();
        LocalFree(text.cast());
        copy
    }
}

// The disk and what is on it.

struct Disk {
    root: PathBuf,
    file_system: String,
    total: u64,
    made: Cell<u32>,
}

impl Disk {
    /// With the settings of a disk never seen before and nothing in its Bin.
    fn new() -> Self {
        let (root, volume) = drive();
        let disk = Self {
            root,
            file_system: volume.file_system,
            total: volume.total,
            made: Cell::new(0),
        };
        // A test that failed may have left one that is not sound.
        if there(&disk.bin()) {
            remove(&disk.bin());
        }
        disk.reset();
        disk
    }

    fn reset(&self) {
        // SAFETY: the name is null-terminated.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(volume_key()).as_ptr()) };
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for name in ["NoRecycleFiles", "RecycleBinSize"] {
                forget(hive, POLICIES, name);
            }
        }
        self.wipe();
    }

    fn wipe(&self) {
        for folder in self.bin_folders() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.file_name().unwrap().to_str().unwrap().starts_with('$') {
                    remove(&path);
                }
            }
        }
        assert_eq!(self.entries().len(), 0);
    }

    fn fact(&self, text: impl Display) {
        println!("FACT {} | {text}", self.file_system);
    }

    /// A folder of its own for each experiment.
    fn folder(&self) -> PathBuf {
        loop {
            self.made.set(self.made.get() + 1);
            let name = format!("{}-{}", std::process::id(), self.made.get());
            let path = self.root.join(name);
            match fs::create_dir(&path) {
                Ok(()) => return path,
                // Windows uses the numbers of processes again.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("{path:?}: {error}"),
            }
        }
    }

    fn bin(&self) -> PathBuf {
        self.root.join("$RECYCLE.BIN")
    }

    /// `$RECYCLE.BIN` and the folders in it that belong to a user.
    fn bin_folders(&self) -> Vec<PathBuf> {
        let Ok(list) = fs::read_dir(self.bin()) else {
            return Vec::new();
        };
        let users = list.map(|entry| entry.unwrap().path()).filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("S-")
        });
        std::iter::once(self.bin()).chain(users).collect()
    }

    /// Where the things of this user go.
    fn user_folder(&self) -> PathBuf {
        let mut folders = self.bin_folders();
        let count = if self.file_system == "exFAT" { 1 } else { 2 };
        assert_eq!(folders.len(), count, "{folders:?}");
        folders.pop().unwrap()
    }

    /// Everything in the Bin that has a readable card.
    fn entries(&self) -> Vec<Entry> {
        let mut entries = Vec::new();
        for folder in self.bin_folders() {
            for file in fs::read_dir(folder).unwrap() {
                let card = file.unwrap().path();
                let name = card.file_name().unwrap().to_str().unwrap();
                let Some(rest) = name.strip_prefix("$I") else {
                    continue;
                };
                let content = card.with_file_name(format!("$R{rest}"));
                if let Some(entry) = Entry::read(card, content) {
                    entries.push(entry);
                }
            }
        }
        entries
    }

    /// Where these files, by their original paths, are now.
    fn fate(&self, files: &[PathBuf]) -> Fate {
        let entries = self.entries();
        let mut fate = Fate::default();
        for file in files {
            let below = |entry: &Entry| {
                let rest = file.to_str().unwrap().strip_prefix(&entry.original)?;
                let mut path = entry.content.clone().into_os_string();
                path.push(rest);
                (rest.is_empty() || rest.starts_with('\\')).then_some(PathBuf::from(path))
            };
            if there(file) {
                fate.left += 1;
            } else if entries.iter().filter_map(below).any(|path| there(&path)) {
                fate.bin += 1;
            } else {
                fate.gone += 1;
            }
        }
        fate
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
struct Fate {
    left: u32,
    bin: u32,
    gone: u32,
}

impl Fate {
    fn left(count: u32) -> Self {
        Self {
            left: count,
            ..Self::default()
        }
    }

    fn in_bin(count: u32) -> Self {
        Self {
            bin: count,
            ..Self::default()
        }
    }

    fn gone(count: u32) -> Self {
        Self {
            gone: count,
            ..Self::default()
        }
    }
}

/// The same path without the limit of 260 characters.
fn long(path: &Path) -> PathBuf {
    let text = path.to_str().unwrap();
    if text.starts_with(r"\\") {
        path.to_path_buf()
    } else {
        PathBuf::from(format!(r"\\?\{text}"))
    }
}

/// Counted as there whenever it is not known to be missing.
fn there(path: &Path) -> bool {
    match fs::symlink_metadata(long(path)) {
        Ok(_) => true,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

fn remove(path: &Path) {
    let text = long(path);
    let kind = fs::symlink_metadata(&text).unwrap().file_type();
    if kind.is_symlink() {
        fs::remove_dir(&text)
            .or_else(|_| fs::remove_file(&text))
            .unwrap();
        return;
    }
    let folder = kind.is_dir();
    let args: &[&str] = if folder {
        &["/d", "/c", "rd", "/s", "/q"]
    } else {
        &["/d", "/c", "del", "/f", "/q", "/a"]
    };
    Command::new("cmd").args(args).arg(&text).output().unwrap();
    if there(path) {
        let _ = Command::new("icacls")
            .arg(path)
            .args(["/reset", "/t", "/c", "/q"])
            .output();
        Command::new("cmd").args(args).arg(&text).output().unwrap();
    }
    assert!(!there(path), "{}", path.display());
}

/// One entry of the Bin, read from its card (`$I`).
#[derive(Clone, Debug)]
struct Entry {
    card: PathBuf,
    content: PathBuf,
    version: u64,
    size: u64,
    deleted: u64,
    original: String,
    bytes: usize,
}

impl Entry {
    fn read(card: PathBuf, content: PathBuf) -> Option<Self> {
        let bytes = fs::read(&card).ok()?;
        let number = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
        let length = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?);
        let units: Vec<u16> = bytes[28..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|unit| u16::from_le_bytes(*unit))
            .collect();
        let units = units.get(..length as usize)?;
        let (last, name) = units.split_last()?;
        Some(Self {
            version: number(0)?,
            size: number(8)?,
            deleted: number(16)?,
            original: (*last == 0).then(|| String::from_utf16_lossy(name))?,
            bytes: bytes.len(),
            card,
            content,
        })
    }
}

fn file(path: impl AsRef<Path>, size: u64) -> PathBuf {
    let path = path.as_ref();
    let file = File::create_new(long(path)).unwrap_or_else(|error| panic!("{path:?}: {error}"));
    file.set_len(size).unwrap();
    path.to_path_buf()
}

fn directory(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    fs::create_dir(long(path)).unwrap_or_else(|error| panic!("{path:?}: {error}"));
    path.to_path_buf()
}

fn hold(path: &Path, access: u32, share: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(long(path))
}

/// The folder itself, held so that nobody renames it. `None` for a file, a junction or a link.
fn real_folder(path: &Path) -> Option<File> {
    let held = hold(path, FILE_LIST_DIRECTORY, NO_DELETE).unwrap();
    let attributes = held.metadata().unwrap().file_attributes();
    let kind = attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT);
    (kind == FILE_ATTRIBUTE_DIRECTORY).then_some(held)
}

/// Where the opened item is, whatever way led to it: an error if its volume is mounted nowhere.
fn real_place(item: &File) -> io::Result<PathBuf> {
    let path = final_path(item, VOLUME_NAME_DOS)?;
    Ok(PathBuf::from(path.strip_prefix(r"\\?\").unwrap()))
}

fn final_path(item: &File, form: u32) -> io::Result<String> {
    let mut buffer = [0u16; 2048];
    // SAFETY: `buffer` is writable for the length passed.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            item.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            form,
        )
    };
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    assert!((length as usize) < buffer.len());
    Ok(text(&buffer))
}

fn trace_told(when: &str, item: &Path) {
    let grip = hold(item, FILE_READ_ATTRIBUTES, ALL).unwrap();
    eprintln!("TRACE {when}: {:?}", real_place(&grip).map(drop));
}

/// Waits until Windows tells this very path for the item, and returns how many ms that took.
fn until_told(item: &Path) -> u128 {
    let grip = hold(item, FILE_READ_ATTRIBUTES, ALL).unwrap();
    let start = Instant::now();
    loop {
        match real_place(&grip) {
            Ok(told) if told == item => return start.elapsed().as_millis(),
            Ok(told) => panic!("{told:?}"),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::NotFound),
        }
        assert!(start.elapsed() < Duration::from_secs(60), "no path told");
        thread::sleep(Duration::from_millis(10));
    }
}

/// The drive letter or folder where the volume of this place is mounted.
fn root_of(place: &Path) -> PathBuf {
    let mut root = [0u16; 512];
    // SAFETY: the path is null-terminated and `root` is writable for the length passed.
    done(unsafe { GetVolumePathNameW(wide(place).as_ptr(), root.as_mut_ptr(), root.len() as u32) });
    PathBuf::from(text(&root))
}

fn code(error: &io::Error) -> u32 {
    error.raw_os_error().unwrap() as u32
}

fn id(path: &Path) -> u64 {
    identity(&hold(path, FILE_READ_ATTRIBUTES, ALL).unwrap()).1
}

/// The volume of the opened item and its number there.
fn identity(file: &File) -> (u32, u64) {
    // SAFETY: every bit pattern is valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { mem::zeroed() };
    // SAFETY: `info` is writable for its size.
    let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    assert_ne!(read, 0, "{}", io::Error::last_os_error());
    let number = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    (info.dwVolumeSerialNumber, number)
}

// The process that deletes.

/// What the sink does about the first item it is asked about, before it answers.
fn meddle(rule: &str) {
    let (what, path) = rule.split_once('=').unwrap_or((rule, ""));
    match what {
        "off" => set_volume("NukeOnDelete", 1),
        "shrink" => set_volume("MaxCapacity", 1),
        "policy" => set(HKEY_CURRENT_USER, POLICIES, "NoRecycleFiles", 1),
        "grow" => drop(file(path, 30 * MB)),
        "resize" => OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| file.set_len(30 * MB))
            .unwrap(),
        "deepen" => drop(deep(Path::new(path), 3)),
        "" | "refuse" | "never" => {}
        _ => panic!("{rule}"),
    }
}

#[implement(IFileOperationProgressSink)]
struct Sink {
    rules: Vec<String>,
    asked: AtomicBool,
}

fn name_of(item: Ref<IShellItem>) -> String {
    let Some(item) = item.as_ref() else {
        return "-".to_owned();
    };
    // SAFETY: the name is freed once copied.
    unsafe {
        match item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) {
            Ok(name) => {
                let text = name.to_string().unwrap();
                CoTaskMemFree(Some(name.0.cast()));
                text
            }
            Err(error) => format!("?{:08x}", error.code().0),
        }
    }
}

impl Sink {
    fn has(&self, rule: &str) -> bool {
        self.rules.iter().any(|have| have == rule)
    }
}

type Answer = windows::core::Result<()>;

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> Answer {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Answer {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, item: Ref<IShellItem>, _: &PCWSTR) -> Answer {
        println!("EV\tother\trename {}", name_of(item));
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Answer {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, item: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Answer {
        println!("EV\tother\tmove {}", name_of(item));
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Answer {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, item: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Answer {
        println!("EV\tother\tcopy {}", name_of(item));
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Answer {
        Ok(())
    }
    fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> Answer {
        let recycles = flags & TSF_DELETE_RECYCLE_IF_POSSIBLE != 0;
        println!("EV\tpre\t{flags:x}\t{}", name_of(item));
        if !self.asked.swap(true, Ordering::Relaxed) {
            for rule in &self.rules {
                meddle(rule);
            }
        }
        let refused = self.has("never") || self.has("refuse") && !recycles;
        if refused {
            return Err(HRESULT(E_ABORT as i32).into());
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        flags: u32,
        item: Ref<IShellItem>,
        result: HRESULT,
        new: Ref<IShellItem>,
    ) -> Answer {
        println!(
            "EV\tpost\t{flags:x}\t{}\t{:x}\t{}",
            name_of(item),
            result.0,
            name_of(new)
        );
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Answer {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> Answer {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Answer {
        Ok(())
    }
    fn ResetTimer(&self) -> Answer {
        Ok(())
    }
    fn PauseTimer(&self) -> Answer {
        Ok(())
    }
    fn ResumeTimer(&self) -> Answer {
        Ok(())
    }
}

/// Whether the path leads to the disk made for the tests, by whatever way.
fn on_test_disk(root: &Path, path: &Path) -> bool {
    let folder = fs::canonicalize(long(path.parent().unwrap())).unwrap();
    let folder = folder.to_str().unwrap().to_ascii_uppercase();
    let letter = root.to_str().unwrap().chars().next().unwrap();
    folder.starts_with(&format!(r"\\?\{letter}:\"))
        || folder.starts_with(&format!(r"\\?\UNC\LOCALHOST\{letter}$\"))
}

fn delete(root: &Path, path: &Path, flags: u32, rules: &[String]) {
    assert!(on_test_disk(root, path), "{}", path.display());
    let sink: IFileOperationProgressSink = Sink {
        rules: rules.to_vec(),
        asked: AtomicBool::new(false),
    }
    .into();
    // SAFETY: COM is initialised on this thread and every pointer outlives its call.
    let (result, aborted) = unsafe {
        let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).unwrap();
        operation
            .SetOperationFlags(FILEOPERATION_FLAGS(flags))
            .unwrap();
        let name = HSTRING::from(path.as_os_str());
        let item: IShellItem = match SHCreateItemFromParsingName(&name, None) {
            Ok(item) => item,
            Err(error) => {
                println!("EV\tdone\t{:x}\tno item", error.code().0);
                return;
            }
        };
        operation.DeleteItem(&item, &sink).unwrap();
        let result = operation.PerformOperations();
        let aborted = operation.GetAnyOperationsAborted().unwrap().as_bool();
        (result.map_or_else(|error| error.code().0, |()| 0), aborted)
    };
    println!("EV\tdone\t{result:x}\t{aborted}");
}

/// Not a test: what `shell` starts. One command for each line of `UNHOARD_BIN_JOB`.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn worker() {
    let (root, _) = drive();
    let Ok(job) = env::var("UNHOARD_BIN_JOB") else {
        return;
    };
    let mut flags = USUAL;
    let mut rules = Vec::new();
    let mut threads = COINIT_APARTMENTTHREADED;
    let mut started = false;
    for line in job.lines() {
        let (command, rest) = line.split_once('\t').unwrap_or((line, ""));
        if command == "threads" {
            threads = COINIT_MULTITHREADED;
            continue;
        }
        if !started {
            // SAFETY: the thread is used for nothing else.
            unsafe { CoInitializeEx(None, threads) }.unwrap();
            started = true;
        }
        match command {
            "flags" => flags = u32::from_str_radix(rest, 16).unwrap(),
            "rules" => rules = rest.split(',').map(str::to_owned).collect(),
            "delete" => delete(&root, Path::new(rest), flags, &rules),
            "volume" => {
                let (name, value) = rest.split_once('=').unwrap();
                set_volume(name, value.parse().unwrap());
            }
            "query" => {
                let mut info = SHQUERYRBINFO {
                    cbSize: size_of::<SHQUERYRBINFO>() as u32,
                    ..Default::default()
                };
                let at = if rest.is_empty() {
                    &root
                } else {
                    Path::new(rest)
                };
                let name = HSTRING::from(at.as_os_str());
                // SAFETY: `info` is writable and knows its size.
                let result = unsafe { SHQueryRecycleBinW(&name, &mut info) };
                let error = result.map_or_else(|error| error.code().0, |()| 0);
                let (items, size) = (info.i64NumItems, info.i64Size);
                println!("EV\tquery\t{items}\t{size}\t{error:x}");
            }
            "wait" => thread::sleep(Duration::from_secs(rest.parse().unwrap())),
            "empty" => {
                let name = HSTRING::from(root.as_os_str());
                // SAFETY: the name is null-terminated; no window, progress or sound.
                let result = unsafe { SHEmptyRecycleBinW(None, &name, 7) };
                println!("EV\tother\tempty {:?}", result.err());
            }
            _ => panic!("{line}"),
        }
    }
    println!("EV\tend");
}

#[derive(Clone, Debug)]
struct Asked {
    after: bool,
    flags: u32,
    path: String,
    result: u32,
    new: String,
}

impl Asked {
    fn recycles(&self) -> bool {
        self.flags & TSF_DELETE_RECYCLE_IF_POSSIBLE != 0
    }
}

#[derive(Default, Debug)]
struct Report {
    asked: Vec<Asked>,
    done: Vec<(u32, String)>,
    other: Vec<String>,
    /// How many entries, their size and the error.
    query: Vec<(u64, u64, u32)>,
    /// It had to be ended: most likely a window waits for an answer.
    hung: bool,
}

impl Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for asked in self.asked.iter().take(8) {
            let sign = if asked.recycles() { '+' } else { '-' };
            let name = asked.path.rsplit('\\').next().unwrap();
            let name: String = name.chars().take(12).collect();
            if asked.after {
                let new = if asked.new == "-" { "" } else { ">bin" };
                write!(f, "post{sign}{:x}{new} ", asked.result)?;
            } else {
                write!(f, "pre{sign}({name}) ")?;
            }
        }
        if self.asked.len() > 8 {
            write!(f, "..{} ", self.asked.len())?;
        }
        for (result, aborted) in self.done.iter().take(4) {
            write!(f, "={result:x},{aborted} ")?;
        }
        for other in self.other.iter().take(4) {
            write!(f, "[{other}] ")?;
        }
        if self.hung {
            write!(f, "HUNG")?;
        }
        Ok(())
    }
}

/// Runs the commands in a new process.
fn shell(commands: &[String]) -> Report {
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["worker", "--exact", "--ignored", "--nocapture"])
        .env("UNHOARD_BIN_JOB", commands.join("\n"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let reader = read_all(child.stdout.take().unwrap());
    let waits = commands.iter().any(|line| line.starts_with("wait"));
    let status = wait(&mut child, if waits { 60 } else { 15 });
    let mut report = Report {
        hung: status.is_none(),
        ..Report::default()
    };
    let text = reader.join().unwrap();
    if let Some(status) = status {
        assert!(status.success() && text.contains("EV\tend"), "{text}");
    }
    for line in text.lines() {
        let Some(at) = line.find("EV\t") else {
            continue;
        };
        let fields: Vec<&str> = line[at..].split('\t').collect();
        let hex = |at: usize| u32::from_str_radix(fields[at], 16).unwrap();
        match fields[1] {
            "pre" | "post" => report.asked.push(Asked {
                after: fields[1] == "post",
                flags: hex(2),
                path: fields[3].to_owned(),
                result: fields.get(4).map_or(0, |_| hex(4)),
                new: fields.get(5).unwrap_or(&"-").to_string(),
            }),
            "done" => report.done.push((hex(2), fields[3].to_owned())),
            "query" => report.query.push((
                fields[2].parse().unwrap(),
                fields[3].parse().unwrap(),
                hex(4),
            )),
            "other" => report.other.push(fields[2].to_owned()),
            _ => {}
        }
    }
    report
}

fn recycle(path: &Path, flags: u32, rules: &str) -> Report {
    shell(&[
        format!("flags\t{flags:x}"),
        format!("rules\t{rules}"),
        format!("delete\t{}", path.display()),
    ])
}

// Moving to the Bin without the Shell.

/// Moves what the handle has open, and nothing else, to a name that must be free.
fn rename(item: &File, target: &Path) -> io::Result<()> {
    // The class every file system takes: exFAT knows no other.
    rename_as(item, FileRenameInfo, 0, None, &long(target))
}

fn rename_as(
    item: &File,
    class: i32,
    flags: u64,
    root: Option<&File>,
    target: &Path,
) -> io::Result<()> {
    let info = rename_info(flags, root, target.as_os_str());
    let size = size_of_val(&info[..]) as u32;
    // SAFETY: the buffer is aligned and readable for its size.
    let renamed = unsafe {
        SetFileInformationByHandle(item.as_raw_handle(), class, info.as_ptr().cast(), size)
    };
    if renamed == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Moves what the handle has open into the open folder, under a name that must be free: no path is
/// followed. Windows offers this only below Win32.
fn rename_into(item: &File, folder: &File, name: &str) -> io::Result<()> {
    let info = rename_info(0, Some(folder), name.as_ref());
    let size = size_of_val(&info[..]) as u32;
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the buffer is aligned and readable for its size, and the folder outlives the call.
    nt_result(unsafe {
        NtSetInformationFile(
            item.as_raw_handle(),
            &mut status,
            info.as_ptr().cast(),
            size,
            FileRenameInformation,
        )
    })
}

/// A `FILE_RENAME_INFO`, the same for Win32 and below it.
fn rename_info(flags: u64, root: Option<&File>, target: &OsStr) -> Vec<u64> {
    let name: Vec<u16> = wide(target);
    let size = offset_of!(FILE_RENAME_INFO, FileName) + name.len() * 2;
    let mut buffer = vec![0u64; size.div_ceil(8)];
    // They come first in the header.
    buffer[0] = flags;
    let info: *mut FILE_RENAME_INFO = buffer.as_mut_ptr().cast();
    // SAFETY: the buffer is aligned and large enough for the header and the name.
    unsafe {
        (*info).RootDirectory = root.map_or(ptr::null_mut(), |folder| folder.as_raw_handle());
        (*info).FileNameLength = (name.len() as u32 - 1) * 2;
        let to = (&raw mut (*info).FileName).cast::<u16>();
        ptr::copy_nonoverlapping(name.as_ptr(), to, name.len());
    }
    buffer
}

fn nt_result(status: i32) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: takes any status.
    let error = unsafe { RtlNtStatusToDosError(status) };
    Err(io::Error::from_raw_os_error(error as i32))
}

/// Blanks the card and removes it, through the handle that made it, wherever its path leads by now.
/// If it cannot be removed, it is one that Windows does not see.
fn take_back(card: &mut File) -> io::Result<()> {
    // Where this fails, removing it may still work.
    _ = card.stream_position().and_then(|length| {
        card.rewind()?;
        card.write_all(&vec![0; length as usize])?;
        card.sync_all()
    });
    let flags = FILE_DISPOSITION_FLAG_DELETE
        | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
        | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE;
    let info = FILE_DISPOSITION_INFO_EX { Flags: flags };
    set_info(card, FileDispositionInfoEx, &info).or_else(|_| {
        // As exFAT asks for it.
        let info = FILE_BASIC_INFO {
            FileAttributes: FILE_ATTRIBUTE_NORMAL,
            ..Default::default()
        };
        set_info(card, FileBasicInfo, &info)?;
        let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        set_info(card, FileDispositionInfo, &info)
    })
}

/// `T` is what the class takes.
fn set_info<T>(file: &File, class: i32, info: &T) -> io::Result<()> {
    let size = size_of::<T>() as u32;
    // SAFETY: `info` is readable for the size passed.
    let set = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            class,
            ptr::from_ref(info).cast(),
            size,
        )
    };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    (since.as_nanos() / 100) as u64 + 116_444_736_000_000_000
}

fn card(original: &Path, size: u64) -> Vec<u8> {
    let name = wide(original);
    let mut bytes = Vec::new();
    bytes.extend(2u64.to_le_bytes());
    bytes.extend(size.to_le_bytes());
    bytes.extend(now().to_le_bytes());
    bytes.extend((name.len() as u32).to_le_bytes());
    bytes.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
    bytes
}

fn card_of_version(number: u64, original: &Path, size: u64) -> Vec<u8> {
    let mut bytes = card(original, size);
    bytes[..8].copy_from_slice(&number.to_le_bytes());
    bytes
}

/// As before Windows 10: no length, and always room for 260 characters.
fn old_card(original: &Path, size: u64) -> Vec<u8> {
    let mut bytes = card_of_version(1, original, size);
    bytes.drain(24..28);
    bytes.resize(24 + 520, 0);
    bytes
}

/// The size that a card tells, if it is of a version that is known, as long as that asks, and its
/// path ends where it should: at the end in version 2, anywhere within its room in version 1.
fn size_told(card: &[u8]) -> Option<u64> {
    let number = |at: usize| Some(u64::from_le_bytes(card.get(at..at + 8)?.try_into().ok()?));
    let end = |path: &[u8]| {
        let units = path.as_chunks::<2>().0;
        units.iter().position(|unit| unit == &[0, 0])
    };
    let sound = match number(0)? {
        1 => card.len() == 24 + 520 && end(&card[24..]).is_some(),
        2 => {
            let length = u32::from_le_bytes(card.get(24..28)?.try_into().ok()?) as usize;
            card.len() == 28 + 2 * length && end(&card[28..]).is_some_and(|at| at + 1 == length)
        }
        _ => false,
    };
    sound.then(|| number(8))?
}

/// What Explorer shows in the Bin: path of the content, original folder, name, size. `None` if
/// it asks something first.
fn listed() -> Option<Vec<[String; 4]>> {
    listed_on(&expected("UNHOARD_TEST_DRIVE"))
}

fn listed_on(root: &str) -> Option<Vec<[String; 4]>> {
    let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
        foreach ($i in (New-Object -ComObject Shell.Application).NameSpace(10).Items()) { \
        \"$($i.Path)`t$($i.ExtendedProperty('System.Recycle.DeletedFrom'))`t$($i.Name)`t$($i.ExtendedProperty('System.Size'))\" }";
    // The first time on a new machine can take half a minute.
    let text = answer(script, "", 120)?;
    let on_disk = text.lines().filter(|line| line.starts_with(root));
    let entries = on_disk.map(|line| {
        let mut fields = line.split('\t').map(str::to_owned);
        std::array::from_fn(|_| fields.next().unwrap_or_default())
    });
    let mut entries: Vec<_> = entries.collect();
    entries.sort();
    Some(entries)
}

const RESTORE: &str = "foreach ($i in \
    (New-Object -ComObject Shell.Application).NameSpace(10).Items()) { \
    if ($i.Path -eq $env:UNHOARD_ARGUMENT) { $i.InvokeVerb('undelete'); 'asked' } }; \
    for ($n = 0; $n -lt 30 -and (Test-Path -LiteralPath $env:UNHOARD_ARGUMENT); $n++) \
    { Start-Sleep -Milliseconds 100 }";

/// Asks the Shell about the Bin of a volume, also of one without a letter: `0` if it has one now.
const ASK: &str = "Add-Type 'using System; using System.Runtime.InteropServices; \
    public struct Info { public int Size; public long Bytes; public long Items; } \
    public class Bin { [DllImport(\"shell32.dll\", CharSet = CharSet.Unicode)] \
    public static extern int SHQueryRecycleBinW(string root, ref Info info); }'; \
    $i = New-Object Info; $i.Size = 24; \
    [Bin]::SHQueryRecycleBinW($env:UNHOARD_ARGUMENT, [ref]$i).ToString('x')";

/// Restores an entry with the command of Explorer.
fn restore(content: &Path) -> bool {
    match answer(RESTORE, content.to_str().unwrap(), 60).as_deref() {
        None => println!("FACT restoring {} asks something", content.display()),
        Some("asked") => {}
        Some(_) => println!("FACT {} is not listed", content.display()),
    }
    !there(content)
}

fn deep(path: &Path, levels: usize) -> PathBuf {
    let mut path = path.to_path_buf();
    for _ in 0..levels {
        path = directory(path.join("d".repeat(100)));
    }
    file(path.join("deep.txt"), 10)
}

/// A folder with a small file in it.
fn small_folder(path: PathBuf) -> (PathBuf, Vec<PathBuf>) {
    let item = directory(path);
    let files = vec![
        file(item.join("one.txt"), 10),
        file(item.join("two.txt"), 10),
    ];
    (item, files)
}

/// Something to delete, and all the files that must not be lost.
struct Case {
    item: PathBuf,
    files: Vec<PathBuf>,
    held: Vec<File>,
}

impl Case {
    fn new(item: PathBuf, files: Vec<PathBuf>) -> Self {
        Self {
            item,
            files,
            held: Vec::new(),
        }
    }

    fn one(item: PathBuf) -> Self {
        Self::new(item.clone(), vec![item])
    }

    /// The files outside the item, such as those behind a junction.
    fn outside(&self) -> u32 {
        let outside = self
            .files
            .iter()
            .filter(|file| !file.starts_with(&self.item));
        outside.count() as u32
    }

    /// The item and all it holds in the Bin, and nothing else.
    fn whole(&self) -> Fate {
        Fate {
            left: self.outside(),
            bin: self.files.len() as u32 - self.outside(),
            gone: 0,
        }
    }

    fn holding(mut self, path: &Path, access: u32, share: u32) -> Self {
        self.held.push(hold(path, access, share).unwrap());
        self
    }
}

type Prepare = fn(&Disk, &Path) -> Case;

const QUOTA: u32 = 20;

/// What the Shell does with something it is asked to put in the Bin.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shell {
    Recycled,
    /// It says before the item that it would delete it for good.
    Told,
    /// It says that the folder goes to the Bin, and only for what is inside that it does not.
    Late,
    /// It says that the item goes to the Bin and deletes it for good.
    Silent,
    /// It moves nothing and deletes nothing.
    Fails,
}

use Shell::{Fails, Late, Recycled, Silent, Told};

fn cases(disk: &Disk) -> Vec<(&'static str, Shell, Prepare)> {
    let mut cases: Vec<(&'static str, Shell, Prepare)> = vec![
        ("small file", Recycled, |_, at| {
            Case::one(file(at.join("a.txt"), 10))
        }),
        ("small folder", Recycled, |_, at| {
            let (item, files) = small_folder(at.join("folder"));
            Case::new(item, files)
        }),
        ("bin off", Told, |_, at| {
            set_volume("NukeOnDelete", 1);
            Case::one(file(at.join("a.txt"), 10))
        }),
        ("bin off, folder", Told, |_, at| {
            set_volume("NukeOnDelete", 1);
            let (item, files) = small_folder(at.join("folder"));
            Case::new(item, files)
        }),
        ("policy, user", Told, |_, at| {
            set(HKEY_CURRENT_USER, POLICIES, "NoRecycleFiles", 1);
            Case::one(file(at.join("a.txt"), 10))
        }),
        ("policy, machine", Told, |_, at| {
            set(HKEY_LOCAL_MACHINE, POLICIES, "NoRecycleFiles", 1);
            Case::one(file(at.join("a.txt"), 10))
        }),
        ("file over quota", Silent, |_, at| {
            Case::one(file(at.join("a.txt"), 30 * MB))
        }),
        ("folder over quota, one file", Late, |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            files.push(file(item.join("big.bin"), 30 * MB));
            Case::new(item, files)
        }),
        ("folder over quota, many files", Late, |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            let inner = directory(item.join("inner"));
            files.extend((0..6).map(|n| file(inner.join(format!("{n}.bin")), 5 * MB)));
            Case::new(item, files)
        }),
        ("quota 0", Told, |_, at| {
            set_volume("MaxCapacity", 0);
            Case::one(file(at.join("a.txt"), 10))
        }),
        ("empty file, quota 0", Told, |_, at| {
            set_volume("MaxCapacity", 0);
            Case::one(file(at.join("a.txt"), 0))
        }),
        ("path inside over 260", Late, |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            files.push(deep(&item, 3));
            Case::new(item, files)
        }),
        (
            "path inside over 260 only in the bin",
            Recycled,
            |disk, at| {
                // A name so short that every Bin makes the path longer.
                let (item, mut files) = small_folder(at.join("f"));
                let inner = directory(item.join("d".repeat(100)));
                let room = 255 - inner.as_os_str().len() - 1;
                files.push(file(inner.join("e".repeat(room)), 10));
                let inside = files[2].strip_prefix(&item).unwrap();
                let there = disk.user_folder().join("$R123456").join(inside);
                assert!(files[2].as_os_str().len() < 260 && there.as_os_str().len() > 260);
                Case::new(item, files)
            },
        ),
        ("path of the file over 260", Told, |_, at| {
            Case::one(deep(at, 3))
        }),
        ("path of the folder over 260", Told, |_, at| {
            let deep = deep(at, 3);
            Case::new(deep.parent().unwrap().to_path_buf(), vec![deep])
        }),
        ("extension of 250", Told, |_, at| {
            Case::one(file(at.join(format!("a.{}", "e".repeat(250))), 10))
        }),
        ("network share", Told, |_, at| {
            let text = at.to_str().unwrap();
            let share = PathBuf::from(format!(r"\\localhost\{}${}", &text[..1], &text[2..]));
            Case::one(file(share.join("a.txt"), 10))
        }),
        ("file open, no sharing", Fails, |_, at| {
            let path = file(at.join("a.txt"), 10);
            Case::one(path.clone()).holding(&path, FILE_READ_DATA, FILE_SHARE_READ)
        }),
        ("open inside, no sharing", Fails, |_, at| {
            let (item, files) = small_folder(at.join("folder"));
            let two = files[1].clone();
            Case::new(item, files).holding(&two, FILE_READ_DATA, FILE_SHARE_READ)
        }),
        ("open inside, all shared", Fails, |_, at| {
            let (item, files) = small_folder(at.join("folder"));
            let two = files[1].clone();
            Case::new(item, files).holding(&two, FILE_READ_DATA, ALL)
        }),
        ("open deeper, no sharing", Fails, |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            let inner = directory(item.join("inner"));
            files.extend((0..4).map(|n| file(inner.join(format!("{n}.txt")), 10)));
            let held = files[4].clone();
            Case::new(item, files).holding(&held, FILE_READ_DATA, FILE_SHARE_READ)
        }),
        ("open inside, over quota", Late, |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            files.push(file(item.join("big.bin"), 30 * MB));
            let two = files[1].clone();
            Case::new(item, files).holding(&two, FILE_READ_DATA, FILE_SHARE_READ)
        }),
        ("read-only file", Recycled, |_, at| {
            let path = file(at.join("a.txt"), 10);
            attributes(&path, "+r");
            Case::one(path)
        }),
        ("hidden system read-only file", Recycled, |_, at| {
            let path = file(at.join("a.txt"), 10);
            attributes(&path, "+r +h +s");
            Case::one(path)
        }),
        ("read-only inside", Recycled, |_, at| {
            let (item, files) = small_folder(at.join("folder"));
            attributes(&files[1], "+r");
            attributes(&item, "+r +s");
            Case::new(item, files)
        }),
    ];
    if disk.file_system == "exFAT" {
        return cases;
    }
    cases.extend::<Vec<(&'static str, Shell, Prepare)>>(vec![
        ("sparse file over quota", Silent, |_, at| {
            let path = file(at.join("a.txt"), 0);
            let output = Command::new("fsutil")
                .args(["sparse", "setflag"])
                .arg(&path)
                .output();
            assert!(output.unwrap().status.success());
            OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(30 * MB)
                .unwrap();
            Case::one(path)
        }),
        ("junction", Recycled, |_, at| {
            let (target, mut files) = small_folder(at.join("target"));
            let link = at.join("link");
            junction(&link, &target);
            files.push(link.clone());
            Case::new(link, files)
        }),
        ("junction inside", Recycled, |_, at| {
            let (target, mut files) = small_folder(at.join("target"));
            files.push(file(target.join("big.bin"), 30 * MB));
            let (item, more) = small_folder(at.join("folder"));
            junction(&item.join("link"), &target);
            files.extend(more);
            files.push(item.join("link"));
            Case::new(item, files)
        }),
        ("junction inside, over quota", Late, |_, at| {
            let (target, mut files) = small_folder(at.join("target"));
            let (item, more) = small_folder(at.join("folder"));
            junction(&item.join("link"), &target);
            files.extend(more);
            files.push(file(item.join("big.bin"), 30 * MB));
            Case::new(item, files)
        }),
        ("unreadable folder inside, over quota", Fails, |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            let inner = directory(item.join("inner"));
            files.push(file(inner.join("big.bin"), 30 * MB));
            deny(&inner);
            Case::new(item, files)
        }),
        ("unreadable folder inside, path over 260", Fails, |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            let inner = directory(item.join("inner"));
            files.push(deep(&inner, 3));
            deny(&inner);
            Case::new(item, files)
        }),
    ]);
    cases
}

fn attributes(path: &Path, change: &str) {
    let mut command = Command::new("attrib");
    command.args(change.split(' ')).arg(path);
    assert!(command.output().unwrap().status.success());
}

fn grant(folder: &Path, access: &str) {
    let mut command = Command::new("icacls");
    command.arg(folder).args(["/grant", access]);
    assert!(command.output().unwrap().status.success());
}

fn deny(folder: &Path) {
    let mut command = Command::new("icacls");
    command.arg(folder).args(["/deny", "*S-1-1-0:(OI)(CI)F"]);
    assert!(command.output().unwrap().status.success());
}

/// The Bin settings of a new disk, as Windows works them out: in megabytes, a tenth of the first
/// 40 GB and a twentieth of the rest.
fn default_capacity(total: u64) -> u32 {
    let megabytes = total / MB;
    let first = megabytes.min(40 * 1024);
    ((first * 2 + (megabytes - first)) / 20) as u32
}

fn user_id() -> String {
    let script = "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value";
    powershell(script, "")
}

/// This user as the text of an access list names it.
fn this_user() -> String {
    let user = user_id();
    // The short name of the built-in administrator.
    if user.ends_with("-500") {
        "LA".to_owned()
    } else {
        user
    }
}

/// The list that lets in Administrators, SYSTEM and this user, with these flags.
fn only_for_the_user(flags: &str) -> String {
    ["BA", "SY", &this_user()]
        .map(|who| format!("(A;{flags};FA;;;{who})"))
        .concat()
}

fn volume_settings() -> (Option<u32>, Option<u32>) {
    let key = volume_key();
    (
        get(HKEY_CURRENT_USER, &key, "MaxCapacity"),
        get(HKEY_CURRENT_USER, &key, "NukeOnDelete"),
    )
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn first_use() {
    let disk = Disk::new();
    let version = r#"$v = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
        $e = @(Get-Process explorer -ErrorAction SilentlyContinue).Count
        $s = (Get-Process -Id $PID).SessionId
        "$($v.ProductName) $($v.CurrentBuild).$($v.UBR) session $s explorer $e""#;
    disk.fact(powershell(version, ""));
    // Which part of Windows knows the two settings.
    let readers = r#"foreach ($n in 'NukeOnDelete','NoRecycleFiles','RecycleBinSize','NeedToPurge') {
        $f = Get-ChildItem C:\Windows\System32\*.dll, C:\Windows\explorer.exe | Where-Object {
            $_.Length -lt 100MB -and [Text.Encoding]::GetEncoding(28591).GetString(
            [IO.File]::ReadAllBytes($_.FullName)).Contains(($n.ToCharArray() -join "`0")) }
        "${n}: $($f.Name)" }"#;
    let found = answer(readers, "", 400).unwrap();
    disk.fact(found.replace("\r\n", "; "));
    let found: Vec<&str> = found.lines().map(str::trim_end).collect();
    // The search finds the names that are used.
    assert!(found[0].contains(".dll") && found[1].contains(".dll"));
    assert_eq!(found[2], "RecycleBinSize:");
    assert!(is_elevated());

    if disk.bin().exists() {
        remove(&disk.bin());
    }
    assert_eq!(shell(&["query".into()]).query, [(0, 0, 0)]);
    // To ask is enough: Windows makes the folder of the user, with the access it wants.
    let folder = disk.user_folder();
    if disk.file_system != "exFAT" {
        let user = folder.file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(user, user_id());
        // Of everybody else, users may only see what is in the outer one.
        let outer = "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;NP;0x1201ad;;;BU)";
        assert_eq!(access(&disk.bin()), outer);
    }
    let expected = (Some(default_capacity(disk.total)), Some(0));
    assert_eq!(volume_settings(), expected);
    if disk.file_system != "exFAT" {
        // The access is the same when only the folder of the user is missing.
        let rights = format!("O:BAD:P{}", only_for_the_user("OICI"));
        assert_eq!(access(&folder), rights);
        remove(&folder);
        assert_eq!(shell(&["query".into()]).query, [(0, 0, 0)]);
        assert_eq!(access(&folder), rights);
    }

    for threads in ["threads\n", ""] {
        let path = file(disk.folder().join("a.txt"), 10);
        let before = now();
        let report = shell(&[format!("{threads}delete\t{}", path.display())]);
        assert!(!report.hung);
        assert_eq!(report.done, [(0, "false".to_owned())]);
        assert_eq!(disk.fate(std::slice::from_ref(&path)), Fate::in_bin(1));
        let entries = disk.entries();
        let entry = entries
            .iter()
            .find(|entry| Path::new(&entry.original) == path);
        let entry = entry.unwrap();
        // Also when there is room for much more.
        let purge = get(HKEY_CURRENT_USER, &volume_key(), "NeedToPurge");
        assert_eq!(purge, Some(1));
        assert_eq!((entry.version, entry.size), (2, 10));
        assert_eq!(entry.bytes, 28 + 2 * (entry.original.len() + 1));
        assert!(before - 10_000_000 < entry.deleted && entry.deleted < now() + 10_000_000);
        assert_eq!(entry.content.parent().unwrap(), folder);
        let name = entry.content.file_name().unwrap().to_str().unwrap();
        let random = name
            .strip_prefix("$R")
            .unwrap()
            .strip_suffix(".txt")
            .unwrap();
        assert!(random.len() == 6 && random.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_is_lost() {
    let disk = Disk::new();
    for (name, shell, prepare) in cases(&disk) {
        for (how, flags, rules) in [
            ("asked", USUAL, ""),
            ("refused", USUAL, "refuse"),
            ("warned", USUAL | NUKE_WARNING, "refuse"),
        ] {
            disk.reset();
            set_volume("MaxCapacity", QUOTA);
            set_volume("NukeOnDelete", 0);
            let at = disk.folder();
            let case = prepare(&disk, &at);
            let report = recycle(&case.item, flags, rules);
            let fate = disk.fate(&case.files);
            let whole = case.whole();
            let kept = whole.left + case.held.len() as u32;
            let lost = Fate {
                left: kept,
                bin: 0,
                gone: case.files.len() as u32 - kept,
            };
            drop(case.held);
            let what = format!("{name}, {how}: {report}| {fate:?}");
            disk.fact(&what);

            let first = report.asked.first().map(Asked::recycles);
            assert_eq!(first, Some(shell != Told), "{what}");
            // The window that `NUKE_WARNING` opens in spite of all the other flags.
            let window = how == "warned" && matches!(shell, Late | Silent);
            assert_eq!(report.hung, window, "{what}");
            match shell {
                Recycled => assert_eq!(fate, whole, "{what}"),
                Silent if how != "warned" => assert_eq!(fate, lost, "{what}"),
                Told | Late if how == "asked" => assert_eq!(fate, lost, "{what}"),
                _ => assert_eq!((fate.gone, fate.bin), (0, 0), "{what}"),
            }
            if shell == Silent && !window {
                // Nothing but the missing new item tells it, once it is too late.
                assert_eq!(report.asked.len(), 2, "{what}");
                assert_eq!(report.done, [(0, "false".to_owned())], "{what}");
                assert_eq!(report.asked[1].new, "-", "{what}");
            }
            if shell == Late && !window {
                // Given up as a whole, then told for each thing in it.
                assert_eq!(report.asked[1].result, PIECE_BY_PIECE, "{what}");
                let inside = &report.asked[2..];
                assert!(!inside.is_empty(), "{what}");
                assert!(!inside.iter().any(Asked::recycles), "{what}");
            }
            if shell == Fails {
                // The operation itself reports no error, only that something was given up.
                assert_eq!(report.done, [(0, "true".to_owned())], "{what}");
                assert_eq!(report.asked.len(), 2, "{what}");
                assert!(report.asked[1].result >> 31 == 1, "{what}");
            }
            remove(&at);
        }
    }
    disk.reset();
    let path = file(disk.folder().join("a.txt"), 10);
    let report = recycle(&path, USUAL, "never");
    assert_eq!(report.done, [(E_ABORT, "false".to_owned())]);
    assert_eq!(disk.fate(&[path]), Fate::left(1));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_changes_meanwhile() {
    let disk = Disk::new();
    let ready = || {
        disk.reset();
        set_volume("MaxCapacity", QUOTA);
        set_volume("NukeOnDelete", 0);
    };
    // Between the question of the sink and the move nothing is looked at again.
    for what in ["off", "shrink", "policy", "grow", "resize", "deepen"] {
        ready();
        let (item, mut files) = small_folder(disk.folder().join("folder"));
        files.push(file(item.join("three.bin"), 2 * MB));
        let rule = match what {
            "grow" => {
                files.push(item.join("new.bin"));
                format!("grow={}", files[3].display())
            }
            "resize" => format!("resize={}", files[2].display()),
            "deepen" => format!("deepen={}", item.display()),
            _ => what.to_owned(),
        };
        let report = recycle(&item, USUAL, &format!("{rule},refuse"));
        let count = files.len() as u32;
        assert_eq!(disk.fate(&files), Fate::in_bin(count), "{what}: {report}");
    }
    // A process keeps the settings it found at its first deletion.
    let twice = |before: [(&str, u32); 2], change: &str| {
        ready();
        for (name, value) in before {
            set_volume(name, value);
        }
        let at = disk.folder();
        let files =
            [("a.bin", 10), ("b.bin", 2 * MB)].map(|(name, size)| file(at.join(name), size));
        let report = shell(&[
            "rules\trefuse".to_owned(),
            format!("delete\t{}", files[0].display()),
            format!("volume\t{change}"),
            format!("delete\t{}", files[1].display()),
        ]);
        disk.fact(format!("same process, then {change}: {report}"));
        files.map(|file| disk.fate(&[file]))
    };
    let on = [("NukeOnDelete", 0), ("MaxCapacity", QUOTA)];
    let off = [("NukeOnDelete", 1), ("MaxCapacity", QUOTA)];
    let small = [("NukeOnDelete", 0), ("MaxCapacity", 1)];
    assert_eq!(twice(on, "NukeOnDelete=1"), [Fate::in_bin(1); 2]);
    assert_eq!(twice(on, "MaxCapacity=1"), [Fate::in_bin(1); 2]);
    assert_eq!(twice(off, "NukeOnDelete=0"), [Fate::left(1); 2]);
    // Lost, although the settings anyone else reads have room for it.
    let lost = [Fate::in_bin(1), Fate::gone(1)];
    assert_eq!(twice(small, "MaxCapacity=1000"), lost);
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_arrives() {
    let disk = Disk::new();
    let at = disk.folder();
    let inherits = disk.file_system != "exFAT";
    if inherits {
        // What is created in it then says which access it has from there, as on any system disk.
        grant(&at, "*S-1-5-11:(OI)(CI)M");
    }
    let (folder, files) = small_folder(at.join("folder"));
    let single = file(at.join("name.with.dots.txt"), 12_345);
    if inherits {
        grant(&single, "*S-1-1-0:R");
    }
    // exFAT numbers a file by where its folder lists it.
    let lasting = disk.file_system != "exFAT";
    for (item, inner, size) in [(folder, Some(&files[0]), 20), (single, None, 12_345)] {
        // An entry of its own stays, those from the folder around are replaced.
        let (own, flags) = if inner.is_some() {
            ("", "OICIID")
        } else {
            ("(A;;FR;;;WD)", "ID")
        };
        let before = (id(&item), inner.map(|path| id(path)));
        let rights = access(&item);
        let report = recycle(&item, USUAL, "refuse");
        let new = PathBuf::from(&report.asked[1].new);
        let entries = disk.entries();
        let entry = entries
            .iter()
            .find(|entry| Path::new(&entry.original) == item);
        let entry = entry.unwrap();
        assert_eq!((&entry.content, entry.size), (&new, size));
        let after = (
            id(&new),
            inner.map(|path| id(&new.join(path.file_name().unwrap()))),
        );
        assert_eq!(before.0 == after.0, lasting);
        assert_eq!(before.1, after.1);
        let rights_there = access(&new);
        disk.fact(format!("access {rights} | in the Bin {rights_there}"));
        if inherits {
            let expected = format!("O:BAD:AI{own}{}", only_for_the_user(flags));
            assert_eq!(rights_there, expected);
        }
        assert!(restore(&new) && there(&item));
        assert_eq!(access(&item), rights);
        // Restoring leaves the card behind.
        assert!(there(&entry.card));
    }
    // Twice from the same place.
    let path = at.join("again.txt");
    for size in [1, 2] {
        file(&path, size);
        let before = id(&path);
        let report = recycle(&path, USUAL, "refuse");
        let new = PathBuf::from(&report.asked[1].new);
        assert_eq!(fs::metadata(&new).unwrap().len(), size);
        assert_eq!(id(&new) == before, lasting);
    }
}

/// The names of what is in the Bin, the oldest first.
fn names(disk: &Disk) -> String {
    let mut entries = disk.entries();
    entries.sort_by_key(|entry| entry.deleted);
    let name = |entry: &Entry| entry.original.rsplit('\\').next().unwrap().to_owned();
    entries.iter().map(name).collect::<Vec<_>>().join(" ")
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn when_the_bin_is_full() {
    let disk = Disk::new();
    set_volume("MaxCapacity", QUOTA);
    let at = disk.folder();
    let limit = u64::from(QUOTA) * MB;
    for (name, size, fate) in [
        ("a", limit - 1, Fate::in_bin(1)),
        ("b", limit, Fate::in_bin(1)),
        ("c", limit + 1, Fate::gone(1)),
    ] {
        let path = file(at.join(name), size);
        recycle(&path, USUAL, "refuse");
        assert_eq!(disk.fate(&[path]), fate, "{size}");
    }
    // Twice what it may hold.
    assert_eq!(names(&disk), "a b");
    let purge = get(HKEY_CURRENT_USER, &volume_key(), "NeedToPurge");
    assert_eq!(purge, Some(1));

    set_volume("NukeOnDelete", 1);
    recycle(&file(at.join("d"), 10), USUAL, "");
    assert_eq!(names(&disk), "a b", "turned off");
}

/// The largest file taken, to the megabyte.
fn capacity(disk: &Disk, most: u32) -> u32 {
    let (mut takes, mut refuses) = (0, most);
    while refuses - takes > 1 {
        let size = (takes + refuses) / 2;
        let at = disk.folder();
        let path = file(at.join("a.bin"), u64::from(size) * MB);
        recycle(&path, USUAL, "refuse");
        if disk.fate(&[path]).bin == 1 {
            takes = size;
        } else {
            refuses = size;
        }
        disk.wipe();
        remove(&at);
    }
    takes
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn where_the_settings_are() {
    let disk = Disk::new();
    let usual = default_capacity(disk.total);
    let user = HKEY_CURRENT_USER;
    let machine = HKEY_LOCAL_MACHINE;
    let settings: [(&str, u32, &dyn Fn()); 11] = [
        ("no key", usual, &|| {}),
        ("empty key", usual, &|| set_volume("Other", 1)),
        ("only NukeOnDelete=0", usual, &|| {
            set_volume("NukeOnDelete", 0)
        }),
        ("only MaxCapacity=50", 50, &|| set_volume("MaxCapacity", 50)),
        ("more than usual", usual + 100, &|| {
            set_volume("MaxCapacity", usual + 100)
        }),
        ("policy 3% user", usual, &|| {
            set(user, POLICIES, "RecycleBinSize", 3)
        }),
        ("policy 3% machine", usual, &|| {
            set(machine, POLICIES, "RecycleBinSize", 3)
        }),
        ("policy allows, off", 0, &|| {
            set(user, POLICIES, "NoRecycleFiles", 0);
            set_volume("NukeOnDelete", 1);
        }),
        ("machine policy allows, off", 0, &|| {
            set(machine, POLICIES, "NoRecycleFiles", 0);
            set_volume("NukeOnDelete", 1);
        }),
        // The value of the machine wins.
        ("machine policy allows, user forbids", usual, &|| {
            set(user, POLICIES, "NoRecycleFiles", 1);
            set(machine, POLICIES, "NoRecycleFiles", 0);
        }),
        ("machine policy forbids, user allows", 0, &|| {
            set(user, POLICIES, "NoRecycleFiles", 0);
            set(machine, POLICIES, "NoRecycleFiles", 1);
        }),
    ];
    let mut found = Vec::new();
    for (name, expected, change) in settings {
        disk.reset();
        change();
        let takes = capacity(&disk, 700);
        disk.fact(format!(
            "{name}: takes {takes} MB, then {:?}",
            volume_settings()
        ));
        found.push((name, takes == expected));
    }
    assert!(found.iter().all(|(_, right)| *right), "{found:?}");
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_the_size_gives() {
    let disk = Disk::new();
    let usual = default_capacity(disk.total);
    assert!(usual > 4096, "too small a disk to tell");
    assert_eq!(capacity(&disk, 20_000), usual);
    assert_eq!(volume_settings(), (Some(usual), Some(0)));
}

/// Whether what is held this way can still be moved: by the Shell, and by handle.
type Way = (&'static str, u32, u32, bool);

const WAYS: [Way; 6] = [
    ("attributes, all shared", FILE_READ_ATTRIBUTES, ALL, true),
    (
        "attributes, no delete",
        FILE_READ_ATTRIBUTES,
        NO_DELETE,
        true,
    ),
    ("read, all shared", FILE_READ_DATA, ALL, true),
    ("read, no delete", FILE_READ_DATA, NO_DELETE, false),
    ("delete, all shared", DELETE, ALL, true),
    ("delete, no delete", DELETE, NO_DELETE, false),
];

#[test]
#[ignore = "only on the virtual disks of CI"]
fn with_things_held() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let mut count = 0;
    let mut own = |item: &Path, share: u32| {
        count += 1;
        let target = user.join(format!("$RUNH{count:03}"));
        let held = hold(item, DELETE | SYNCHRONIZE, share)?;
        rename(&held, &target)?;
        assert!(there(&target) && !there(item));
        Ok::<_, io::Error>(())
    };
    for folder in [false, true] {
        let make = |at: &Path| {
            if folder {
                small_folder(at.join("item"))
            } else {
                let path = file(at.join("item"), 10);
                (path.clone(), vec![path])
            }
        };
        let outer = disk.folder();
        let inner = directory(outer.join("inner"));
        let (first, files) = make(&inner);
        let (second, _) = make(&outer);
        let mut around = Vec::new();
        for path in [&disk.root, &outer, &inner, &disk.bin(), &user] {
            around.push(hold(path, FILE_LIST_DIRECTORY, NO_DELETE).unwrap());
        }
        for path in [&inner, &outer, &user, &disk.bin()] {
            let moved = fs::rename(path, disk.root.join("elsewhere"));
            assert!(moved.is_err(), "{}", path.display());
        }
        recycle(&first, USUAL, "refuse");
        assert_eq!(disk.fate(&files), Fate::in_bin(files.len() as u32));
        own(&second, NO_DELETE).unwrap();
        drop(around);
        // Held only to read its attributes, a folder can be moved all the same.
        let light = hold(&outer, FILE_READ_ATTRIBUTES, NO_DELETE).unwrap();
        fs::rename(&outer, disk.root.join(format!("moved {folder}"))).unwrap();
        drop(light);

        for (name, access, share, movable) in WAYS {
            let (item, files) = make(&disk.folder());
            let held = hold(&item, access, share).unwrap();
            let report = recycle(&item, USUAL, "refuse");
            let count = files.len() as u32;
            let expected = if movable {
                Fate::in_bin(count)
            } else {
                Fate::left(count)
            };
            assert_eq!(disk.fate(&files), expected, "{name}: {report}");
            drop(held);
            let (item, files) = make(&disk.folder());
            let held = hold(&item, access, share).unwrap();
            let error = own(&item, ALL).err().map(|error| code(&error));
            let expected = (!movable).then_some(ERROR_SHARING_VIOLATION);
            assert_eq!(error, expected, "{name}");
            assert_eq!(files.iter().all(|file| there(file)), !movable, "{name}");
            drop(held);
        }
    }
    // A folder does not move while anything in it is open, in whatever way.
    for (name, access, share, _) in WAYS {
        let (item, files) = small_folder(disk.folder().join("item"));
        let held = hold(&files[0], access, share).unwrap();
        let report = recycle(&item, USUAL, "refuse");
        assert_eq!(disk.fate(&files), Fate::left(2), "{name}: {report}");
        let error = own(&item, ALL).unwrap_err();
        assert_eq!(code(&error), ERROR_ACCESS_DENIED, "{name}");
        assert_eq!(disk.fate(&files), Fate::left(2), "{name}");
        drop(held);
    }
}

/// Moves an item to the Bin as Windows does, but by handle: first the card, then the content.
/// A name that is taken, by a card or by a content, is an error and stays what it is. Follows
/// whatever is in the place of the folder.
fn own(folder: &Path, item: &Path, name: &str, size: u64) -> io::Result<(PathBuf, PathBuf)> {
    let held = hold(item, DELETE | SYNCHRONIZE, FILE_SHARE_READ)?;
    let opened = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(long(folder))?;
    let place = real_place(&held)?;
    let entered = enter(&held, &place, &opened, name, size, NOTHING.carded);
    let (info, content) = entered.map_err(|no| match no {
        No::Failed(code) => io::Error::from_raw_os_error(code as i32),
        other => panic!("{other:?}"),
    })?;
    Ok((folder.join(info), folder.join(content)))
}

/// An empty card, held so that nobody else writes to it or removes it.
fn new_card(folder: &File, name: &str) -> io::Result<File> {
    let attributes = FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES;
    let access = FILE_WRITE_DATA | DELETE | attributes;
    let options = FILE_NON_DIRECTORY_FILE;
    open_at(
        folder,
        name.as_ref(),
        access,
        FILE_SHARE_READ,
        FILE_CREATE,
        options,
    )
}

/// The last two steps: the card, and then the move of what is held. Both go into the open folder,
/// whatever its path leads to by now. The names of the two.
fn enter(
    held: &File,
    place: &Path,
    folder: &File,
    name: &str,
    size: u64,
    carded: &dyn Fn(),
) -> Result<(String, String), No> {
    let extension = place.extension().map(|text| text.to_str().unwrap());
    // One that would make the new name too long is left out: Explorer does not need it.
    let extension = extension.filter(|text| text.len() < 100);
    let extension = extension.map_or(String::new(), |text| format!(".{text}"));
    let names = ['I', 'R'].map(|sign| format!("${sign}{name}{extension}"));
    let [info, content] = &names;
    let failed = |error: io::Error| No::Failed(code(&error));
    // A card would tell of the content that has this name.
    match open_at(
        folder,
        content.as_ref(),
        FILE_READ_ATTRIBUTES,
        ALL,
        FILE_OPEN,
        0,
    ) {
        Ok(_) => return Err(No::Failed(ERROR_ALREADY_EXISTS)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(failed(error)),
    }
    // Held until the item is in: a folder with something in it cannot become a junction.
    let mut info = new_card(folder, info).map_err(failed)?;
    let moved = info
        .write_all(&card(place, size))
        .and_then(|()| info.sync_all())
        .and_then(|()| {
            carded();
            rename_into(held, folder, content)
        });
    if let Err(error) = moved {
        let error = code(&error);
        return Err(match take_back(&mut info) {
            Ok(()) => No::Failed(error),
            Err(_) => No::CardStays(error),
        });
    }
    Ok(names.into())
}

/// An entry is made only under a name that is free, both for the card and for the content.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn names_that_are_taken() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let at = disk.folder();
    let older = file(at.join("older.txt"), 1);
    let (info, content) = own(&user, &older, "UNH001", 1).unwrap();
    let bytes = fs::read(&info).unwrap();
    let next = file(at.join("next.txt"), 2);
    let refused = |name: &str| {
        let error = own(&user, &next, name, 2).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{name}");
        assert!(there(&next), "{name}");
    };

    refused("UNH001");
    assert_eq!(fs::read(&info).unwrap(), bytes);
    assert_eq!(listed().unwrap().len(), 1);
    assert!(restore(&content) && fs::metadata(&older).unwrap().len() == 1);
    // The card that restoring leaves behind keeps the name taken.
    refused("UNH001");
    assert_eq!(fs::read(&info).unwrap(), bytes);

    // Only a content.
    let lone = file(user.join("$RUNH002.txt"), 3);
    refused("UNH002");
    assert!(!there(&user.join("$IUNH002.txt")));
    assert_eq!(fs::metadata(&lone).unwrap().len(), 3);
}

/// Why a move is refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum No {
    Unknown,
    Disabled,
    CloudOnly,
    Full,
    /// Everything was in order, but Windows refused the card or the move.
    Failed(u32),
    /// The same, and the card could not be removed: it is there, but blank.
    CardStays(u32),
}

/// What is not on this disk: offline, or to be fetched when it is opened or read.
const IN_THE_CLOUD: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
/// Set in the tag of what stands for another name, as links and junctions do.
const NAME_SURROGATE: u32 = 0x2000_0000;
/// What the item is held with.
const GRIP: u32 = DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

/// Opens or makes what has this name in the open folder, or with no name the folder once more:
/// nothing that changes on the way there has any effect. A link is opened itself.
fn open_at(
    folder: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
) -> io::Result<File> {
    let mut name: Vec<u16> = name.encode_wide().collect();
    let length = size_of_val(&name[..]) as u16;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: if name.is_empty() {
            ptr::null_mut()
        } else {
            name.as_mut_ptr()
        },
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: folder.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let mut handle = ptr::null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the outputs are writable, and the folder and the name outlive the call.
    nt_result(unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut status,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    })?;
    // SAFETY: the call succeeded, so this is a handle that nothing else owns.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// A folder in the open one, or with no name the folder once more, to be listed.
fn list_at(folder: &File, name: &OsStr) -> File {
    let options = FILE_DIRECTORY_FILE;
    open_at(folder, name, FILE_LIST_DIRECTORY, ALL, FILE_OPEN, options).unwrap()
}

/// What the open folder holds: name, attributes, tag of the reparse point and size.
fn inside(folder: &File) -> Vec<(OsString, u32, u32, u64)> {
    let mut found = Vec::new();
    let mut buffer = vec![0u64; 8192];
    loop {
        // SAFETY: the buffer is aligned and writable for the size passed.
        let read = unsafe {
            GetFileInformationByHandleEx(
                folder.as_raw_handle(),
                FileFullDirectoryInfo,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer[..]) as u32,
            )
        };
        if read == 0 {
            assert_eq!(code(&io::Error::last_os_error()), ERROR_NO_MORE_FILES);
            return found;
        }
        let mut at = 0;
        loop {
            // SAFETY: Windows wrote an entry here, aligned and with its name after it.
            let (entry, name) = unsafe {
                let entry: *const FILE_FULL_DIR_INFO = buffer.as_ptr().byte_add(at).cast();
                let name = (&raw const (*entry).FileName).cast::<u16>();
                let length = (*entry).FileNameLength as usize / 2;
                (
                    *entry,
                    OsString::from_wide(slice::from_raw_parts(name, length)),
                )
            };
            if name != "." && name != ".." {
                // With a reparse point, the field for the extended attributes holds its tag.
                let (attributes, tag) = (entry.FileAttributes, entry.EaSize);
                found.push((name, attributes, tag, entry.EndOfFile as u64));
            }
            if entry.NextEntryOffset == 0 {
                break;
            }
            at += entry.NextEntryOffset as usize;
        }
    }
}

/// The size of all that is in the open folder, or `None` once something is only in the cloud.
/// Nothing in it stays open.
fn count(folder: &File) -> Option<u64> {
    let mut size = 0;
    for (name, attributes, tag, length) in inside(folder) {
        if attributes & IN_THE_CLOUD != 0 {
            return None;
        }
        let is_link = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && tag & NAME_SURROGATE != 0;
        if is_link {
            continue;
        }
        size += if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            count(&list_at(folder, &name))?
        } else {
            length
        };
    }
    Some(size)
}

/// Every folder of this place up to the root of the letter, held. `None` if one is something else
/// than a folder or the place where a volume is mounted.
fn hold_around(place: &Path) -> Option<Vec<File>> {
    let held = place.ancestors().skip(1).map(|folder| {
        let held = hold(folder, FILE_LIST_DIRECTORY, NO_DELETE).ok()?;
        let attributes = held.metadata().ok()?.file_attributes();
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            return (attributes & FILE_ATTRIBUTE_DIRECTORY != 0).then_some(held);
        }
        // Whoever may write to it can still unmount the volume.
        let held = hold(folder, FILE_LIST_DIRECTORY, FILE_SHARE_READ).ok()?;
        is_mount(folder).then_some(held)
    });
    held.collect()
}

fn is_mount(folder: &Path) -> bool {
    let mut volume = [0u16; 64];
    let folder = wide(folder.join(""));
    // SAFETY: the path is null-terminated and `volume` is writable for the length passed.
    let mounted = unsafe {
        GetVolumeNameForVolumeMountPointW(folder.as_ptr(), volume.as_mut_ptr(), volume.len() as u32)
    };
    mounted != 0
}

/// What other programs do while an item is on its way to the Bin.
struct Meanwhile<'a> {
    /// Each time the item has told its place, before the folders around it are held.
    asked: &'a dyn Fn(),
    /// Once these are held too.
    held: &'a dyn Fn(),
    /// Right before the card.
    counted: &'a dyn Fn(),
    /// Between the card and the move.
    carded: &'a dyn Fn(),
}

const NOTHING: Meanwhile = Meanwhile {
    asked: &|| {},
    held: &|| {},
    counted: &|| {},
    carded: &|| {},
};

/// Where the held item is, with all the folders around it held as well.
fn place_held(grip: &File, asked: &dyn Fn()) -> Result<(PathBuf, Vec<File>), No> {
    for _ in 0..3 {
        let started = std::time::Instant::now();
        let place = real_place(grip);
        eprintln!("TRACE ask {place:?}");
        let place = place.map_err(|_| No::Unknown)?;
        asked();
        eprintln!("TRACE asked after {:?}", started.elapsed());
        for folder in place.ancestors().skip(1) {
            if let Err(error) = hold(folder, FILE_LIST_DIRECTORY, NO_DELETE) {
                eprintln!("TRACE folder {folder:?} {error:?}");
            }
        }
        let around = hold_around(&place);
        eprintln!(
            "TRACE around {} now {:?} leads {:?} after {:?}",
            around.is_some(),
            real_place(grip),
            hold(&place, FILE_READ_ATTRIBUTES, ALL).map(|found| identity(&found) == identity(grip)),
            started.elapsed()
        );
        let same = real_place(grip).is_ok_and(|now| now == place);
        let leads = hold(&place, FILE_READ_ATTRIBUTES, ALL);
        let leads = leads.is_ok_and(|found| identity(&found) == identity(grip));
        if let (Some(around), true, true) = (around, same, leads) {
            return Ok((place, around));
        }
    }
    Err(No::Unknown)
}

/// What the folders of the Bin are held with, by everyone who does not make the item leave them.
const BIN_ACCESS: u32 = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL;

/// The folders of the Bin that this volume has, held: the outer one and, but for exFAT, the one of
/// the user in it. Each must be a real folder.
fn hold_bin(volume: &str, system: &str) -> Result<Vec<File>, No> {
    let sound = |opened: io::Result<File>| {
        let opened = match opened {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other.map_err(|error| {
                eprintln!("TRACE bin {error:?}");
                No::Unknown
            })?,
        };
        let kind = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
        let kind = opened.metadata().unwrap().file_attributes() & kind;
        (kind == FILE_ATTRIBUTE_DIRECTORY)
            .then_some(Some(opened))
            .ok_or(No::Unknown)
    };
    let outer = format!(r"{volume}\$RECYCLE.BIN");
    let Some(outer) = sound(hold(Path::new(&outer), BIN_ACCESS, NO_DELETE))? else {
        return Ok(Vec::new());
    };
    if system == "exFAT" {
        return Ok(vec![outer]);
    }
    let user = OsString::from(user_id());
    let user = open_at(&outer, &user, BIN_ACCESS, NO_DELETE, FILE_OPEN, 0);
    Ok([Some(outer), sound(user)?].into_iter().flatten().collect())
}

/// Whether nobody but Administrators, SYSTEM and the user is let in, in whatever order.
fn is_only_ours(access: &str) -> bool {
    let sorted = |entries: &str| {
        let entries = entries.strip_prefix('(')?.strip_suffix(')')?;
        let mut entries: Vec<_> = entries.split(")(").map(str::to_owned).collect();
        entries.sort();
        Some(entries)
    };
    let found = list_of(access).strip_prefix("D:P").and_then(sorted);
    found.is_some() && found == sorted(&only_for_the_user("OICI"))
}

/// All that `docs/recycle-bin.md` asks of a move by handle, in its order, but for the owner of the
/// session.
fn step_by_step(item: &Path, name: &str, meanwhile: &Meanwhile) -> Result<(PathBuf, PathBuf), No> {
    // As the item was opened when it was chosen: nobody is kept from anything yet.
    let opened = hold(item, FILE_READ_ATTRIBUTES, ALL).unwrap();
    let volume = final_path(&opened, VOLUME_NAME_GUID).unwrap();
    let volume = &volume[..=volume.find('}').unwrap()];
    let mut system = [0u16; 32];
    // SAFETY: the name is null-terminated, `system` is writable for the length passed, and what is
    // null is not asked for. 3 is a fixed disk.
    unsafe {
        let kind = GetDriveTypeW(wide(format!("{volume}\\")).as_ptr());
        eprintln!("TRACE drive {kind}");
        if kind != 3 {
            return Err(No::Unknown);
        }
        done(GetVolumeInformationByHandleW(
            opened.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            system.as_mut_ptr(),
            system.len() as u32,
        ));
    }
    let system = text(&system);
    if !["NTFS", "ReFS", "exFAT"].contains(&system.as_str()) {
        return Err(No::Unknown);
    }

    // From here on what is asked of the item is asked of this grip.
    let grip = hold(item, GRIP, FILE_SHARE_READ).unwrap();
    assert_eq!(identity(&grip), identity(&opened));
    let (place, _around) = place_held(&grip, meanwhile.asked)?;
    let root = root_of(&place);
    (meanwhile.held)();

    let policy = |hive| get(hive, POLICIES, "NoRecycleFiles");
    let forbidden = policy(HKEY_LOCAL_MACHINE).or_else(|| policy(HKEY_CURRENT_USER));
    let (most, off) = volume_settings();
    if forbidden.unwrap_or(0) != 0 || off.unwrap_or(0) != 0 || most == Some(0) {
        return Err(No::Disabled);
    }

    // From here on nothing goes by the letter or the folder where the volume is mounted, which may
    // come to stand for another volume.
    let whole = if system == "exFAT" { 1 } else { 2 };
    let mut bins = hold_bin(volume, &system)?;
    if bins.len() < whole {
        // Asked while the item, the folders around it and what there is of the Bin are held.
        let asked = answer(ASK, &format!(r"{volume}\"), 30);
        assert_eq!(asked.as_deref(), Some("0"));
        bins = hold_bin(volume, &system)?;
        eprintln!("TRACE bin after asking {} of {whole}", bins.len());
        if bins.len() < whole {
            return Err(No::Unknown);
        }
    }
    let folder = bins.last().unwrap();
    if system != "exFAT" && !is_only_ours(&access_of(folder)) {
        return Err(No::Unknown);
    }

    let mut taken = 0u64;
    let names = inside(folder).into_iter().map(|entry| entry.0);
    let names: Vec<String> = names.map(|name| name.into_string().unwrap()).collect();
    for card in &names {
        let Some((sign, rest)) = card.split_at_checked(2) else {
            continue;
        };
        if !sign.eq_ignore_ascii_case("$I") {
            continue;
        }
        // Windows compares the names, with whatever is the same letter to this disk.
        let content = format!("$R{rest}");
        let content = open_at(
            folder,
            content.as_ref(),
            FILE_READ_ATTRIBUTES,
            ALL,
            FILE_OPEN,
            0,
        );
        if content.is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
            continue;
        }
        let access = FILE_READ_DATA | FILE_READ_ATTRIBUTES;
        let mut bytes = Vec::new();
        let read = open_at(folder, card.as_ref(), access, ALL, FILE_OPEN, 0)
            .and_then(|mut card| card.read_to_end(&mut bytes));
        let size = read.ok().and_then(|_| size_told(&bytes));
        if size.is_none() {
            eprintln!("TRACE card {bytes:?}");
        }
        taken = taken.saturating_add(size.ok_or(No::Unknown)?);
    }
    let mut total = 0;
    // SAFETY: the name is null-terminated, `total` is writable, and the rest is not asked for.
    done(unsafe {
        let volume = wide(format!("{volume}\\"));
        GetDiskFreeSpaceExW(
            volume.as_ptr(),
            ptr::null_mut(),
            &mut total,
            ptr::null_mut(),
        )
    });
    let most = u64::from(most.unwrap_or(default_capacity(total))) * MB;
    // Last, as what is inside a folder can still change.
    let itself = grip.metadata().unwrap();
    let size = if itself.file_attributes() & IN_THE_CLOUD != 0 {
        None
    } else if itself.is_dir() {
        count(&list_at(&grip, OsStr::new("")))
    } else {
        Some(if itself.is_symlink() { 0 } else { itself.len() })
    };
    let size = size.ok_or(No::CloudOnly)?;
    if taken.saturating_add(size + MB) > most {
        return Err(No::Full);
    }
    (meanwhile.counted)();
    let (info, content) = enter(&grip, &place, folder, name, size, meanwhile.carded)?;
    let mut folder = root.join("$RECYCLE.BIN");
    if system != "exFAT" {
        folder.push(user_id());
    }
    Ok((folder.join(info), folder.join(content)))
}

/// The whole of what is written down for a move by handle, in its order.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn all_the_steps_in_order() {
    let disk = Disk::new();
    let at = disk.folder();
    // With links and with folders of the users.
    let has_users = disk.file_system != "exFAT";
    let (outside, _) = small_folder(at.join("outside"));
    let mut number = 0;
    for start in ["no Bin", "no folder of the user", "a whole Bin"] {
        for is_folder in [false, true] {
            disk.reset();
            remove_if_there(&disk.bin());
            if start != "no Bin" {
                shell(&["query".into()]);
            }
            if start == "no folder of the user" && has_users {
                remove(&disk.user_folder());
            }
            number += 1;
            let what = format!("{start}, folder {is_folder}");
            let (item, files) = if is_folder {
                let (item, mut files) = small_folder(at.join(format!("item {number}")));
                let inner = directory(item.join("inner"));
                files.push(file(inner.join("three.txt"), 30));
                if has_users {
                    // They count as themselves, not as what they lead to.
                    junction(&inner.join("junction"), &outside);
                    link(&inner.join("link"), &outside.join("one.txt"));
                }
                (item, files)
            } else {
                let path = file(at.join(format!("item {number}.txt")), 50);
                (path.clone(), vec![path])
            };
            let before = id(&item);
            // Nobody writes to the item, renames it or moves a folder around it any more.
            let held = || {
                let refused = |result: io::Result<()>| {
                    let error = result.unwrap_err();
                    assert_eq!(code(&error), ERROR_SHARING_VIOLATION, "{what}");
                };
                refused(hold(&item, FILE_WRITE_DATA, ALL).map(drop));
                refused(hold(&item, DELETE, ALL).map(drop));
                refused(fs::rename(&item, at.join("elsewhere")));
                assert!(fs::rename(&at, disk.root.join("elsewhere")).is_err());
            };
            // What is inside a folder is not held: this is why it is counted last.
            let late = item.join("late.txt");
            let counted = || {
                if is_folder {
                    file(&late, 5);
                    let path = &files[0];
                    let one = OpenOptions::new().write(true).open(path).unwrap();
                    one.set_len(11).unwrap();
                }
            };
            let meanwhile = Meanwhile {
                held: &held,
                counted: &counted,
                ..NOTHING
            };
            let name = format!("UNH{number:03}");
            let (info, content) = step_by_step(&item, &name, &meanwhile).unwrap();
            let entry = Entry::read(info, content.clone()).unwrap();
            assert_eq!(entry.original, item.to_str().unwrap(), "{what}");
            // The size that was counted, also when something was added after that.
            assert_eq!(entry.size, 50, "{what}");
            let mut all = files.clone();
            if is_folder {
                all.push(late.clone());
            }
            assert_eq!(disk.fate(&all), Fate::in_bin(all.len() as u32), "{what}");
            assert_eq!(id(&content) == before, has_users, "{what}");
            assert_eq!(listed().unwrap().len(), 1, "{what}");
            assert_eq!(shell(&["query".into()]).query, [(1, 50, 0)], "{what}");
            assert!(restore(&content), "{what}");
            assert_eq!(disk.fate(&all), Fate::left(all.len() as u32), "{what}");
        }
    }

    // Off: the Bin is not made, and nothing is written about it.
    let item = file(at.join("off.txt"), 10);
    let turn_off: [(&str, &dyn Fn()); 3] = [
        ("policy", &|| {
            set(HKEY_CURRENT_USER, POLICIES, "NoRecycleFiles", 1)
        }),
        ("off", &|| set_volume("NukeOnDelete", 1)),
        ("capacity 0", &|| set_volume("MaxCapacity", 0)),
    ];
    for (what, change) in turn_off {
        disk.reset();
        remove_if_there(&disk.bin());
        change();
        let settings = volume_settings();
        let refused = step_by_step(&item, "UNH100", &NOTHING);
        assert_eq!(refused, Err(No::Disabled), "{what}");
        assert!(there(&item) && !there(&disk.bin()), "{what}");
        assert_eq!(volume_settings(), settings, "{what}");
        // What asking the Shell first would have done: a Bin where it is off, and settings for it.
        assert_eq!(shell(&["query".into()]).query, [(0, 0, 0)], "{what}");
        assert!(there(&disk.bin()), "{what}");
        let (most, off) = settings;
        let total = volume_of(&disk.root).unwrap().total;
        let written = (most.or(Some(default_capacity(total))), off.or(Some(0)));
        assert_eq!(volume_settings(), written, "{what}");
    }

    // No room: of the size that the grip tells.
    disk.reset();
    set_volume("MaxCapacity", QUOTA);
    let big = file(at.join("big.bin"), 15 * MB);
    let other = file(at.join("other.bin"), 5 * MB);
    let (_, content) = step_by_step(&big, "UNH101", &NOTHING).unwrap();
    let refused = step_by_step(&other, "UNH102", &NOTHING);
    assert_eq!(refused, Err(No::Full));
    let made = there(&content.with_file_name("$IUNH102.bin"));
    assert!(there(&other) && there(&content) && !made);

    // Of the cards, those of the two known versions tell how much room is taken. One of another
    // kind tells nothing, unless it has no content.
    let user = content.parent().unwrap();
    let longer = [card(&big, 5), vec![7; 10]].concat();
    let mut shorter = old_card(&big, 5);
    shorter.truncate(300);
    // One unit long, and that is no end.
    let mut endless = card(Path::new(""), 5);
    endless[28] = b'X';
    let mut early = card(&big, 5);
    early[30..32].fill(0);
    let mut old_endless = old_card(&big, 5);
    old_endless[24..].fill(b'X');
    let (full, unknown) = (Err(No::Full), Err(No::Unknown));
    let cards = [
        ("version 2, path without end", endless, true, unknown),
        ("version 2, path that ends early", early, true, unknown),
        ("version 1, path without end", old_endless, true, unknown),
        ("version 1", old_card(&big, 15 * MB), true, full),
        ("version 1, small", old_card(&big, 5), true, Ok(())),
        ("version 2, small", card(&big, 5), true, Ok(())),
        ("version 0", card_of_version(0, &big, 5), true, unknown),
        ("version 3", card_of_version(3, &big, 5), true, unknown),
        ("version 2, longer", longer, true, unknown),
        ("version 1, shorter", shorter, true, unknown),
        ("empty", Vec::new(), true, unknown),
        (
            "version 3, alone",
            card_of_version(3, &big, 5),
            false,
            Ok(()),
        ),
    ];
    for (what, bytes, has_content, expected) in cards {
        disk.wipe();
        fs::write(user.join("$IUNH103.bin"), bytes).unwrap();
        if has_content {
            file(user.join("$RUNH103.bin"), 5);
        }
        let moved = step_by_step(&other, "UNH104", &NOTHING).map(drop);
        assert_eq!(moved, expected, "{what}");
        assert_eq!(there(&other), moved.is_err(), "{what}");
        if moved.is_ok() {
            file(&other, 5 * MB);
        }
    }

    // A card and its content belong together whatever the case of their names.
    for (info, content) in [
        ("$IUNH103.bin", "$RUNH103.BIN"),
        ("$iUNH103.bin", "$rUNH103.bin"),
        ("$IUNH103.\u{e9}", "$RUNH103.\u{c9}"),
    ] {
        disk.wipe();
        fs::write(user.join(info), card(&big, 15 * MB)).unwrap();
        file(user.join(content), 5);
        assert_eq!(listed().unwrap().len(), 1, "{info}");
        let refused = step_by_step(&other, "UNH104", &NOTHING).map(drop);
        assert_eq!(refused, full, "{info}");
        assert!(there(&other), "{info}");
    }

    // Who may do what in the folder: the same entries in another order, and then one more.
    if has_users {
        disk.wipe();
        let rights = access(user);
        let list = list_of(&rights);
        let mut entries: Vec<&str> = list["D:P(".len()..list.len() - 1].split(")(").collect();
        entries.reverse();
        let reversed = format!("D:P({})", entries.join(")("));
        let more = format!("{list}(A;OICI;FA;;;WD)");
        for (list, expected) in [(&reversed, Ok(())), (&more, unknown)] {
            set_access(user, list);
            let moved = step_by_step(&other, "UNH106", &NOTHING).map(drop);
            assert_eq!(moved, expected, "{list}");
            if moved.is_ok() {
                file(&other, 5 * MB);
            }
        }
        set_access(user, list);
    }

    // Marked as offline, as what is only in the cloud was before it had marks of its own.
    disk.wipe();
    let (item, _) = small_folder(at.join("cloud"));
    let inner = file(directory(item.join("inner")).join("three.txt"), 30);
    for (item, away) in [(&other, &other), (&item, &inner)] {
        attributes(away, "+O");
        // exFAT does not keep the mark.
        let marked = fs::metadata(away).unwrap().file_attributes() & IN_THE_CLOUD != 0;
        assert_eq!(marked, has_users);
        if !marked {
            continue;
        }
        let refused = step_by_step(item, "UNH105", &NOTHING);
        assert_eq!(refused, Err(No::CloudOnly));
        assert!(there(away) && disk.entries().is_empty());
    }
}

/// What can still change the place of an item that is held, and that a move by handle notices.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_place_is_asked_twice() {
    let disk = Disk::new();
    let at = disk.folder();
    let outer = directory(at.join("outer"));
    let item = file(outer.join("a.txt"), 10);
    let grip = hold(&item, GRIP, FILE_SHARE_READ).unwrap();
    // On its own volume nothing: no folder around an open item can be renamed, not even with the
    // semantics of POSIX (2), also replacing (1) and whatever is read-only (0x40).
    for (class, flags) in [
        (FileRenameInfo, 0),
        (FileRenameInfoEx, 0),
        (FileRenameInfoEx, 2),
        (FileRenameInfoEx, 3),
        (FileRenameInfoEx, 0x43),
    ] {
        let folder = hold(&outer, DELETE | SYNCHRONIZE, ALL).unwrap();
        let target = long(&at.join("elsewhere"));
        let error = rename_as(&folder, class, flags, None, &target).unwrap_err();
        if class == FileRenameInfo {
            assert_eq!(code(&error), ERROR_ACCESS_DENIED);
        }
        assert_eq!(real_place(&grip).unwrap(), item);
    }
    drop(grip);

    // Mounted only in a folder, the folders around that one are on another volume.
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let place = |name: &str| temporary.path().join(name);
    let outer = directory(place("outer"));
    let mounted = directory(outer.join("mounted"));
    let mount = mounted.to_str().unwrap();
    let volume = expected("UNHOARD_TEST_VOLUME");
    let letter = disk.root.to_str().unwrap();
    let _mounting = until_dropped("mountvol", [mount, &volume], [mount, "/D"]);
    let hidden = until_dropped("mountvol", [letter, "/D"], [letter, &volume]);
    let hidden = Cell::new(Some(hidden));
    let below = Path::new(at.file_name().unwrap()).join("b.txt");
    let item = file(mounted.join(&below), 10);
    let bin = mounted.join("$RECYCLE.BIN");
    let unmount = || {
        let mut command = Command::new("mountvol");
        command
            .args([mount, "/D"])
            .output()
            .unwrap()
            .status
            .success()
    };
    remove_if_there(&bin);
    let held = || {
        for folder in [&outer, &mounted] {
            let error = fs::rename(folder, place("elsewhere")).unwrap_err();
            assert_eq!(code(&error), ERROR_SHARING_VIOLATION);
        }
        assert!(!unmount() && is_mount(&mounted));
    };
    let meanwhile = Meanwhile {
        held: &held,
        ..NOTHING
    };
    let (info, content) = step_by_step(&item, "UNH001", &meanwhile).unwrap();
    let entry = Entry::read(info, content.clone()).unwrap();
    assert_eq!(entry.original, item.to_str().unwrap());
    assert!(content.starts_with(&bin) && there(&content) && !there(&item));
    assert!(restore(&content) && there(&item));

    // This is why nobody may write to it: only kept from deletion, the volume is unmounted.
    let grip = hold(&item, GRIP, FILE_SHARE_READ).unwrap();
    let held = hold(&mounted, FILE_LIST_DIRECTORY, NO_DELETE).unwrap();
    assert!(unmount() && !is_mount(&mounted));
    let nowhere = real_place(&grip).unwrap_err();
    assert_eq!(nowhere.kind(), io::ErrorKind::NotFound);
    drop((grip, held));
    let again = Command::new("mountvol").args([mount, &volume]).status();
    assert!(again.unwrap().success());
    trace_told("after mountvol", &item);
    // And with nobody writing, whoever only writes its attributes still leads it elsewhere.
    let held = hold(&mounted, FILE_LIST_DIRECTORY, FILE_SHARE_READ).unwrap();
    let writing = hold(&mounted, FILE_WRITE_ATTRIBUTES, ALL).unwrap();
    set_junction(&writing, temporary.path()).unwrap();
    assert!(!is_mount(&mounted) && !there(&item));
    let back = format!(
        r"{}\",
        volume.strip_prefix(r"\\?\").unwrap().trim_end_matches('\\')
    );
    set_junction(&writing, Path::new(&back)).unwrap();
    assert!(is_mount(&mounted) && there(&item));
    drop((held, writing));
    trace_told("after the junction", &item);
    // Its mount point was rewritten by hand: for a moment Windows can tell no path behind it.
    let took = until_told(&item);
    disk.fact(format!(
        "mount point rewritten: its path told after {took} ms"
    ));

    // The volume gets its letter back, which is told before any folder: the second time it is
    // the place.
    let times = Cell::new(0);
    let give_back = || {
        times.set(times.get() + 1);
        drop(hidden.take());
    };
    let meanwhile = Meanwhile {
        asked: &give_back,
        ..NOTHING
    };
    let (info, content) = step_by_step(&item, "UNH003", &meanwhile).unwrap();
    let entry = Entry::read(info, content.clone()).unwrap();
    let real = disk.root.join(&below);
    assert_eq!(entry.original, real.to_str().unwrap());
    assert_eq!(times.get(), 2);
    assert!(content.starts_with(disk.bin()) && restore(&content) && there(&real));

    // A folder around it is exchanged for another with the same names in it. For a while Windows
    // may go on telling the old place, so that only opening it shows that it is another.
    let _hidden = until_dropped("mountvol", [letter, "/D"], [letter, &volume]);
    let elsewhere = place("exchanged");
    let real = elsewhere.join("mounted").join(&below);
    let times = Cell::new(0);
    let exchange = || {
        if times.replace(times.get() + 1) == 0 {
            let grip = hold(&item, FILE_READ_ATTRIBUTES, ALL).unwrap();
            fs::rename(&outer, &elsewhere).unwrap();
            // When it tells what differs between machines.
            match real_place(&grip) {
                Ok(told) => assert!([&item, &real].contains(&&told), "{told:?}"),
                Err(error) => assert_eq!(error.kind(), io::ErrorKind::NotFound),
            }
            fs::create_dir_all(item.parent().unwrap()).unwrap();
            file(&item, 20);
        }
    };
    let meanwhile = Meanwhile {
        asked: &exchange,
        ..NOTHING
    };
    let moved = step_by_step(&item, "UNH002", &meanwhile);
    disk.fact(format!(
        "exchanged: asked {} times, moved {}",
        times.get(),
        moved.is_ok()
    ));
    // When Windows tells the new place depends on the machine. Until then the item stays.
    if let Ok((info, content)) = moved {
        let entry = Entry::read(info, content.clone()).unwrap();
        assert_eq!(entry.original, real.to_str().unwrap());
        assert!(content.starts_with(&elsewhere) && !there(&real));
        assert_eq!(fs::metadata(&content).unwrap().len(), 10);
    } else {
        assert_eq!(moved, Err(No::Unknown));
        assert_eq!(fs::metadata(&real).unwrap().len(), 10);
    }
    // The other one is never touched.
    assert_eq!(fs::metadata(&item).unwrap().len(), 20);
    fs::remove_dir_all(&outer).unwrap();
    fs::rename(&elsewhere, &outer).unwrap();
}

/// What a name in a held folder that became a junction is refused with: `ERROR_CANT_RESOLVE_FILENAME`,
/// and on ReFS of some systems `ERROR_BAD_PATHNAME`.
const NOT_THROUGH: [u32; 2] = [ERROR_CANT_RESOLVE_FILENAME, ERROR_BAD_PATHNAME];

/// The folders of the Bin are held, so that nobody puts something else in their place.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_folders_of_the_bin_stay() {
    let disk = Disk::new();
    let at = disk.folder();
    let has_links = disk.file_system != "exFAT";
    let elsewhere = directory(at.join("elsewhere"));
    let volume = expected("UNHOARD_TEST_VOLUME");
    let clean = || {
        remove_if_there(&disk.bin());
        shell(&["query".into()]);
        disk.user_folder()
    };
    let user = clean();
    // Without its `desktop.ini` the folder is empty.
    let empty = || remove_if_there(&user.join("desktop.ini"));

    // Nobody else writes to a folder that is held sharing only reading, but who asks for no more
    // than to write its attributes is not kept from it, and that is enough to make it a junction.
    // Only something in it stops that. exFAT knows no junctions.
    for share in [FILE_SHARE_READ, NO_DELETE] {
        for access in [FILE_WRITE_DATA, FILE_WRITE_ATTRIBUTES] {
            for with_card in [false, true] {
                clean();
                empty();
                let held = hold(&user, BIN_ACCESS, share).unwrap();
                let card = with_card.then(|| new_card(&held, "card").unwrap());
                let turned = hold(&user, access, ALL)
                    .and_then(|folder| set_junction(&folder, &elsewhere))
                    .map_err(|error| code(&error));
                let expected = match (share, access) {
                    (FILE_SHARE_READ, FILE_WRITE_DATA) => Err(ERROR_SHARING_VIOLATION),
                    _ if !has_links => Err(ERROR_INVALID_FUNCTION),
                    _ if with_card => Err(ERROR_DIR_NOT_EMPTY),
                    _ => Ok(()),
                };
                assert_eq!(turned, expected, "{share} {access:x} {with_card}");
                if turned.is_ok() {
                    // What goes by the held folder does not go through the junction.
                    let error = code(&new_card(&held, "late").unwrap_err());
                    assert!(NOT_THROUGH.contains(&error), "{error}");
                    assert!(!there(&elsewhere.join("late")));
                }
                drop((card, held));
            }
        }
    }

    // Moving something in is writing to the folder, for us as for the Shell.
    for (share, works) in [(FILE_SHARE_READ, false), (NO_DELETE, true)] {
        clean();
        let held = hold(&user, BIN_ACCESS, share).unwrap();
        let below = user.strip_prefix(&disk.root).unwrap();
        for way in ["letter", "volume", "root", "Win32 with root"] {
            let item = file(disk.folder().join("a.txt"), 10);
            let grip = hold(&item, GRIP, FILE_SHARE_READ).unwrap();
            let name = format!("$R{way}.txt");
            let target = Path::new(&name);
            let class = FileRenameInfo;
            let moved = match way {
                "letter" => rename(&grip, &user.join(target)),
                "volume" => rename(&grip, &Path::new(&volume).join(below).join(target)),
                "root" => rename_into(&grip, &held, &name),
                _ => rename_as(&grip, class, 0, Some(&held), target),
            };
            let moved = moved.map_err(|error| code(&error));
            let expected = match way {
                "Win32 with root" if has_links => Err(ERROR_INVALID_PARAMETER),
                "Win32 with root" => Err(ERROR_INVALID_NAME),
                _ if works => Ok(()),
                _ => Err(ERROR_SHARING_VIOLATION),
            };
            assert_eq!(moved, expected, "{share} {way}");
            assert_eq!(moved.is_ok(), there(&user.join(target)));
            assert_eq!(moved.is_ok(), !there(&item));
        }
        drop(held);
        let files = [file(disk.folder().join("b.txt"), 10)];
        clean();
        let held = [&user, &disk.bin()].map(|path| hold(path, BIN_ACCESS, share).unwrap());
        let report = recycle(&files[0], USUAL, "refuse");
        let fate = disk.fate(&files);
        disk.fact(format!("Shell: shared {share}: {report}, {fate:?}"));
        let expected = if works {
            Fate::in_bin(1)
        } else {
            Fate::left(1)
        };
        assert_eq!(fate, expected, "{share}");
        if !works {
            drop(held);
            recycle(&files[0], USUAL, "refuse");
            assert_eq!(disk.fate(&files), Fate::in_bin(1));
        }
        // Moving something out is not.
        let _held = [&user, &disk.bin()].map(|path| hold(path, BIN_ACCESS, share).unwrap());
        assert!(restore(&disk.entries()[0].content) && there(&files[0]));
    }

    // At the last moment before the card.
    if has_links {
        clean();
        empty();
        let item = file(at.join("late.txt"), 10);
        let turn = || {
            let folder = hold(&user, FILE_WRITE_ATTRIBUTES, ALL).unwrap();
            set_junction(&folder, &elsewhere).unwrap();
        };
        let meanwhile = Meanwhile {
            counted: &turn,
            ..NOTHING
        };
        let refused = step_by_step(&item, "UNH001", &meanwhile);
        let Err(No::Failed(error)) = refused else {
            panic!("{refused:?}");
        };
        assert!(NOT_THROUGH.contains(&error) && there(&item));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    // Once there is a card nothing can be put in the place of the folders any more, and the Shell
    // goes on working.
    clean();
    empty();
    let item = file(at.join("a.txt"), 10);
    let older = file(at.join("older.txt"), 20);
    recycle(&older, USUAL, "refuse");
    let older_content = disk.entries()[0].content.clone();
    let other = file(at.join("other.txt"), 30);
    let others = [other.clone()];
    let carded = || {
        for folder in [&disk.bin(), &user] {
            let writing = hold(folder, FILE_WRITE_ATTRIBUTES, ALL).unwrap();
            assert!(set_junction(&writing, &elsewhere).is_err());
        }
        assert!(fs::rename(&user, at.join("user")).is_err());
        assert!(fs::rename(disk.bin(), at.join("bin")).is_err());
        assert!(fs::remove_file(user.join("$IUNH002.txt")).is_err());
        recycle(&other, USUAL, "refuse");
        assert_eq!(disk.fate(&others), Fate::in_bin(1));
        assert!(restore(&older_content) && there(&older));
    };
    let meanwhile = Meanwhile {
        carded: &carded,
        ..NOTHING
    };
    let (_, content) = step_by_step(&item, "UNH002", &meanwhile).unwrap();
    assert_eq!(listed().unwrap().len(), 2);
    assert!(restore(&content) && there(&item));
}

/// A card of ours never tells anything about a content that is not ours.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_card_is_taken_back() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let item = file(disk.folder().join("a.txt"), 10);
    let names = |name: &str| ['I', 'R'].map(|sign| user.join(format!("${sign}{name}.txt")));

    // Where there is such a content, no card is made, not even for a moment.
    let [info, _] = names("UNH001");
    file(user.join("$RUNH001.TXT"), 3);
    let carded = Cell::new(false);
    let meanwhile = Meanwhile {
        carded: &|| carded.set(true),
        ..NOTHING
    };
    let refused = step_by_step(&item, "UNH001", &meanwhile);
    assert_eq!(refused, Err(No::Failed(ERROR_ALREADY_EXISTS)));
    assert!(there(&item) && !there(&info) && !carded.get());

    // Whoever may only write the attributes of a card makes it one that stays, for the plain way.
    let folder = hold(&user, BIN_ACCESS, NO_DELETE).unwrap();
    let mut card = new_card(&folder, "$IUNH005.txt").unwrap();
    let [info, _] = names("UNH005");
    attributes(&info, "+R");
    let plain = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    let refused = set_info(&card, FileDispositionInfo, &plain).unwrap_err();
    assert_eq!(code(&refused), ERROR_ACCESS_DENIED);
    // Nothing is asked for, only whether it is known.
    let nothing = FILE_DISPOSITION_INFO_EX { Flags: 0 };
    let known = set_info(&card, FileDispositionInfoEx, &nothing);
    let known = known.map_err(|error| code(&error));
    let expected = match &*disk.file_system {
        "exFAT" => Err(ERROR_INVALID_PARAMETER),
        _ => Ok(()),
    };
    assert_eq!(known, expected);
    take_back(&mut card).unwrap();
    drop((card, folder));
    assert!(!there(&info));

    // One comes after the card, which somebody makes read-only or keeps mapped as well.
    for (name, is_mapped) in [("UNH002", false), ("UNH003", true)] {
        let [info, content] = names(name);
        let view = Cell::new(None);
        let change = || {
            attributes(&info, "+R");
            file(&content, 3);
            view.set(is_mapped.then(|| View::of(&info)));
        };
        let meanwhile = Meanwhile {
            carded: &change,
            ..NOTHING
        };
        let refused = step_by_step(&item, name, &meanwhile);
        // Newer versions of Windows remove also what is mapped, but not from exFAT.
        let stays = there(&info);
        disk.fact(format!("card: mapped {is_mapped}, stays {stays}"));
        assert!(!stays || is_mapped);
        assert!(stays || !is_mapped || disk.file_system != "exFAT");
        let expected = if stays { No::CardStays } else { No::Failed };
        assert_eq!(refused, Err(expected(ERROR_ALREADY_EXISTS)), "{name}");
        assert!(there(&item), "{name}");
        assert_eq!(fs::metadata(&content).unwrap().len(), 3, "{name}");
        assert_eq!(listed(), Some(Vec::new()), "{name}");
        assert_eq!(shell(&["query".into()]).query, [(0, 0, 0)], "{name}");
        drop(view.take());
        if stays {
            assert!(fs::read(&info).unwrap().iter().all(|byte| *byte == 0));
            // It tells nothing any more, so nobody knows how much room is taken.
            let refused = step_by_step(&item, "UNH004", &NOTHING);
            assert_eq!(refused, Err(No::Unknown));
        }
    }
}

/// Between the card and the move, the letter of the volume comes to stand for something else that
/// has a Bin with the same names in it.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_letter_changes_hands() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let item = file(disk.folder().join("a.txt"), 10);
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let decoy = temporary
        .path()
        .join(user.strip_prefix(&disk.root).unwrap());
    fs::create_dir_all(&decoy).unwrap();
    let letter = expected("UNHOARD_TEST_DRIVE");
    let volume = expected("UNHOARD_TEST_VOLUME");
    let undo = Cell::new(Vec::new());
    for (name, taken) in [("UNH001", false), ("UNH002", true)] {
        let [info, content] = ['I', 'R'].map(|sign| format!("${sign}{name}.txt"));
        file(decoy.join(&info), 3);
        let change = || {
            if taken {
                file(user.join(&content), 3);
            }
            let hidden = until_dropped("mountvol", [&letter, "/D"], [&letter, &volume]);
            let folder = temporary.path().to_str().unwrap();
            let given = until_dropped("subst", [&letter, folder], [&letter, "/D"]);
            assert_eq!(fs::metadata(user.join(&info)).unwrap().len(), 3);
            undo.set(vec![given, hidden]);
        };
        let meanwhile = Meanwhile {
            carded: &change,
            ..NOTHING
        };
        let moved = step_by_step(&item, name, &meanwhile);
        drop(undo.take());
        // What the other has is never touched.
        assert_eq!(fs::metadata(decoy.join(&info)).unwrap().len(), 3);
        assert!(!there(&decoy.join(&content)));
        if taken {
            assert_eq!(moved, Err(No::Failed(ERROR_ALREADY_EXISTS)));
            assert!(there(&item) && !there(&user.join(&info)));
            assert_eq!(fs::metadata(user.join(&content)).unwrap().len(), 3);
        } else {
            let (info, content) = moved.unwrap();
            let entry = Entry::read(info, content.clone()).unwrap();
            assert_eq!(entry.original, item.to_str().unwrap());
            assert!(!there(&item) && restore(&content) && there(&item));
        }
    }
}

fn link(link: &Path, target: &Path) {
    let mut command = Command::new("cmd");
    command.args(["/d", "/c", "mklink"]).arg(link).arg(target);
    assert!(command.output().unwrap().status.success());
}

fn remove_if_there(path: &Path) {
    if there(path) {
        remove(path);
    }
}

/// Cards that are whole but not as this Windows writes them, each with its content.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn cards_of_other_kinds() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let at = disk.folder();
    let version = |number: u64, path: &Path| card_of_version(number, path, 5);
    let first = |path: &Path| old_card(path, 5);
    let longer = |path: &Path| [version(2, path), vec![7; 10]].concat();
    /// What Windows does with an entry that has such a card.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Taken {
        AsItsOwn,
        /// Shown without a name, and whoever asks to restore it crashes.
        Crashes,
        NotSeen,
    }
    use Taken::{AsItsOwn, Crashes, NotSeen};
    type Make<'a> = &'a dyn Fn(&Path) -> Vec<u8>;
    let kinds: [(&str, Taken, Make); 4] = [
        ("version 1", AsItsOwn, &first),
        ("version 3", Crashes, &|path| version(3, path)),
        ("version 0", NotSeen, &|path| version(0, path)),
        ("more after the path", AsItsOwn, &longer),
    ];
    for (what, taken, make) in kinds {
        disk.reset();
        let original = at.join("old.txt");
        let content = file(user.join("$RUNH001.txt"), 5);
        let info = user.join("$IUNH001.txt");
        fs::write(&info, make(&original)).unwrap();
        let query = shell(&["query".into()]).query;
        let list = listed();
        let next = file(at.join("next.txt"), 10);
        let report = recycle(&next, USUAL, "refuse");
        let fate = disk.fate(std::slice::from_ref(&next));
        let kept = there(&content) && there(&info);
        let asked = attempt(RESTORE, content.to_str().unwrap(), 20);
        let crashed = asked.unwrap().is_err();
        let back = there(&original);
        if back {
            remove(&original);
        }
        // Once more, to be emptied.
        if !there(&content) {
            file(&content, 5);
        }
        fs::write(&info, make(&original)).unwrap();
        shell(&["empty".into()]);
        let stays = (there(&info), there(&content));
        let seen = taken != NotSeen;
        let count = if seen { (1, 5, 0) } else { (0, 0, 0) };
        assert_eq!(query, [count], "{what}");
        let (from, name) = match taken {
            AsItsOwn => (at.to_str().unwrap(), "old"),
            _ => ("", ""),
        };
        let entry = [content.to_str().unwrap(), from, name, "5"].map(str::to_owned);
        let expected = if seen { vec![entry] } else { Vec::new() };
        assert_eq!(list, Some(expected), "{what}");
        assert_eq!(back, taken == AsItsOwn, "{what}");
        assert_eq!(crashed, taken == Crashes, "{what}");
        assert_eq!(stays, (!seen, !seen), "{what}");
        assert!(report.asked[0].recycles(), "{what}");
        assert_eq!((fate, kept), (Fate::in_bin(1), true), "{what}");
    }
}

/// A file, a junction or a link where a folder of the Bin should be.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn something_in_the_place_of_the_bin() {
    let disk = Disk::new();
    let at = disk.folder();
    let has_links = disk.file_system != "exFAT";
    let kinds: &[(&str, bool)] = if has_links {
        &[
            ("file", true),
            ("file", false),
            ("junction", true),
            ("junction", false),
            ("link", true),
            ("link", false),
        ]
    } else {
        &[("file", true)]
    };
    for (count, &(kind, outer)) in kinds.iter().enumerate() {
        disk.reset();
        if there(&disk.bin()) {
            remove(&disk.bin());
        }
        assert_eq!(shell(&["query".into()]).query, [(0, 0, 0)]);
        let user = disk.user_folder();
        assert!(real_folder(&disk.bin()).is_some() && real_folder(&user).is_some());
        let rights = [access(&disk.bin()), access(&user)];

        let place = if outer { disk.bin() } else { user.clone() };
        let what = format!("{kind} for {}", if outer { "all" } else { "the user" });
        remove(&place);
        // As sound as the real one, but elsewhere.
        let elsewhere = disk.root.join(format!("elsewhere {count}"));
        if kind == "file" {
            file(&place, 0);
        } else {
            directory(&elsewhere);
            set_access(&elsewhere, &rights[usize::from(!outer)]);
            if outer {
                let inner = directory(elsewhere.join(user.file_name().unwrap()));
                set_access(&inner, &rights[1]);
            }
            if kind == "link" {
                let mut command = Command::new("cmd");
                command.args(["/d", "/c", "mklink", "/D"]);
                let output = command.arg(&place).arg(&elsewhere).output();
                assert!(output.unwrap().status.success(), "{what}");
            } else {
                junction(&place, &elsewhere);
            }
        }
        // Opened itself, it tells what it is.
        assert!(real_folder(&place).is_none(), "{what}");

        let asked = shell(&["query".into()]);
        let new = file(at.join(format!("new {count}.txt")), 10);
        let report = recycle(&new, USUAL, "refuse");
        let left = there(&new);
        if !left {
            file(&new, 10);
        }
        let moved = own(&user, &new, "UNH001", 10);
        let list = listed();
        if kind == "file" {
            assert!(left && moved.is_err() && there(&new), "{what}");
            // On exFAT a window seems to wait for an answer.
            assert_eq!(asked.hung, !has_links, "{what}");
            if has_links {
                let error = if outer { ERROR_NO_BIN } else { E_FAIL };
                assert_eq!(asked.query, [(0, 0, error)], "{what}");
                assert!(!report.asked[0].recycles(), "{what}");
            }
        } else {
            // Nothing stops a move that does not look: it ends elsewhere.
            let (_, content) = moved.unwrap();
            let real = content.strip_prefix(&place).unwrap();
            assert!(there(&elsewhere.join(real)) && !there(&new), "{what}");
            // Windows itself follows the outer one, and does not see what is behind the inner.
            let error = if outer { 0 } else { E_FAIL };
            assert_eq!(asked.query, [(0, 0, error)], "{what}");
            assert_eq!(
                (report.asked[0].recycles(), left),
                (outer, !outer),
                "{what}"
            );
            assert_eq!(list.unwrap().len(), if outer { 2 } else { 0 }, "{what}");
            assert_eq!(restore(&content), outer, "{what}");
        }
        remove(&place);
    }
    if there(&disk.bin()) {
        remove(&disk.bin());
    }
}

/// Marks the run of this program that has the restricted token.
const AS_STANDARD_USER: &str = "as-standard-user";
/// What that run exits with once all it checks holds.
const PASSED: i32 = 42;

/// The same user, without the rights of the administrators.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn without_rights() {
    // `--skip` with a name no test has only carries the mark.
    if env::args().any(|argument| argument == AS_STANDARD_USER) {
        without_rights_inside();
        std::process::exit(PASSED);
    }
    let disk = Disk::new();
    let run = || {
        let arguments =
            format!("--exact without_rights --ignored --nocapture --skip {AS_STANDARD_USER}");
        let code = run_with_token(&restricted_token(), &arguments, Duration::from_secs(300));
        assert_eq!(
            code, PASSED as u32,
            "the run without administrator rights failed"
        );
    };
    if disk.file_system != "exFAT" {
        // One that its folder lets others only read.
        let theirs = directory(disk.root.join("theirs"));
        let output = Command::new("icacls")
            .arg(&theirs)
            .args(["/inheritance:r", "/grant", "*S-1-5-32-544:(OI)(CI)F"])
            .args(["*S-1-5-32-545:(OI)(CI)RX"])
            .output();
        assert!(output.unwrap().status.success());
        file(theirs.join("theirs.txt"), 10);
    }
    // In the Bin that the administrator made, and in one made without rights.
    shell(&["query".into()]);
    run();
    disk.reset();
    remove(&disk.bin());
    run();
    disk.reset();
    remove(&disk.bin());
}

fn without_rights_inside() {
    assert!(!is_elevated());
    let (root, volume) = drive();
    let disk = Disk {
        root,
        file_system: volume.file_system,
        total: volume.total,
        made: Cell::new(0),
    };
    let made = !there(&disk.bin());
    assert_eq!(shell(&["query".into()]).query, [(0, 0, 0)]);
    let user = disk.user_folder();
    let lasting = disk.file_system != "exFAT";
    if lasting {
        // The same list whoever made it.
        let rights = access(&user);
        let list = format!("D:P{}", only_for_the_user("OICI"));
        assert_eq!(list_of(&rights), list);
        // An administrator leaves the folder to the group.
        let owner = if made { this_user() } else { "BA".to_owned() };
        assert!(rights.starts_with(&format!("O:{owner}D:")), "{rights}");
    }
    assert!(real_folder(&disk.bin()).is_some() && real_folder(&user).is_some());

    let at = disk.folder();
    let single = file(at.join("own.txt"), 1000);
    let (folder, files) = small_folder(at.join("own folder"));
    let ids = [id(&single), id(&folder)];
    let rights = access(&single);
    let (info, content) = own(&user, &single, "UNH001", 1000).unwrap();
    let (_, folder_content) = own(&user, &folder, "UNH002", 20).unwrap();
    assert_eq!(access(&content), rights);
    assert_eq!([id(&content), id(&folder_content)] == ids, lasting);
    assert_eq!(listed().unwrap().len(), 2);
    assert_eq!(shell(&["query".into()]).query, [(2, 1020, 0)]);
    assert!(restore(&content) && restore(&folder_content));
    assert!(there(&single) && files.iter().all(|file| there(file)));

    let by_shell = file(at.join("shell.txt"), 10);
    recycle(&by_shell, USUAL, "refuse");
    let entry = disk.entries();
    let entry = entry.iter().find(|entry| there(&entry.content)).unwrap();
    assert_eq!(access(&info), access(&entry.card));

    if lasting {
        let card = format!("O:{}D:{}", this_user(), only_for_the_user(""));
        assert_eq!(access(&info), card);
        // What the user may not delete is not even opened for it.
        let theirs = disk.root.join("theirs").join("theirs.txt");
        let error = own(&user, &theirs, "UNH003", 10).unwrap_err();
        assert_eq!(code(&error), ERROR_ACCESS_DENIED);
        assert!(there(&theirs) && !there(&user.join("$IUNH003.txt")));
    }
}

/// Runs a command that undoes what a test did to the machine, also if the test fails.
struct Undo(&'static str, Vec<String>);

impl Drop for Undo {
    fn drop(&mut self) {
        let _ = Command::new(self.0).args(&self.1).output();
    }
}

/// Runs the command, and `undo` with the same program once dropped.
fn until_dropped(program: &'static str, arguments: [&str; 2], undo: [&str; 2]) -> Undo {
    let output = Command::new(program).args(arguments).output().unwrap();
    assert!(output.status.success(), "{program} {arguments:?}");
    Undo(program, undo.map(str::to_owned).to_vec())
}

/// Every case that the Shell deletes for good goes to the Bin by handle, whole or not at all, and
/// Windows brings it back.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn moved_by_handle() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let lasting = disk.file_system != "exFAT";
    for (class, works) in [(FileRenameInfo, true), (FileRenameInfoEx, lasting)] {
        let make = || {
            let item = file(disk.folder().join("a.txt"), 10);
            let held = hold(&item, DELETE | SYNCHRONIZE, FILE_SHARE_READ).unwrap();
            (item, held)
        };
        let (item, held) = make();
        let target = user.join(format!("$RWAY{class:03}.txt"));
        let moved = rename_as(&held, class, 0, None, &long(&target));
        let error = moved.err().map(|error| code(&error));
        let expected = (!works).then_some(ERROR_INVALID_PARAMETER);
        assert_eq!(error, expected, "{class}");
        assert_eq!((there(&target), there(&item)), (works, !works));
        // A name that is taken stays what it is.
        file(user.join(format!("$RTAKEN{class}")), 3);
        let (item, held) = make();
        let taken = user.join(format!("$RTAKEN{class}"));
        let error = rename_as(&held, class, 0, None, &long(&taken)).unwrap_err();
        if works {
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        }
        assert!(there(&item) && fs::metadata(&taken).unwrap().len() == 3);
    }
    let mut count = 0;
    for (name, _, prepare) in cases(&disk) {
        if name == "network share" {
            continue;
        }
        disk.reset();
        let at = disk.folder();
        let case = prepare(&disk, &at);
        count += 1;
        let before = id(&case.item);
        let moved = own(&user, &case.item, &format!("UNH{count:03}"), 10);
        let fate = disk.fate(&case.files);
        assert_eq!(moved.is_err(), !case.held.is_empty(), "{name}: {moved:?}");
        match moved {
            Ok((_, content)) => {
                assert_eq!(fate, case.whole(), "{name}");
                assert_eq!(id(&content) == before, lasting, "{name}");
                assert!(restore(&content), "{name}");
                assert_eq!(id(&case.item) == before, lasting, "{name}");
            }
            Err(error) => {
                let itself = name == "file open, no sharing";
                let expected = if itself {
                    ERROR_SHARING_VIOLATION
                } else {
                    ERROR_ACCESS_DENIED
                };
                assert_eq!(code(&error), expected, "{name}");
            }
        }
        let all = Fate::left(case.files.len() as u32);
        assert_eq!(disk.fate(&case.files), all, "{name}");
        drop(case.held);
        remove(&at);
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn an_entry_of_our_own() {
    let disk = Disk::new();
    set_volume("MaxCapacity", QUOTA);
    let at = disk.folder();
    if disk.file_system != "exFAT" {
        // What is created in it then says which access it has from there, as on any system disk.
        grant(&at, "*S-1-5-11:(OI)(CI)M");
    }
    let by_shell = file(at.join("first.txt"), 10);
    recycle(&by_shell, USUAL, "refuse");
    let user = disk.user_folder();
    let theirs = disk.entries().remove(0);

    // Shown as those of Windows, with the original folder and the size of the card.
    let single = file(at.join("own.txt"), 1000);
    let (folder, _) = small_folder(at.join("own folder"));
    let rights = [access(&single), access(&folder)];
    let (info, content) = own(&user, &single, "UNH001", 1000).unwrap();
    let (_, folder_content) = own(&user, &folder, "UNH002", 20).unwrap();
    assert_eq!(access(&info), access(&theirs.card));
    assert_eq!([access(&content), access(&folder_content)], rights);
    let shown = |path: &Path, name: &str, size: u64| {
        let from = at.to_str().unwrap().to_owned();
        [
            path.to_str().unwrap().to_owned(),
            from,
            name.to_owned(),
            size.to_string(),
        ]
    };
    let list = listed().unwrap();
    disk.fact(format!("listed {list:?}"));
    for entry in [
        shown(&theirs.content, "first", 10),
        shown(&content, "own", 1000),
        shown(&folder_content, "own folder", 20),
    ] {
        assert!(list.contains(&entry), "{entry:?}");
    }
    assert_eq!(list.len(), 3);
    assert_eq!(shell(&["query".into()]).query, [(3, 1030, 0)]);
    assert!(restore(&content) && restore(&folder_content));
    let back = [access(&single), access(&folder)];
    assert_eq!(back, rights);
    assert!(there(&info));

    // To a folder that is no longer there.
    let gone = directory(at.join("gone"));
    let item = file(gone.join("lost.txt"), 5);
    let (_, content) = own(&user, &item, "UNH005", 5).unwrap();
    fs::remove_dir(&gone).unwrap();
    assert!(restore(&content) && there(&item));

    // Interrupted at every point.
    disk.wipe();
    let whole = card(&at.join("cut.txt"), 5);
    fs::write(user.join("$IUNH010.txt"), &whole).unwrap();
    let zeros = vec![0; whole.len()];
    for (name, bytes) in [
        ("UNH011", None),
        ("UNH012", Some(&whole[..0])),
        ("UNH013", Some(&whole[..20])),
        ("UNH014", Some(&whole[..whole.len() - 6])),
        ("UNH015", Some(&zeros[..])),
        ("UNH016", Some(&whole[..])),
    ] {
        file(user.join(format!("$R{name}.txt")), 5);
        if let Some(bytes) = bytes {
            fs::write(user.join(format!("$I{name}.txt")), bytes).unwrap();
        }
    }
    let files = || {
        let list = fs::read_dir(&user).unwrap();
        let names = list.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.filter(|name| name.starts_with('$')).collect();
        names.sort();
        names
    };
    let before = files();
    let only = shown(&user.join("$RUNH016.txt"), "cut", 5);
    assert_eq!(listed().unwrap(), [only]);
    assert_eq!(shell(&["query".into()]).query, [(1, 5, 0)]);
    recycle(&file(at.join("next.txt"), 10), USUAL, "refuse");
    let after = files();
    assert!(before.iter().all(|name| after.contains(name)), "{after:?}");
    // Emptying the Bin leaves on the disk what is not shown.
    shell(&["empty".into()]);
    let mut stay = before;
    stay.retain(|name| !name.contains("UNH016"));
    assert_eq!(files(), stay);

    // More than the Bin may hold.
    disk.wipe();
    let huge = file(at.join("huge.bin"), 30 * MB);
    own(&user, &huge, "UNH021", 30 * MB).unwrap();
    assert_eq!(listed().unwrap().len(), 1);
    recycle(&file(at.join("tiny.bin"), 10), USUAL, "refuse");
    assert_eq!(disk.fate(&[huge]), Fate::in_bin(1));
}

/// Gives a folder this access list as it is: `Set-Acl` would put the entries in an order of its own.
fn set_access(folder: &Path, rights: &str) {
    let mut descriptor = ptr::null_mut();
    // SAFETY: the names are null-terminated; the descriptor that Windows allocates is freed once
    // used.
    unsafe {
        done(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(rights).as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        ));
        let set = SetFileSecurityW(
            wide(long(folder)).as_ptr(),
            DACL_SECURITY_INFORMATION,
            descriptor,
        );
        done(set);
        LocalFree(descriptor.cast());
    }
    assert_eq!(list_of(&access(folder)), list_of(rights));
}

/// The access list alone, without the owner.
fn list_of(rights: &str) -> &str {
    &rights[rights.find("D:").unwrap()..]
}

/// What Windows makes of a Bin whose folders are not as it makes them.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_bin_of_our_own() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let folders = disk.bin_folders();
    let has_access = disk.file_system != "exFAT";
    let at = disk.folder();
    let rights: Vec<String> = folders.iter().map(|path| access(path)).collect();
    let ini = fs::read(user.join("desktop.ini")).unwrap();
    let everyone = |folder: &Path| grant(folder, "*S-1-1-0:(OI)(CI)F");
    for (what, good) in [
        ("inherited access", !has_access),
        ("access of Windows", true),
        ("no desktop.ini", true),
        ("open to everyone", !has_access),
        ("only the outer folder open to everyone", true),
        ("order 0 2 1", true),
        ("order 1 0 2", true),
        ("order 1 2 0", true),
        ("order 2 0 1", true),
        ("order 2 1 0", true),
    ] {
        if what.starts_with("order") && !has_access {
            continue;
        }
        remove(&disk.bin());
        for (folder, rights) in folders.iter().zip(&rights) {
            fs::create_dir(folder).unwrap();
            if has_access && what != "inherited access" {
                set_access(folder, rights);
            }
        }
        if what != "no desktop.ini" {
            fs::write(user.join("desktop.ini"), &ini).unwrap();
        }
        if has_access && what == "open to everyone" {
            everyone(&user);
        }
        if has_access && what.starts_with("only") {
            everyone(&disk.bin());
        }
        if let Some(order) = what.strip_prefix("order ") {
            let list = list_of(&rights[1]);
            let entries: Vec<&str> = list["D:P(".len()..list.len() - 1].split(")(").collect();
            assert_eq!(entries.len(), 3, "{list}");
            let order = order
                .split(' ')
                .map(|at| entries[at.parse::<usize>().unwrap()]);
            let other = format!("D:P({})", order.collect::<Vec<_>>().join(")("));
            assert_ne!(other, list);
            set_access(&user, &other);
        }
        let item = file(at.join("item.txt"), 7);
        let (_, content) = own(&user, &item, "UNH030", 7).unwrap();
        let query = shell(&["query".into()]).query;
        let after = access(&user);
        let list = listed().map(|list| list.len());
        let next = file(at.join("next.txt"), 10);
        let report = recycle(&next, USUAL, "refuse");
        let fate = disk.fate(&[item.clone(), next.clone()]);
        let told = report.asked.first().is_some_and(|asked| !asked.recycles());
        let back = there(&content) && restore(&content);
        disk.fact(format!(
            "bin with {what}: query {query:x?}, access after {after}, listed {list:?} | \
             {report}| {fate:?} restored {back}"
        ));
        assert_eq!(list.unwrap_or(0), usize::from(good), "{what}");
        assert_eq!((!told, back), (good, good), "{what}");
        assert_eq!(query == [(1, 7, 0)], good, "{what}");
        assert_eq!(fate.gone, 0, "{what}");
        for path in [item, next] {
            if there(&path) {
                remove(&path);
            }
        }
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn other_ways_to_the_disk() {
    let disk = Disk::new();
    set_volume("MaxCapacity", QUOTA);
    let at = disk.folder();
    let query = |root: &Path| shell(&[format!("query\t{}", root.display())]).query;
    let originals = || -> Vec<String> {
        let there = disk
            .entries()
            .into_iter()
            .filter(|entry| there(&entry.content));
        there.map(|entry| entry.original).collect()
    };

    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let mounted = temporary.path().join("mounted");
    fs::create_dir(&mounted).unwrap();
    let mount = mounted.to_str().unwrap();
    let volume = expected("UNHOARD_TEST_VOLUME");
    let mounting = until_dropped("mountvol", [mount, &volume], [mount, "/D"]);
    let inner = mounted.join(at.file_name().unwrap());
    let path = file(inner.join("a.txt"), 10);
    recycle(&path, USUAL, "refuse");
    // In the Bin of the disk, with the original place as it was asked for.
    assert_eq!(originals(), [path.to_str().unwrap()]);
    set_volume("NukeOnDelete", 1);
    let path = file(inner.join("b.txt"), 10);
    let report = recycle(&path, USUAL, "refuse");
    assert!(!report.asked[0].recycles() && there(&path));
    set_volume("NukeOnDelete", 0);
    assert_eq!(query(&mounted.join("")), [(1, 10, 0)]);

    // By handle, with the place that the item itself tells.
    disk.wipe();
    let user = disk.user_folder();
    let (_, content) = own(&user, &path, "UNH001", 10).unwrap();
    let real = at.join("b.txt");
    assert_eq!(originals(), [real.to_str().unwrap()]);
    assert_eq!(listed().unwrap().len(), 1);
    assert!(restore(&content) && there(&real));

    // With no letter, first in that folder alone and then nowhere.
    disk.wipe();
    let letter = disk.root.to_str().unwrap();
    let hidden = until_dropped("mountvol", [letter, "/D"], [letter, &volume]);
    let user = mounted.join(user.strip_prefix(&disk.root).unwrap());
    let (info, content) = own(&user, &path, "UNH002", 10).unwrap();
    let entry = Entry::read(info, content.clone()).unwrap();
    assert_eq!(entry.original, path.to_str().unwrap());
    let shown = [&content, &inner, Path::new("b"), Path::new("10")];
    let shown = shown.map(|text| text.to_str().unwrap().to_owned());
    assert_eq!(listed_on(mount).unwrap(), [shown]);
    assert!(restore(&content) && there(&path));
    // The Bin is made for the folder where the volume is mounted, with no letter to ask with.
    remove(&mounted.join("$RECYCLE.BIN"));
    let root = root_of(&path);
    assert_eq!(root, mounted.join(""));
    assert_eq!(
        answer(ASK, root.to_str().unwrap(), 30).as_deref(),
        Some("0")
    );
    assert!(there(&user));
    drop(mounting);
    let nowhere = Path::new(&volume).join(real.strip_prefix(&disk.root).unwrap());
    let opened = OpenOptions::new()
        .access_mode(DELETE | SYNCHRONIZE)
        .share_mode(FILE_SHARE_READ)
        .open(&nowhere);
    let place = real_place(&opened.unwrap());
    drop(hidden);
    assert_eq!(place.unwrap_err().kind(), io::ErrorKind::NotFound);
    assert!(there(&real));

    let mut letters = "QRPO".chars();
    let letter = letters.find(|letter| !Path::new(&format!(r"{letter}:\")).exists());
    let drive = format!("{}:", letter.unwrap());
    let folder = at.to_str().unwrap();
    let substituted = until_dropped("subst", [&drive, folder], [&drive, "/D"]);
    let path = file(format!(r"{drive}\subst.txt"), 10);
    let report = recycle(&path, USUAL, "refuse");
    assert!(!report.asked[0].recycles() && there(&path));
    // Asking for a Bin tells the places that have none.
    let none = [(0, 0, ERROR_NO_BIN)];
    assert_eq!(query(Path::new(&format!(r"{drive}\"))), none);
    // By handle it goes to the Bin of the disk, and comes back also when the letter is gone.
    disk.wipe();
    let (_, content) = own(&disk.user_folder(), &path, "UNH003", 10).unwrap();
    drop(substituted);
    let real = at.join("subst.txt");
    assert_eq!(originals(), [real.to_str().unwrap()]);
    assert!(restore(&content) && there(&real));

    let share = format!(r"\\localhost\{}$\", &disk.root.to_str().unwrap()[..1]);
    assert_eq!(query(Path::new(&share)), none);
}

/// The Bin holds more than it may: what makes Windows drop the oldest entries?
#[test]
#[ignore = "only on the virtual disks of CI"]
fn who_makes_room() {
    let disk = Disk::new();
    let last = |at: &Path| file(at.join("e"), 6 * MB);
    let by_explorer = "$t = [Type]::GetTypeFromCLSID('9BA05972-F6A8-11CF-A442-00A0C90A8F39'); \
        $w = [Activator]::CreateInstance($t); \
        if ($w.Count -eq 0) { Start-Process explorer 'C:\\'; Start-Sleep 8 }; \
        $p = $env:UNHOARD_ARGUMENT; $a = $w.Item(0).Document.Application; \
        $a.NameSpace((Split-Path $p)).ParseName((Split-Path $p -Leaf)).InvokeVerb('delete'); \
        for ($n = 0; $n -lt 50 -and (Test-Path $p); $n++) { Start-Sleep -Milliseconds 100 }; \
        \"left $(Test-Path $p)\"";
    let by_old_call = "Add-Type -AssemblyName Microsoft.VisualBasic; \
        [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($env:UNHOARD_ARGUMENT, \
        'OnlyErrorDialogs', 'SendToRecycleBin'); Start-Sleep 3";
    let restart = "Stop-Process -Name explorer -Force; Start-Sleep 3; \
        if (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Process explorer }";
    type Act<'a> = &'a dyn Fn(&Path) -> String;
    let ways: [(&str, u64, Act); 8] = [
        ("nothing", 10, &|_| String::new()),
        ("a deletion by a process that goes on", 1, &|at| {
            let delete = format!("delete\t{}", last(at).display());
            shell(&[delete, "wait\t10".into()]).to_string()
        }),
        ("the Bin is listed", 5, &|_| {
            format!("{:?}", listed().map(|list| list.len()))
        }),
        ("the Bin is opened", 10, &|_| {
            Command::new("explorer")
                .arg("shell:RecycleBinFolder")
                .status()
                .unwrap();
            String::new()
        }),
        ("a deletion by SHFileOperation", 5, &|at| {
            format!("{:?}", answer(by_old_call, last(at).to_str().unwrap(), 30))
        }),
        ("a deletion by Explorer", 30, &|at| {
            format!("{:?}", answer(by_explorer, last(at).to_str().unwrap(), 40))
        }),
        ("a full disk", 20, &|at| {
            let free = "(Get-PSDrive $env:UNHOARD_ARGUMENT).Free";
            let letter = &disk.root.to_str().unwrap()[..1];
            let free = || powershell(free, letter).parse::<u64>().unwrap();
            file(at.join("filler"), free() - 9 * MB);
            let report = recycle(&last(at), USUAL, "refuse").to_string();
            format!("{report}, {} free", free())
        }),
        ("Explorer starts again", 200, &|_| {
            format!("{:?}", answer(restart, "", 20))
        }),
    ];
    for (what, seconds, act) in ways {
        disk.reset();
        set_volume("MaxCapacity", QUOTA);
        let at = disk.folder();
        // Neither in the order of the names nor in that of the dates.
        for name in ["d", "a", "c", "b", "f"] {
            recycle(&file(at.join(name), 6 * MB), USUAL, "refuse");
            thread::sleep(Duration::from_millis(20));
        }
        let before = names(&disk);
        let told = act(&at);
        let added = what.starts_with("a deletion") || what == "a full disk";
        let started = Instant::now();
        let mut after = names(&disk);
        while after.contains('d') && started.elapsed() < Duration::from_secs(seconds) {
            thread::sleep(Duration::from_millis(200));
            after = names(&disk);
        }
        thread::sleep(Duration::from_secs(1));
        let due = get(HKEY_CURRENT_USER, &volume_key(), "NeedToPurge");
        let time = started.elapsed().as_secs();
        disk.fact(format!(
            "room, {what} ({told}): {before} | {time} s: {} | due {due:?}",
            names(&disk)
        ));
        // Nothing was seen to do it.
        let last = if added { " e" } else { "" };
        assert_eq!(names(&disk), format!("{before}{last}"), "{what}");
        remove(&at);
    }
}
