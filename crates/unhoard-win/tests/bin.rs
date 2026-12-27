//! How the Recycle Bin of Windows behaves, found out on virtual disks that CI creates and
//! throws away. What is found is written in `docs/recycle-bin.md`.
//!
//! Every deletion happens in a process of its own (`worker`), as the Shell keeps settings in
//! memory and may wait for an answer to a window that nobody sees.

#![cfg(windows)]

#[path = "support/ci_disk.rs"]
mod ci_disk;

use std::cell::Cell;
use std::fmt::{self, Display};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::mem::{self, offset_of};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, ptr};

use unhoard_win::volume::is_elevated;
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
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_RENAME_INFO, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileRenameInfo, FileRenameInfoEx,
    GetFileInformationByHandle, SYNCHRONIZE, SetFileInformationByHandle,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, RRF_RT_REG_DWORD, RegDeleteKeyValueW,
    RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};

use crate::ci_disk::{drive, expected, wide};

const NO_WINDOWS: u32 = 0x4 | 0x10 | 0x200 | 0x400;
const NUKE_WARNING: u32 = 0x4000;
const RECYCLE_ON_DELETE: u32 = 0x8_0000;
const USUAL: u32 = NO_WINDOWS | RECYCLE_ON_DELETE;
const TSF_DELETE_RECYCLE_IF_POSSIBLE: u32 = 0x80;
const E_ABORT: u32 = 0x8000_4004;
const E_FAIL: u32 = 0x8000_4005;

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
    let text = text.join().unwrap();
    assert!(status.success(), "{script}: {text}");
    Some(text.trim().to_owned())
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

/// The access list of a file or folder, in the language of Windows.
fn access(path: &Path) -> String {
    let script = "(Get-Acl -LiteralPath $env:UNHOARD_ARGUMENT).Sddl";
    powershell(script, path.to_str().unwrap())
}

// The disk and what is on it.

struct Disk {
    root: PathBuf,
    file_system: String,
    made: Cell<u32>,
}

impl Disk {
    /// With the settings of a disk never seen before and nothing in its Bin.
    fn new() -> Self {
        let (root, volume) = drive();
        let disk = Self {
            root,
            file_system: volume.file_system,
            made: Cell::new(0),
        };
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
        self.made.set(self.made.get() + 1);
        let name = format!("{}-{}", std::process::id(), self.made.get());
        let path = self.root.join(name);
        fs::create_dir(&path).unwrap();
        path
    }

    fn bin(&self) -> PathBuf {
        self.root.join("$RECYCLE.BIN")
    }

    /// `$RECYCLE.BIN` and the folders in it that belong to a user.
    fn bin_folders(&self) -> Vec<PathBuf> {
        let Ok(list) = fs::read_dir(self.bin()) else {
            return Vec::new();
        };
        let users = list
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir() && path.file_name().unwrap().to_str().unwrap() > "S-");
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
        &["/c", "rd", "/s", "/q"]
    } else {
        &["/c", "del", "/f", "/q", "/a"]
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

fn id(path: &Path) -> u64 {
    let file = hold(path, FILE_READ_ATTRIBUTES, ALL).unwrap();
    // SAFETY: every bit pattern is valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { mem::zeroed() };
    // SAFETY: `info` is writable for its size.
    let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    assert_ne!(read, 0, "{}", io::Error::last_os_error());
    u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)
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
        "" | "refuse" | "never" | "fail" => {}
        _ => panic!("{rule}"),
    }
}

#[implement(IFileOperationProgressSink)]
struct Sink {
    rules: Vec<String>,
    asked: AtomicBool,
    quiet: bool,
    bin: PathBuf,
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
    fn cards(&self) -> usize {
        let count = |path: &Path| {
            fs::read_dir(path).map_or(0, |list| {
                list.filter(|entry| {
                    let name = entry.as_ref().unwrap().file_name();
                    name.to_str().unwrap().starts_with("$I")
                })
                .count()
            })
        };
        let users = fs::read_dir(&self.bin).into_iter().flatten();
        count(&self.bin)
            + users
                .map(|user| count(&user.unwrap().path()))
                .sum::<usize>()
    }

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
        if !self.quiet || !recycles {
            let cards = self.cards();
            println!("EV\tpre\t{flags:x}\t{cards}\t{}", name_of(item));
        }
        if !self.asked.swap(true, Ordering::Relaxed) {
            for rule in &self.rules {
                meddle(rule);
            }
        }
        let refused = self.has("never") || self.has("refuse") && !recycles;
        if refused {
            return Err(HRESULT(E_ABORT as i32).into());
        }
        if self.has("fail") && !recycles {
            return Err(HRESULT(E_FAIL as i32).into());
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
        if !self.quiet || result.0 < 0 {
            println!(
                "EV\tpost\t{flags:x}\t{}\t{}\t{:x}\t{}",
                self.cards(),
                name_of(item),
                result.0,
                name_of(new)
            );
        }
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

fn delete(root: &Path, path: &Path, flags: u32, rules: &[String], quiet: bool) {
    assert!(on_test_disk(root, path), "{}", path.display());
    let sink: IFileOperationProgressSink = Sink {
        rules: rules.to_vec(),
        asked: AtomicBool::new(false),
        quiet,
        bin: root.join("$RECYCLE.BIN"),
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
    if !quiet || result != 0 || aborted {
        println!("EV\tdone\t{result:x}\t{aborted}");
    }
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
    let mut quiet = false;
    let mut threads = COINIT_APARTMENTTHREADED;
    let mut started = false;
    let stop = Arc::new(AtomicBool::new(false));
    let mut meddlers = Vec::new();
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
            "quiet" => quiet = true,
            "delete" => delete(&root, Path::new(rest), flags, &rules, quiet),
            "each" => {
                for entry in fs::read_dir(rest).unwrap() {
                    delete(&root, &entry.unwrap().path(), flags, &rules, quiet);
                }
            }
            "volume" => {
                let (name, value) = rest.split_once('=').unwrap();
                set_volume(name, value.parse().unwrap());
            }
            "toggle" => {
                let (name, values) = rest.split_once('=').unwrap();
                let (one, two) = values.split_once('/').unwrap();
                let values = [one.parse().unwrap(), two.parse().unwrap()];
                let (name, stop) = (name.to_owned(), Arc::clone(&stop));
                meddlers.push(thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        for value in values {
                            set_volume(&name, value);
                            thread::sleep(Duration::from_micros(300));
                        }
                    }
                }));
            }
            "query" => {
                let mut info = SHQUERYRBINFO {
                    cbSize: size_of::<SHQUERYRBINFO>() as u32,
                    ..Default::default()
                };
                let name = HSTRING::from(root.as_os_str());
                // SAFETY: `info` is writable and knows its size.
                let result = unsafe { SHQueryRecycleBinW(&name, &mut info) };
                let (items, size) = (info.i64NumItems, info.i64Size);
                println!("EV\tquery\t{items}\t{size}\t{:?}", result.err());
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
    stop.store(true, Ordering::Relaxed);
    for meddler in meddlers {
        meddler.join().unwrap();
    }
    println!("EV\tend");
}

#[derive(Clone, Debug)]
struct Asked {
    after: bool,
    flags: u32,
    cards: usize,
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
    query: Vec<(u64, u64)>,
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
                cards: fields[3].parse().unwrap(),
                path: fields[4].to_owned(),
                result: fields.get(5).map_or(0, |_| hex(5)),
                new: fields.get(6).unwrap_or(&"-").to_string(),
            }),
            "done" => report.done.push((hex(2), fields[3].to_owned())),
            "query" => report
                .query
                .push((fields[2].parse().unwrap(), fields[3].parse().unwrap())),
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
    rename_as(item, FileRenameInfo, None, &long(target))
}

fn rename_as(item: &File, class: i32, folder: Option<&File>, target: &Path) -> io::Result<()> {
    let name: Vec<u16> = wide(target);
    let length = (name.len() - 1) * 2;
    let size = offset_of!(FILE_RENAME_INFO, FileName) + name.len() * 2;
    let mut buffer = vec![0u64; size.div_ceil(8)];
    let info: *mut FILE_RENAME_INFO = buffer.as_mut_ptr().cast();
    // SAFETY: the buffer is aligned and large enough for the header and the name.
    let renamed = unsafe {
        (*info).RootDirectory = folder.map_or(ptr::null_mut(), |folder| folder.as_raw_handle());
        (*info).FileNameLength = length as u32;
        let to = (&raw mut (*info).FileName).cast::<u16>();
        ptr::copy_nonoverlapping(name.as_ptr(), to, name.len());
        SetFileInformationByHandle(item.as_raw_handle(), class, info.cast(), size as u32)
    };
    if renamed == 0 {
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

/// What Explorer shows in the Bin: path of the content, original folder, name, size.
fn listed() -> Vec<[String; 4]> {
    let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
        foreach ($i in (New-Object -ComObject Shell.Application).NameSpace(10).Items()) { \
        \"$($i.Path)`t$($i.ExtendedProperty('System.Recycle.DeletedFrom'))`t$($i.Name)`t$($i.ExtendedProperty('System.Size'))\" }";
    let root = expected("UNHOARD_TEST_DRIVE");
    powershell(script, "")
        .lines()
        .filter(|line| line.starts_with(&root))
        .map(|line| {
            let mut fields = line.split('\t').map(str::to_owned);
            std::array::from_fn(|_| fields.next().unwrap_or_default())
        })
        .collect()
}

/// Restores an entry with the command of Explorer.
fn restore(content: &Path) -> bool {
    let script = "foreach ($i in (New-Object -ComObject Shell.Application).NameSpace(10).Items()) { \
        if ($i.Path -eq $env:UNHOARD_ARGUMENT) { $i.InvokeVerb('undelete'); 'asked' } }; \
        for ($n = 0; $n -lt 30 -and (Test-Path -LiteralPath $env:UNHOARD_ARGUMENT); $n++) \
        { Start-Sleep -Milliseconds 100 }";
    match answer(script, content.to_str().unwrap(), 20).as_deref() {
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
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

    fn holding(mut self, path: &Path, access: u32, share: u32) -> Self {
        self.held.push(hold(path, access, share).unwrap());
        self
    }
}

type Prepare = fn(&Disk, &Path) -> Case;

const QUOTA: u32 = 20;

fn cases(disk: &Disk) -> Vec<(&'static str, Prepare)> {
    let mut cases: Vec<(&'static str, Prepare)> = vec![
        ("small file", |_, at| Case::one(file(at.join("a.txt"), 10))),
        ("small folder", |_, at| {
            let (item, files) = small_folder(at.join("folder"));
            Case::new(item, files)
        }),
        ("bin off", |_, at| {
            set_volume("NukeOnDelete", 1);
            Case::one(file(at.join("a.txt"), 10))
        }),
        ("bin off, folder", |_, at| {
            set_volume("NukeOnDelete", 1);
            let (item, files) = small_folder(at.join("folder"));
            Case::new(item, files)
        }),
        ("policy, user", |_, at| {
            set(HKEY_CURRENT_USER, POLICIES, "NoRecycleFiles", 1);
            Case::one(file(at.join("a.txt"), 10))
        }),
        ("policy, machine", |_, at| {
            set(HKEY_LOCAL_MACHINE, POLICIES, "NoRecycleFiles", 1);
            Case::one(file(at.join("a.txt"), 10))
        }),
        ("file over quota", |_, at| {
            Case::one(file(at.join("a.txt"), 30 * MB))
        }),
        ("folder over quota, one file", |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            files.push(file(item.join("big.bin"), 30 * MB));
            Case::new(item, files)
        }),
        ("folder over quota, many files", |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            let inner = directory(item.join("inner"));
            files.extend((0..6).map(|n| file(inner.join(format!("{n}.bin")), 5 * MB)));
            Case::new(item, files)
        }),
        ("quota 0", |_, at| {
            set_volume("MaxCapacity", 0);
            Case::one(file(at.join("a.txt"), 10))
        }),
        ("empty file, quota 0", |_, at| {
            set_volume("MaxCapacity", 0);
            Case::one(file(at.join("a.txt"), 0))
        }),
        ("path inside over 260", |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            files.push(deep(&item, 3));
            Case::new(item, files)
        }),
        ("path inside over 260 only in the bin", |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            let room = 245 - item.as_os_str().len() - 110;
            let inner = directory(item.join("d".repeat(100)));
            files.push(file(inner.join("e".repeat(room)), 10));
            Case::new(item, files)
        }),
        ("path of the file over 260", |_, at| Case::one(deep(at, 3))),
        ("path of the folder over 260", |_, at| {
            let deep = deep(at, 3);
            Case::new(deep.parent().unwrap().to_path_buf(), vec![deep])
        }),
        ("extension of 250", |_, at| {
            Case::one(file(at.join(format!("a.{}", "e".repeat(250))), 10))
        }),
        ("network share", |_, at| {
            let text = at.to_str().unwrap();
            let share = PathBuf::from(format!(r"\\localhost\{}${}", &text[..1], &text[2..]));
            Case::one(file(share.join("a.txt"), 10))
        }),
        ("file open, no sharing", |_, at| {
            let path = file(at.join("a.txt"), 10);
            Case::one(path.clone()).holding(&path, FILE_READ_DATA, FILE_SHARE_READ)
        }),
        ("open inside, no sharing", |_, at| {
            let (item, files) = small_folder(at.join("folder"));
            let two = files[1].clone();
            Case::new(item, files).holding(&two, FILE_READ_DATA, FILE_SHARE_READ)
        }),
        ("open inside, all shared", |_, at| {
            let (item, files) = small_folder(at.join("folder"));
            let two = files[1].clone();
            Case::new(item, files).holding(&two, FILE_READ_DATA, ALL)
        }),
        ("open deeper, no sharing", |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            let inner = directory(item.join("inner"));
            files.extend((0..4).map(|n| file(inner.join(format!("{n}.txt")), 10)));
            let held = files[4].clone();
            Case::new(item, files).holding(&held, FILE_READ_DATA, FILE_SHARE_READ)
        }),
        ("open inside, over quota", |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            files.push(file(item.join("big.bin"), 30 * MB));
            let two = files[1].clone();
            Case::new(item, files).holding(&two, FILE_READ_DATA, FILE_SHARE_READ)
        }),
        ("read-only file", |_, at| {
            let path = file(at.join("a.txt"), 10);
            attributes(&path, "+r");
            Case::one(path)
        }),
        ("hidden system read-only file", |_, at| {
            let path = file(at.join("a.txt"), 10);
            attributes(&path, "+r +h +s");
            Case::one(path)
        }),
        ("read-only inside", |_, at| {
            let (item, files) = small_folder(at.join("folder"));
            attributes(&files[1], "+r");
            attributes(&item, "+r +s");
            Case::new(item, files)
        }),
    ];
    if disk.file_system == "exFAT" {
        return cases;
    }
    cases.extend::<Vec<(&'static str, Prepare)>>(vec![
        ("sparse file over quota", |_, at| {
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
        ("junction", |_, at| {
            let (target, mut files) = small_folder(at.join("target"));
            let link = at.join("link");
            junction(&link, &target);
            files.push(link.clone());
            Case::new(link, files)
        }),
        ("junction inside", |_, at| {
            let (target, mut files) = small_folder(at.join("target"));
            files.push(file(target.join("big.bin"), 30 * MB));
            let (item, more) = small_folder(at.join("folder"));
            junction(&item.join("link"), &target);
            files.extend(more);
            files.push(item.join("link"));
            Case::new(item, files)
        }),
        ("junction inside, over quota", |_, at| {
            let (target, mut files) = small_folder(at.join("target"));
            let (item, more) = small_folder(at.join("folder"));
            junction(&item.join("link"), &target);
            files.extend(more);
            files.push(file(item.join("big.bin"), 30 * MB));
            Case::new(item, files)
        }),
        ("unreadable folder inside, over quota", |_, at| {
            let (item, mut files) = small_folder(at.join("folder"));
            let inner = directory(item.join("inner"));
            files.push(file(inner.join("big.bin"), 30 * MB));
            deny(&inner);
            Case::new(item, files)
        }),
        ("unreadable folder inside, path over 260", |_, at| {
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

fn junction(link: &Path, target: &Path) {
    let mut command = Command::new("cmd");
    command.args(["/c", "mklink", "/J"]).arg(link).arg(target);
    assert!(command.output().unwrap().status.success());
}

fn deny(folder: &Path) {
    let mut command = Command::new("icacls");
    command.arg(folder).args(["/deny", "*S-1-1-0:(OI)(CI)F"]);
    assert!(command.output().unwrap().status.success());
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn first_use() {
    let disk = Disk::new();
    let version = r#"$v = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
        $u = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $e = @(Get-Process explorer -ErrorAction SilentlyContinue).Count
        $s = (Get-Process -Id $PID).SessionId
        "$($v.ProductName) $($v.CurrentBuild).$($v.UBR) session $s explorer $e user $u""#;
    disk.fact(powershell(version, ""));
    disk.fact(format!("elevated {}", is_elevated()));
    disk.fact(format!("bin before: {:?}", disk.bin_folders()));
    let report = shell(&["query".into()]);
    disk.fact(format!(
        "query {:?}, folders then {:?}",
        report.query,
        disk.bin_folders()
    ));

    let settings = || {
        let key = volume_key();
        let value = |name| get(HKEY_CURRENT_USER, &key, name);
        format!(
            "MaxCapacity {:?} NukeOnDelete {:?}",
            value("MaxCapacity"),
            value("NukeOnDelete")
        )
    };
    disk.fact(format!("settings before: {}", settings()));
    for threads in ["threads\n", ""] {
        let path = file(disk.folder().join("a.txt"), 10);
        let report = shell(&[format!("{threads}delete\t{}", path.display())]);
        disk.fact(format!(
            "mta {} {report} {:?}",
            !threads.is_empty(),
            disk.fate(&[path])
        ));
    }
    disk.fact(format!("settings after: {}", settings()));
    let total = powershell(
        "(Get-PSDrive $env:UNHOARD_ARGUMENT).Free + (Get-PSDrive $env:UNHOARD_ARGUMENT).Used",
        &disk.root.to_str().unwrap()[..1],
    );
    disk.fact(format!("size of the disk {total}"));
    let script = format!(
        r"Get-ChildItem 'HKCU:\{BIT_BUCKET}' -Recurse | ForEach-Object {{ $k = $_; $k.Name.Substring(60) + ' ' + (($k.GetValueNames() | ForEach-Object {{ $_ + '=' + $k.GetValue($_) }}) -join ' ') }}; (Get-Volume C).Size; (Get-Partition -DriveLetter C).Guid"
    );
    for line in powershell(&script, "").lines() {
        disk.fact(format!("registry {line}"));
    }
    for folder in disk.bin_folders() {
        let attributes = fs::metadata(&folder).unwrap().file_attributes();
        disk.fact(format!(
            "{} attributes {attributes:x} {}",
            folder.display(),
            access(&folder)
        ));
        for entry in fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            let attributes = entry.metadata().unwrap().file_attributes();
            let text = fs::read(entry.path())
                .map(|bytes| hex(&bytes))
                .unwrap_or_default();
            disk.fact(format!("  {:?} {attributes:x} {text}", entry.file_name()));
        }
    }
    for entry in disk.entries() {
        assert_eq!((entry.version, entry.size), (2, 10));
        assert_eq!(entry.bytes, 28 + 2 * (entry.original.len() + 1));
        disk.fact(format!(
            "{entry:?} now {} access {}",
            now(),
            access(&entry.card)
        ));
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_is_lost() {
    let disk = Disk::new();
    for (name, prepare) in cases(&disk) {
        for (how, flags, rules) in [
            ("plain", USUAL, ""),
            ("refuse", USUAL, "refuse"),
            ("warn+refuse", USUAL | NUKE_WARNING, "refuse"),
        ] {
            disk.reset();
            set_volume("MaxCapacity", QUOTA);
            set_volume("NukeOnDelete", 0);
            let at = disk.folder();
            let case = prepare(&disk, &at);
            let report = recycle(&case.item, flags, rules);
            let fate = disk.fate(&case.files);
            drop(case.held);
            disk.fact(format!("LOST {name} | {how} | {report}| {fate:?}"));
            remove(&at);
        }
    }
    disk.reset();
    let path = file(disk.folder().join("a.txt"), 10);
    let report = recycle(&path, USUAL, "never");
    disk.fact(format!(
        "LOST error for every item | {report}| {:?}",
        disk.fate(&[path])
    ));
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
    for refuse in ["", ",refuse"] {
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
            let report = recycle(&item, USUAL, &format!("{rule}{refuse}"));
            disk.fact(format!(
                "MEANWHILE {what}{refuse} | {report}| {:?}",
                disk.fate(&files)
            ));
        }
    }
    // The same process deletes before and after a change of the settings.
    for refuse in ["", "refuse"] {
        for (what, change) in [("off", "NukeOnDelete=1"), ("smaller", "MaxCapacity=1")] {
            ready();
            let at = disk.folder();
            let files = ["a.bin", "b.bin"].map(|name| file(at.join(name), 2 * MB));
            let report = shell(&[
                format!("rules\t{refuse}"),
                format!("delete\t{}", files[0].display()),
                format!("volume\t{change}"),
                format!("delete\t{}", files[1].display()),
            ]);
            disk.fact(format!(
                "SAME PROCESS {what} {refuse} | {report}| {:?}",
                disk.fate(&files)
            ));
        }
        ready();
        set_volume("NukeOnDelete", 1);
        let at = disk.folder();
        let files = ["a.bin", "b.bin"].map(|name| file(at.join(name), 2 * MB));
        let report = shell(&[
            "rules\trefuse".to_owned(),
            format!("delete\t{}", files[0].display()),
            "volume\tNukeOnDelete=0".to_owned(),
            format!("delete\t{}", files[1].display()),
        ]);
        disk.fact(format!(
            "SAME PROCESS on {refuse} | {report}| {:?}",
            disk.fate(&files)
        ));
    }
    // The settings never stand still.
    for (name, values) in [("NukeOnDelete", "0/1"), ("MaxCapacity", "20/1")] {
        ready();
        let at = disk.folder();
        let files: Vec<PathBuf> = (0..200)
            .map(|n| file(at.join(format!("{n}.bin")), 2 * MB))
            .collect();
        set_volume("MaxCapacity", 1000);
        let values = values.replace("20", "1000");
        let report = shell(&[
            "rules\trefuse".to_owned(),
            "quiet".to_owned(),
            format!("toggle\t{name}={values}"),
            format!("each\t{}", at.display()),
        ]);
        let refused = report.asked.iter().filter(|asked| !asked.after).count();
        disk.fact(format!(
            "RACE {name} | refused {refused} | {report}| {:?}",
            disk.fate(&files)
        ));
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_arrives() {
    let disk = Disk::new();
    let at = disk.folder();
    let (folder, files) = small_folder(at.join("folder"));
    let single = file(at.join("name.with.dots.txt"), 12_345);
    for (item, inner) in [(folder, Some(&files[0])), (single, None)] {
        let before = (id(&item), inner.map(|path| id(path)));
        let rights = access(&item);
        let report = recycle(&item, USUAL, "refuse");
        let new = report.asked.iter().find(|asked| asked.after).unwrap();
        let entries = disk.entries();
        let entry = entries
            .iter()
            .find(|entry| Path::new(&entry.original) == item)
            .unwrap();
        disk.fact(format!(
            "ARRIVED {report}| told {} | found {entry:?}",
            new.new
        ));
        let content = entry.content.clone();
        let after = (
            id(&content),
            inner.map(|path| id(&content.join(path.file_name().unwrap()))),
        );
        disk.fact(format!(
            "ARRIVED same ids {} {before:x?} {after:x?}",
            before == after
        ));
        disk.fact(format!(
            "ARRIVED same access {} {rights}",
            rights == access(&content)
        ));
    }
    // Twice from the same place.
    let path = at.join("again.txt");
    for size in [1, 2] {
        file(&path, size);
        let before = id(&path);
        let report = recycle(&path, USUAL, "refuse");
        let new = PathBuf::from(&report.asked.iter().find(|asked| asked.after).unwrap().new);
        let arrived = fs::metadata(&new).map(|new| new.len());
        disk.fact(format!(
            "ARRIVED again {size}: {arrived:?} same id {}",
            there(&new) && id(&new) == before
        ));
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn when_the_bin_is_full() {
    let disk = Disk::new();
    set_volume("MaxCapacity", QUOTA);
    set_volume("NukeOnDelete", 0);
    let at = disk.folder();
    let names = |disk: &Disk| {
        let mut entries = disk.entries();
        entries.sort_by_key(|entry| entry.deleted);
        let name = |entry: &Entry| entry.original.rsplit('\\').next().unwrap().to_owned();
        entries.iter().map(name).collect::<Vec<_>>().join(" ")
    };
    // Deleted neither in the order of their names nor in that of their dates.
    let files = ["d", "a", "c", "b", "f", "e"].map(|name| file(at.join(name), 6 * MB));
    for path in &files {
        let report = recycle(path, USUAL, "refuse");
        let cards: Vec<usize> = report.asked.iter().map(|asked| asked.cards).collect();
        disk.fact(format!(
            "FULL {:?} cards {cards:?} {report}| holds {}",
            path.file_name().unwrap(),
            names(&disk)
        ));
        thread::sleep(Duration::from_millis(1100));
        disk.fact(format!("FULL later holds {}", names(&disk)));
    }
    for size in [19 * MB, 20 * MB - 1, 20 * MB, 20 * MB + 1, 21 * MB] {
        let small = file(at.join(format!("small{size}")), 10);
        recycle(&small, USUAL, "refuse");
        let path = file(at.join(format!("size{size}")), size);
        let report = recycle(&path, USUAL, "refuse");
        disk.fact(format!("FULL {size} {report}| holds {}", names(&disk)));
    }
    // Made smaller while it holds things.
    disk.reset();
    set_volume("MaxCapacity", QUOTA);
    for name in ["g", "h", "i"] {
        recycle(&file(at.join(name), 6 * MB), USUAL, "refuse");
    }
    set_volume("MaxCapacity", 7);
    shell(&["query".into()]);
    disk.fact(format!("FULL smaller, only asked: {}", names(&disk)));
    let report = recycle(&file(at.join("j"), 10), USUAL, "refuse");
    disk.fact(format!("FULL smaller {report}| holds {}", names(&disk)));
    set_volume("NukeOnDelete", 1);
    let report = recycle(&file(at.join("k"), 10), USUAL, "refuse");
    disk.fact(format!("FULL off {report}| holds {}", names(&disk)));
    let report = recycle(&file(at.join("l"), 10), USUAL, "");
    disk.fact(format!(
        "FULL off, not refused {report}| holds {}",
        names(&disk)
    ));
}

/// The largest file taken, to the megabyte.
fn capacity(disk: &Disk, most: u64) -> u64 {
    let (mut takes, mut refuses) = (0, most);
    while refuses - takes > 1 {
        let size = (takes + refuses) / 2;
        let at = disk.folder();
        let path = file(at.join("a.bin"), size * MB);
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
    let most = 1024;
    let user = HKEY_CURRENT_USER;
    let machine = HKEY_LOCAL_MACHINE;
    let settings: [(&str, &dyn Fn()); 12] = [
        ("no key", &|| {}),
        ("empty key", &|| set_volume("Other", 1)),
        ("only NukeOnDelete=0", &|| set_volume("NukeOnDelete", 0)),
        ("only MaxCapacity=50", &|| set_volume("MaxCapacity", 50)),
        ("MaxCapacity=5000", &|| set_volume("MaxCapacity", 5000)),
        ("policy 10% user", &|| {
            set(user, POLICIES, "RecycleBinSize", 10)
        }),
        ("policy 10% machine", &|| {
            set(machine, POLICIES, "RecycleBinSize", 10)
        }),
        ("policy 3% user, MaxCapacity=500", &|| {
            set(user, POLICIES, "RecycleBinSize", 3);
            set_volume("MaxCapacity", 500);
        }),
        ("policy 3% user, 30% machine", &|| {
            set(user, POLICIES, "RecycleBinSize", 3);
            set(machine, POLICIES, "RecycleBinSize", 30);
        }),
        ("policy 0% user", &|| {
            set(user, POLICIES, "RecycleBinSize", 0)
        }),
        ("policy NoRecycleFiles=0, NukeOnDelete=1", &|| {
            set(user, POLICIES, "NoRecycleFiles", 0);
            set_volume("NukeOnDelete", 1);
        }),
        ("machine BitBucket NukeOnDelete=1", &|| {
            set(machine, BIT_BUCKET, "NukeOnDelete", 1);
            set(machine, BIT_BUCKET, "UseGlobalSettings", 1);
        }),
    ];
    for (name, change) in settings {
        disk.reset();
        change();
        let takes = capacity(&disk, most);
        let key = volume_key();
        let value = |name| get(user, &key, name);
        disk.fact(format!(
            "SETTING {name}: takes {takes} MB, then MaxCapacity {:?} NukeOnDelete {:?}",
            value("MaxCapacity"),
            value("NukeOnDelete")
        ));
        for name in ["NukeOnDelete", "UseGlobalSettings"] {
            forget(machine, BIT_BUCKET, name);
        }
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_the_size_gives() {
    let disk = Disk::new();
    let report = recycle(&file(disk.folder().join("a.txt"), 10), USUAL, "refuse");
    let value = get(HKEY_CURRENT_USER, &volume_key(), "MaxCapacity");
    disk.fact(format!(
        "SIZE {report}| MaxCapacity {value:?}, takes {} MB",
        capacity(&disk, 20_000)
    ));
}

type Way = (&'static str, u32, u32);

const WAYS: [Way; 6] = [
    ("attributes, all shared", FILE_READ_ATTRIBUTES, ALL),
    ("attributes, no delete", FILE_READ_ATTRIBUTES, NO_DELETE),
    ("read, all shared", FILE_READ_DATA, ALL),
    ("read, no delete", FILE_READ_DATA, NO_DELETE),
    ("delete, all shared", DELETE, ALL),
    ("delete, no delete", DELETE, NO_DELETE),
];

#[test]
#[ignore = "only on the virtual disks of CI"]
fn with_things_held() {
    let disk = Disk::new();
    recycle(&file(disk.folder().join("first"), 10), USUAL, "refuse");
    let user = disk.user_folder();
    let mut count = 0;
    let mut own = |item: &Path, access: u32, share: u32| {
        count += 1;
        let held = hold(item, access | DELETE | SYNCHRONIZE, share)?;
        rename(&held, &user.join(format!("$RUNH{count:03}")))?;
        Ok::<_, io::Error>(there(&user.join(format!("$RUNH{count:03}"))) && !there(item))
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
        let (third, _) = make(&directory(outer.join("other")));
        let mut held = Vec::new();
        for path in [&disk.root, &outer, &inner, &disk.bin(), &user] {
            held.push(hold(path, FILE_LIST_DIRECTORY, NO_DELETE).unwrap());
        }
        let moved = fs::rename(&inner, outer.join("elsewhere"));
        let report = recycle(&first, USUAL, "refuse");
        disk.fact(format!(
            "HELD folder {folder} around: they move {moved:?} | {report}| {:?}",
            disk.fate(&files)
        ));
        disk.fact(format!(
            "HELD folder {folder} around, own: {:?}",
            own(&second, 0, NO_DELETE)
        ));
        drop(held);
        // As if the folders were held without a word about reading them.
        let light = hold(&outer, FILE_READ_ATTRIBUTES, NO_DELETE).unwrap();
        let moved = fs::rename(&outer, disk.root.join(format!("moved{folder}")));
        disk.fact(format!(
            "HELD folder {folder} by attributes only: they move {:?}",
            moved.is_ok()
        ));
        drop(light);
        let _ = third;
        for (name, access, share) in WAYS {
            let (item, files) = make(&disk.folder());
            let held = hold(&item, access, share).unwrap();
            let report = recycle(&item, USUAL, "refuse");
            disk.fact(format!(
                "HELD itself folder {folder} {name}: {report}| {:?}",
                disk.fate(&files)
            ));
            drop(held);
            let (item, _) = make(&disk.folder());
            let held = hold(&item, access, share).unwrap();
            let shared = own(&item, 0, ALL);
            disk.fact(format!(
                "HELD itself folder {folder} {name}, own: {shared:?}"
            ));
            drop(held);
        }
    }
    for (name, access, share) in WAYS {
        let (item, files) = small_folder(disk.folder().join("item"));
        let held = hold(&files[0], access, share).unwrap();
        let report = recycle(&item, USUAL, "refuse");
        disk.fact(format!(
            "HELD inside {name}: {report}| {:?}",
            disk.fate(&files)
        ));
        drop(held);
        let (item, files) = small_folder(disk.folder().join("item"));
        let held = hold(&files[0], access, share).unwrap();
        let moved = own(&item, 0, ALL);
        disk.fact(format!(
            "HELD inside {name}, own: {moved:?}, left {}",
            there(&files[0]) && there(&files[1])
        ));
        drop(held);
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn an_entry_of_our_own() {
    let disk = Disk::new();
    set_volume("MaxCapacity", QUOTA);
    recycle(&file(disk.folder().join("first"), 10), USUAL, "refuse");
    let user = disk.user_folder();
    let own = |item: &Path, name: &str, size: u64| {
        let extension = item
            .extension()
            .map_or(String::new(), |text| format!(".{}", text.to_str().unwrap()));
        let info = user.join(format!("$I{name}{extension}"));
        let content = user.join(format!("$R{name}{extension}"));
        fs::write(&info, card(item, size)).unwrap();
        let held = hold(item, DELETE | SYNCHRONIZE, ALL).unwrap();
        rename(&held, &content).unwrap();
        (info, content)
    };
    let shown = |what: &str| {
        let list: Vec<String> = listed()
            .iter()
            .map(|[path, from, name, size]| {
                format!(
                    "{} <{from}> {name} {size}",
                    path.rsplit('\\').next().unwrap()
                )
            })
            .collect();
        let report = shell(&["query".into()]);
        disk.fact(format!(
            "OWN {what}: shown {list:?} query {:?}",
            report.query
        ));
    };
    let at = disk.folder();
    let single = file(at.join("own.txt"), 1000);
    let read_only = file(at.join("readonly.txt"), 1000);
    attributes(&read_only, "+r");
    let (folder, files) = small_folder(at.join("own folder"));
    let deep_folder = directory(at.join("deep folder"));
    let deepest = deep(&deep_folder, 3);
    let mut contents = Vec::new();
    for (item, name, size) in [
        (&single, "UNH001", 1000),
        (&read_only, "UNH002", 1000),
        (&folder, "UNH003", 20),
        (&deep_folder, "UNH004", 10),
    ] {
        let before = id(item);
        let (info, content) = own(item, name, size);
        disk.fact(format!(
            "OWN {name} same id {} card access {}",
            id(&content) == before,
            access(&info)
        ));
        contents.push((item.clone(), info, content, before));
    }
    shown("four and one of the Shell");
    for (item, info, content, before) in &contents {
        let back = restore(content);
        disk.fact(format!(
            "OWN restored {:?}: {back}, at its place {}, same id {}, card left {}",
            item.file_name().unwrap(),
            there(item),
            there(item) && id(item) == *before,
            there(info)
        ));
    }
    disk.fact(format!(
        "OWN content back {:?} {}",
        disk.fate(&files),
        there(&deepest)
    ));

    // Restoring when the folder is no longer there, and when the name is taken.
    let gone = directory(at.join("gone"));
    let item = file(gone.join("lost.txt"), 5);
    let (_, content) = own(&item, "UNH005", 5);
    fs::remove_dir(&gone).unwrap();
    disk.fact(format!(
        "OWN restored without its folder: {} {}",
        restore(&content),
        there(&item)
    ));

    // Interrupted at every point.
    disk.wipe();
    let only_card = file(at.join("only card.txt"), 5);
    fs::write(user.join("$IUNH010.txt"), card(&only_card, 5)).unwrap();
    let make = |name: &str, bytes: Option<&[u8]>| {
        file(user.join(format!("$R{name}.txt")), 5);
        if let Some(bytes) = bytes {
            fs::write(user.join(format!("$I{name}.txt")), bytes).unwrap();
        }
    };
    let whole = card(&at.join("cut.txt"), 5);
    make("UNH011", None);
    make("UNH012", Some(&[]));
    make("UNH013", Some(&whole[..20]));
    make("UNH014", Some(&whole[..whole.len() - 6]));
    make("UNH015", Some(&vec![0; whole.len()]));
    make("UNH016", Some(&whole));
    let names = || {
        let list = fs::read_dir(&user).unwrap();
        let mut names: Vec<String> = list
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names.join(" ")
    };
    shown("interrupted");
    disk.fact(format!("OWN after showing: {}", names()));
    let report = recycle(&file(at.join("next.txt"), 10), USUAL, "refuse");
    disk.fact(format!("OWN after another {report}: {}", names()));
    let report = shell(&["empty".into()]);
    disk.fact(format!("OWN after emptying {report}: {}", names()));

    // Entries of ours when the Shell needs room.
    disk.wipe();
    let big = file(at.join("big.bin"), 12 * MB);
    own(&big, "UNH020", 12 * MB);
    let report = recycle(&file(at.join("bigger.bin"), 12 * MB), USUAL, "refuse");
    disk.fact(format!(
        "OWN counted for room: {report}| ours {:?}",
        disk.fate(&[big])
    ));
    // More than the Bin should hold.
    disk.wipe();
    let huge = file(at.join("huge.bin"), 30 * MB);
    own(&huge, "UNH021", 30 * MB);
    shown("over the quota");
    disk.fact(format!(
        "OWN over the quota: {:?}",
        disk.fate(std::slice::from_ref(&huge))
    ));
    let report = recycle(&file(at.join("tiny.bin"), 10), USUAL, "refuse");
    disk.fact(format!(
        "OWN over the quota, then another: {report}| {:?}",
        disk.fate(&[huge])
    ));

    // A Bin made by us on a disk that has none.
    disk.wipe();
    let bins = disk.bin_folders();
    let rights: Vec<String> = bins.iter().map(|path| access(path)).collect();
    let ini = fs::read(user.join("desktop.ini"));
    remove(&disk.bin());
    fs::create_dir(disk.bin()).unwrap();
    fs::create_dir(&user).unwrap();
    if let Ok(ini) = &ini {
        fs::write(user.join("desktop.ini"), ini).unwrap();
    }
    let fresh: Vec<String> = bins.iter().map(|path| access(path)).collect();
    let item = file(at.join("in new bin.txt"), 7);
    let (_, content) = own(&item, "UNH030", 7);
    shown("in a bin made by us with inherited access");
    let next = file(at.join("next in new bin.txt"), 10);
    let report = recycle(&next, USUAL, "refuse");
    disk.fact(format!(
        "OWN bin {report}| {:?} access was {rights:?} made {fresh:?} now {:?}",
        disk.fate(&[item.clone(), next]),
        bins.iter().map(|path| access(path)).collect::<Vec<_>>()
    ));
    disk.fact(format!(
        "OWN bin restored {} {}",
        restore(&content),
        there(&item)
    ));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn other_ways_to_the_disk() {
    let disk = Disk::new();
    set_volume("MaxCapacity", QUOTA);
    let at = disk.folder();
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let mounted = temporary.path().join("mounted");
    fs::create_dir(&mounted).unwrap();
    let mountvol = |argument: &str| {
        let output = Command::new("mountvol")
            .arg(&mounted)
            .arg(argument)
            .output();
        assert!(output.unwrap().status.success());
    };
    mountvol(&expected("UNHOARD_TEST_VOLUME"));
    let inner = mounted.join(at.file_name().unwrap());
    let own = file(inner.join("through the folder.txt"), 10);
    let report = recycle(&own, USUAL, "refuse");
    let seen = at.join("through the folder.txt");
    disk.fact(format!(
        "WAYS mounted in a folder: {report}| through letter {} entries {:?}",
        there(&seen),
        disk.entries()
    ));
    set_volume("NukeOnDelete", 1);
    let own = file(inner.join("off.txt"), 10);
    let report = recycle(&own, USUAL, "refuse");
    disk.fact(format!(
        "WAYS mounted in a folder, off: {report}| there {}",
        there(&own)
    ));
    set_volume("NukeOnDelete", 0);
    mountvol("/D");

    let letter = "QRPO"
        .chars()
        .find(|letter| !Path::new(&format!(r"{letter}:\")).exists())
        .unwrap();
    let drive = format!("{letter}:");
    assert!(
        Command::new("subst")
            .arg(&drive)
            .arg(&at)
            .status()
            .unwrap()
            .success()
    );
    let own = file(format!(r"{drive}\subst.txt"), 10);
    let report = recycle(&own, USUAL, "refuse");
    disk.fact(format!(
        "WAYS subst: {report}| there {} bin {} entries {:?}",
        there(&own),
        Path::new(&format!(r"{drive}\$RECYCLE.BIN")).exists(),
        disk.entries()
    ));
    assert!(
        Command::new("subst")
            .arg(&drive)
            .arg("/D")
            .status()
            .unwrap()
            .success()
    );

    // A Bin whose folder has not the access list Windows gives it.
    if disk.file_system != "exFAT" {
        disk.wipe();
        let old = file(at.join("old.txt"), 10);
        recycle(&old, USUAL, "refuse");
        let user = disk.user_folder();
        let output = Command::new("icacls")
            .arg(&user)
            .args(["/grant", "*S-1-1-0:(OI)(CI)F"])
            .output();
        assert!(output.unwrap().status.success());
        let new = file(at.join("new.txt"), 10);
        let report = recycle(&new, USUAL, "refuse");
        disk.fact(format!(
            "WAYS odd access: {report}| {:?} {}",
            disk.fate(&[old, new]),
            access(&user)
        ));
    }
    // The Bin of the user cannot be used at all.
    disk.wipe();
    remove(&disk.bin());
    file(disk.bin(), 0);
    let new = file(at.join("no bin.txt"), 10);
    let report = recycle(&new, USUAL, "refuse");
    disk.fact(format!(
        "WAYS a file instead of the Bin: {report}| {:?}",
        disk.fate(&[new])
    ));
    let new = file(at.join("no bin 2.txt"), 10);
    let report = recycle(&new, USUAL, "");
    disk.fact(format!(
        "WAYS a file instead of the Bin, not refused: {report}| {:?}",
        disk.fate(&[new])
    ));
    remove(&disk.bin());
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn who_makes_room() {
    let disk = Disk::new();
    let names = || {
        let mut entries = disk.entries();
        entries.sort_by_key(|entry| entry.deleted);
        let name = |entry: &Entry| entry.original.rsplit('\\').next().unwrap().to_owned();
        entries.iter().map(name).collect::<Vec<_>>().join(" ")
    };
    let fill = || {
        disk.reset();
        set_volume("MaxCapacity", QUOTA);
        let at = disk.folder();
        for name in ["d", "a", "c", "b", "f"] {
            recycle(&file(at.join(name), 6 * MB), USUAL, "refuse");
            thread::sleep(Duration::from_millis(20));
        }
        at
    };
    let show = |what: &str, seconds: u32| {
        let due = get(HKEY_CURRENT_USER, &volume_key(), "NeedToPurge");
        let first = names();
        let started = Instant::now();
        while names() == first && started.elapsed() < Duration::from_secs(seconds.into()) {
            thread::sleep(Duration::from_millis(200));
        }
        thread::sleep(Duration::from_secs(1));
        let later = get(HKEY_CURRENT_USER, &volume_key(), "NeedToPurge");
        disk.fact(format!(
            "ROOM {what}: {first} (due {due:?}), after {:?} {} (due {later:?})",
            started.elapsed(),
            names()
        ));
    };
    fill();
    show("nothing done", 45);
    let at = fill();
    let last = file(at.join("e"), 6 * MB);
    let report = shell(&[format!("delete\t{}", last.display()), "wait\t15".into()]);
    disk.fact(format!("ROOM {report}"));
    show("a process that goes on after a deletion", 1);
    fill();
    shell(&["query".into(), "wait\t15".into()]);
    show("a process that asks and goes on", 1);
    fill();
    listed();
    show("the Bin is listed", 5);
    let at = fill();
    let last = file(at.join("e"), 6 * MB);
    let script = "$w = [Activator]::CreateInstance([Type]::GetTypeFromCLSID('9BA05972-F6A8-11CF-A442-00A0C90A8F39')); \
        if ($w.Count -eq 0) { Start-Process explorer 'C:\\'; Start-Sleep 5 }; \
        $p = $env:UNHOARD_ARGUMENT; $a = $w.Item(0).Document.Application; \
        $a.NameSpace((Split-Path $p)).ParseName((Split-Path $p -Leaf)).InvokeVerb('delete'); \
        Start-Sleep 5; \"$($w.Count) windows, left $(Test-Path $p)\"";
    let output = powershell(script, last.to_str().unwrap());
    show(&format!("deleted by Explorer itself: {output}"), 30);

    let at = fill();
    let mut fillers = Vec::new();
    let free = || {
        let script = "(Get-PSDrive $env:UNHOARD_ARGUMENT).Free";
        powershell(script, &disk.root.to_str().unwrap()[..1])
            .parse::<u64>()
            .unwrap()
    };
    fillers.push(file(at.join("filler"), free() - 3 * MB));
    let report = recycle(&file(at.join("e"), MB), USUAL, "refuse");
    disk.fact(format!("ROOM on a full disk with {} free {report}", free()));
    show("the disk is full", 30);
    remove(&fillers[0]);

    fill();
    let output = powershell(
        "$t = Get-ScheduledTask | Where-Object TaskName -in 'SilentCleanup','StorageSense','StartComponentCleanup' | \
        ForEach-Object { $_.TaskName }; Start-ScheduledTask -TaskPath '\\Microsoft\\Windows\\DiskCleanup\\' -TaskName SilentCleanup -ErrorAction SilentlyContinue; \"$t\"",
        "",
    );
    show(&format!("Disk Cleanup by itself ({output})"), 60);

    fill();
    powershell(
        "Stop-Process -Name explorer -Force; Start-Sleep 3; if (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Process explorer }",
        "",
    );
    show("Explorer starts again", 240);
}

/// The Bin takes what is moved there by handle, in every way the system offers.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn moved_by_handle() {
    let disk = Disk::new();
    recycle(&file(disk.folder().join("first"), 10), USUAL, "refuse");
    let user = disk.user_folder();
    let folder = hold(&user, FILE_LIST_DIRECTORY, NO_DELETE).unwrap();
    for (class, name) in [
        (FileRenameInfo, "old class"),
        (FileRenameInfoEx, "new class"),
    ] {
        for relative in [false, true] {
            let item = file(disk.folder().join("a.txt"), 10);
            let before = id(&item);
            let held = hold(
                &item,
                DELETE | SYNCHRONIZE | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ,
            )
            .unwrap();
            let new = format!("$RWAY{class}{}.txt", u8::from(relative));
            let target = user.join(&new);
            let moved = if relative {
                rename_as(&held, class, Some(&folder), Path::new(&new))
            } else {
                rename_as(&held, class, None, &long(&target))
            };
            let taken = file(disk.folder().join("b.txt"), 10);
            let other = hold(&taken, DELETE | SYNCHRONIZE, FILE_SHARE_READ).unwrap();
            let replaced = rename(&other, &target);
            drop((held, other));
            let same = there(&target) && id(&target) == before;
            disk.fact(format!("HANDLE {name} relative {relative}: {moved:?} same id {same}, name taken {replaced:?}"));
        }
    }
    let mut count = 0;
    for (name, prepare) in cases(&disk) {
        if name == "network share" {
            continue;
        }
        disk.reset();
        let at = disk.folder();
        let case = prepare(&disk, &at);
        count += 1;
        let extension = case.item.extension().map(|text| text.to_str().unwrap());
        let extension = extension.filter(|text| text.len() < 100);
        let extension = extension.map_or(String::new(), |text| format!(".{text}"));
        let id_of = |sign: char| user.join(format!("${sign}UNH{count:03}{extension}"));
        let before = id(&case.item);
        let held = hold(
            &case.item,
            DELETE | SYNCHRONIZE | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ,
        );
        let moved = held.and_then(|held| {
            fs::write(id_of('I'), card(&case.item, 10))?;
            rename(&held, &id_of('R')).inspect_err(|_| fs::remove_file(id_of('I')).unwrap())
        });
        let fate = disk.fate(&case.files);
        let content = id_of('R');
        let same = there(&content) && id(&content) == before;
        let back = moved.is_ok() && restore(&content);
        let home = there(&case.item) && id(&case.item) == before;
        disk.fact(format!(
            "HANDLE {name}: {moved:?} {fate:?} same id {same}, restored {back} {home} {:?}",
            disk.fate(&case.files)
        ));
        drop(case.held);
        remove(&at);
    }
}
