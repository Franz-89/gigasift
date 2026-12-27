//! Keeps the scan of a volume between runs, so that the next one reads only what changed.
//!
//! A saved scan holds the name of every file, and its reader may run elevated while any program
//! of the user can write it: it is kept private, and nothing in it is taken on trust.

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::mem;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use unhoard_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_core::snapshot::{self, SnapshotMeta};
use unhoard_core::tree::Tree;
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_SHARING_VIOLATION, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID,
    SECURITY_ATTRIBUTES, SetKernelObjectSecurity, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL, WRITE_DAC,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::scanner::{NtfsScanner, Target, choose_scanner, method_for};
use crate::volume::{Volume, extended, is_elevated};
use crate::walk::unix_now;

/// A refresh that found less than this share of the entries changed, in percent, leaves the
/// saved scan as it is: it and its place in the journal stay good.
const SAVE_AGAIN_PERCENT: u64 = 1;
/// The saved scan is replaced once it is this old, before the journal forgets its place.
const SAVE_AGAIN_SECONDS: i64 = 6 * 60 * 60;
/// What a saved scan may take beyond the size of its volume: the header and the cursor.
const SIZE_SLACK: u64 = 1 << 20;
/// Bytes of memory a tree may need for each byte of its saved form.
const MEMORY_PER_BYTE: u64 = 3;
/// A provisional file this old was left by a run that did not end.
const LEFTOVER_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Tries to move a file over one that another instance is replacing at the same moment.
const RENAME_TRIES: u32 = 10;
const RENAME_PAUSE: Duration = Duration::from_millis(20);

/// Where saved scans are, one file for each volume.
pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    /// `%LOCALAPPDATA%\Unhoard\scans`; `None` if Windows does not say where that is.
    pub fn for_user() -> Option<Self> {
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        local.is_absolute().then(|| Self {
            dir: local.join("Unhoard").join("scans"),
        })
    }

    pub fn load(&self, volume_id: u64) -> Result<(Tree, SnapshotMeta), FullScanReason> {
        self.load_within(volume_id, u64::MAX)
    }

    /// [`load`](Self::load), reading nothing from a file of more than `largest` bytes.
    fn load_within(
        &self,
        volume_id: u64,
        largest: u64,
    ) -> Result<(Tree, SnapshotMeta), FullScanReason> {
        let unusable = FullScanReason::SnapshotUnusable;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.dir.join(file_name(volume_id)))
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => FullScanReason::NoSnapshot,
                _ => unusable,
            })?;
        let metadata = file.metadata().map_err(|_| unusable)?;
        let length = metadata.len();
        if !metadata.is_file()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || length > largest.min(available_memory() / MEMORY_PER_BYTE)
        {
            return Err(unusable);
        }
        // No further than the length that was checked, even if the file grows meanwhile.
        let (tree, meta) = snapshot::load(&mut file.take(length)).map_err(|_| unusable)?;
        if meta.volume_id != volume_id {
            return Err(FullScanReason::VolumeChanged);
        }
        Ok((tree, meta))
    }

    /// Replaces the saved scan of a volume in one step: if this fails the old one is intact.
    pub fn save(&self, tree: &Tree, meta: &SnapshotMeta) -> io::Result<()> {
        let dir = std::path::absolute(&self.dir)?;
        let user = current_user()?;
        // Held until the file is in place, so that neither folder can be swapped for a link.
        let _folders = private_folder(&dir, &user)?;
        remove_leftovers(&dir);

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let name = file_name(meta.volume_id);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{name}.{}-{nanos}-{count}.tmp", process::id()));
        let file = create_private(&path, &user)?;
        let provisional = Provisional(path);
        // Declared after the guard: it must be closed before the file can be removed.
        let mut file = file;
        snapshot::save(tree, meta, &mut file)?;
        file.sync_all()?;
        drop(file);
        replace(&provisional.0, &dir.join(name))
    }
}

/// Removes the file unless it has been renamed away.
struct Provisional(PathBuf);

impl Drop for Provisional {
    fn drop(&mut self) {
        // Its name is never used again, so after a rename there is nothing to hit.
        let _ = fs::remove_file(&self.0);
    }
}

/// Seconds spent in each stage; `None` for those that did not take place.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stages {
    pub load: Option<f64>,
    pub refresh: Option<f64>,
    pub scan: Option<f64>,
    pub save: Option<f64>,
}

pub struct Opened {
    pub outcome: ScanOutcome,
    /// `None` if a saved scan was refreshed.
    pub full_scan_reason: Option<FullScanReason>,
    pub seconds: Stages,
    /// Whether the saved scan, if any, should be replaced by this one.
    pub save_due: bool,
    pub save_error: Option<io::Error>,
}

impl Opened {
    /// Saves the scan if that is due. A failure is kept in `save_error`: the scan stands.
    pub fn save(&mut self, store: &Store) {
        if !self.save_due {
            return;
        }
        let started = Instant::now();
        self.save_error = store.save(&self.outcome.tree, &self.outcome.meta).err();
        self.seconds.save = Some(started.elapsed().as_secs_f64());
    }
}

/// Refreshes the saved scan of the target or, failing that, scans it anew, and saves the result
/// if that is due. Without a store nothing is read or written.
pub fn open(
    target: &Target,
    store: Option<&Store>,
    force_full: bool,
    progress: &Progress,
) -> Result<Opened, ScanError> {
    let mut opened = open_unsaved(target, store, force_full, progress)?;
    if let Some(store) = store {
        opened.save(store);
    }
    Ok(opened)
}

/// [`open`] up to the save, for a caller that shows the result first.
pub fn open_unsaved(
    target: &Target,
    store: Option<&Store>,
    force_full: bool,
    progress: &Progress,
) -> Result<Opened, ScanError> {
    match target {
        Target::Volume(volume) if method_for(target, is_elevated()) == Method::FileIndex => {
            let scanner = NtfsScanner::new(volume);
            reopen(volume, &scanner, store, force_full, progress)
        }
        // Nothing else can be refreshed, so there is nothing to look for.
        _ => {
            let reason = if force_full {
                FullScanReason::Requested
            } else {
                FullScanReason::NotSupported
            };
            let scanner = choose_scanner(target);
            scan_anew(&*scanner, reason, Stages::default(), progress)
        }
    }
}

/// [`open_unsaved`] for a volume with a given scanner.
pub fn reopen(
    volume: &Volume,
    scanner: &dyn Scanner,
    store: Option<&Store>,
    force_full: bool,
    progress: &Progress,
) -> Result<Opened, ScanError> {
    check_cancelled(progress)?;
    let mut seconds = Stages::default();
    let reason = match store {
        _ if force_full => FullScanReason::Requested,
        None => FullScanReason::NoSnapshot,
        Some(store) => match refreshed(volume, scanner, store, &mut seconds, progress)? {
            Ok(opened) => return Ok(opened),
            Err(reason) => reason,
        },
    };
    check_cancelled(progress)?;
    scan_anew(scanner, reason, seconds, progress)
}

/// The saved scan brought up to date, or why a full scan is needed instead.
fn refreshed(
    volume: &Volume,
    scanner: &dyn Scanner,
    store: &Store,
    seconds: &mut Stages,
    progress: &Progress,
) -> Result<Result<Opened, FullScanReason>, ScanError> {
    // Volumes without a serial number cannot be told apart.
    if volume.volume_id == 0 {
        return Ok(Err(FullScanReason::NoSnapshot));
    }
    let started = Instant::now();
    let loaded = store.load_within(volume.volume_id, volume.total.saturating_add(SIZE_SLACK));
    seconds.load = Some(started.elapsed().as_secs_f64());
    let (mut tree, mut meta) = match loaded {
        Ok(loaded) => loaded,
        Err(reason) => return Ok(Err(reason)),
    };
    let root = tree.name(tree.root());
    if !root.eq_ignore_ascii_case(volume.root.as_bytes()) {
        return Ok(Err(FullScanReason::VolumeChanged));
    }
    check_cancelled(progress)?;

    let saved_at = meta.taken_at;
    let started = Instant::now();
    let refresh = scanner.refresh(&mut tree, &mut meta, progress);
    seconds.refresh = Some(started.elapsed().as_secs_f64());
    let changed = match refresh {
        Ok(Refresh::Updated { changed }) => changed,
        Ok(Refresh::FullScanNeeded(reason)) => return Ok(Err(reason)),
        Err(error @ (ScanError::Cancelled | ScanError::NotFound)) => return Err(error),
        // Whatever else went wrong, a full scan reads the volume without the journal.
        Err(_) => return Ok(Err(FullScanReason::HistoryLost)),
    };
    check_cancelled(progress)?;

    let many = changed.saturating_mul(100) > (tree.len() as u64) * SAVE_AGAIN_PERCENT;
    let old = !(0..=SAVE_AGAIN_SECONDS).contains(&unix_now().saturating_sub(saved_at));
    Ok(Ok(Opened {
        outcome: ScanOutcome {
            unreadable: tree.skipped(),
            tree,
            meta,
            method: Method::FileIndex,
        },
        full_scan_reason: None,
        seconds: *seconds,
        save_due: many || old,
        save_error: None,
    }))
}

fn scan_anew(
    scanner: &dyn Scanner,
    reason: FullScanReason,
    mut seconds: Stages,
    progress: &Progress,
) -> Result<Opened, ScanError> {
    let started = Instant::now();
    let mut outcome = scanner.scan(progress)?;
    seconds.scan = Some(started.elapsed().as_secs_f64());
    check_cancelled(progress)?;
    // The folder ids of a folder scan are invented: nothing could refresh it.
    let save_due = outcome.method == Method::FileIndex && outcome.meta.volume_id != 0;
    if save_due {
        // Only the tree is saved: what could not be read must be counted in it.
        let missing = outcome.unreadable.saturating_sub(outcome.tree.skipped());
        outcome.tree.add_skipped(missing);
    }
    Ok(Opened {
        outcome,
        full_scan_reason: Some(reason),
        seconds,
        save_due,
        save_error: None,
    })
}

fn check_cancelled(progress: &Progress) -> Result<(), ScanError> {
    if progress.is_cancelled() {
        Err(ScanError::Cancelled)
    } else {
        Ok(())
    }
}

fn file_name(volume_id: u64) -> String {
    format!("{volume_id:016x}.unhd")
}

/// Whether the name is that of a provisional file of [`Store::save`].
fn is_provisional(name: &str) -> bool {
    let Some((id, rest)) = name
        .strip_suffix(".tmp")
        .and_then(|name| name.split_once(".unhd."))
    else {
        return false;
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    id.len() == 16
        && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && rest.split('-').count() == 3
        && rest.split('-').all(digits)
}

/// Best effort: what stays is tried again at the next save.
fn remove_leftovers(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_provisional) {
            continue;
        }
        // Neither call follows a link.
        let old = entry.metadata().is_ok_and(|metadata| {
            metadata.is_file()
                && metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.elapsed().ok())
                    .is_some_and(|age| age >= LEFTOVER_AGE)
        });
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 1;
    loop {
        match fs::rename(from, to) {
            Err(error)
                if tries < RENAME_TRIES
                    && (error.kind() == io::ErrorKind::PermissionDenied
                        || error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)) =>
            {
                tries += 1;
                thread::sleep(RENAME_PAUSE);
            }
            result => return result,
        }
    }
}

/// Zero if Windows does not say, so that nothing is loaded blindly.
fn available_memory() -> u64 {
    let mut status = MEMORYSTATUSEX {
        dwLength: mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is writable and states its own size.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return 0;
    }
    status.ullAvailPhys
}

/// Makes `dir` and the folder above it, closed to other users, and returns them open. Fails if
/// either is a link or belongs to someone else.
fn private_folder(dir: &Path, user: &str) -> io::Result<[File; 2]> {
    let parent = dir
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    if let Some(above) = parent.parent() {
        fs::create_dir_all(above)?;
    }
    let descriptor = Descriptor::private(user, "OICI")?;
    let parent = own_folder(parent, &descriptor, user, 0)?;
    let folder = own_folder(dir, &descriptor, user, WRITE_DAC)?;
    // It may have been there already, open to whoever its parent lets in.
    // SAFETY: the handle is open with the right to set the access list, and the descriptor
    // is a valid one.
    let set = unsafe {
        SetKernelObjectSecurity(
            folder.as_raw_handle(),
            DACL_SECURITY_INFORMATION,
            descriptor.0,
        )
    };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok([parent, folder])
}

/// Opens the folder at `path`, made with `descriptor` if it is missing. While the handle is
/// open the folder cannot be renamed or removed.
fn own_folder(path: &Path, descriptor: &Descriptor, user: &str, access: u32) -> io::Result<File> {
    let wide = extended(path);
    let attributes = descriptor.attributes();
    // SAFETY: `wide` is null-terminated and `attributes` points to a live descriptor.
    if unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
    }
    let folder = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL | access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = folder.metadata()?;
    let refuse = |what: &str| {
        Err(io::Error::other(format!(
            "{} {what}",
            path.to_string_lossy().replace(char::is_control, "?")
        )))
    };
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return refuse("is a link");
    }
    if !metadata.is_dir() {
        return refuse("is not a folder");
    }
    // An elevated process makes files that belong to the administrators.
    let owner = owner(&folder)?;
    if ![user, "S-1-5-32-544", "S-1-5-18"].contains(&owner.as_str()) {
        return refuse("belongs to another user");
    }
    Ok(folder)
}

fn create_private(path: &Path, user: &str) -> io::Result<File> {
    let descriptor = Descriptor::private(user, "")?;
    let attributes = descriptor.attributes();
    let wide = extended(path);
    // SAFETY: `wide` is null-terminated, `attributes` points to a live descriptor and there is
    // no template file.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so this is a handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) }.into())
}

/// A security descriptor allocated by Windows.
struct Descriptor(*mut c_void);

impl Descriptor {
    /// Owned by `user`, with access for them, the system and the administrators only, and
    /// nothing inherited.
    fn private(user: &str, inheritance: &str) -> io::Result<Self> {
        let entry = |who: &str| format!("(A;{inheritance};FA;;;{who})");
        let text = format!("O:{user}D:P{}{}{}", entry(user), entry("SY"), entry("BA"));
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut descriptor = ptr::null_mut();
        // SAFETY: `text` is null-terminated, `descriptor` is writable and its size is not
        // wanted.
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if converted == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }

    /// Valid while the descriptor lives.
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows for this value, which is its only owner.
        unsafe { LocalFree(self.0) };
    }
}

/// The security id of the user this process runs as, as text.
fn current_user() -> io::Result<String> {
    let mut token = ptr::null_mut();
    // SAFETY: the pseudo handle of this process is always valid and `token` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so `token` is a handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    // Room for the structure and the largest id, aligned for both.
    let mut buffer = [0u64; 32];
    let mut written = 0;
    // SAFETY: the token is open for querying and `buffer` is writable for the size passed.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            mem::size_of_val(&buffer) as u32,
            &mut written,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call filled the buffer with this structure, whose id points into it.
    unsafe { sid_text((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
}

fn owner(file: &File) -> io::Result<String> {
    let mut owner = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: the handle is open for reading its security, the two outputs are writable and
    // the others are not wanted.
    let error = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let descriptor = Descriptor(descriptor);
    // SAFETY: `owner` points into the descriptor, which is still alive.
    let text = unsafe { sid_text(owner) };
    drop(descriptor);
    text
}

/// # Safety
///
/// `sid` must point to a valid security id.
unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = ptr::null_mut();
    // SAFETY: the caller vouches for `sid`, and `text` is writable.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    // SAFETY: the call returned a null-terminated text.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` units before the null were just read.
    let result = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    // SAFETY: allocated by the conversion, and no longer used.
    unsafe { LocalFree(text.cast()) };
    Ok(result)
}
