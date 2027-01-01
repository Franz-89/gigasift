//! Volumes: which drives exist and what they are.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{self, MaybeUninit};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use gigasift_core::scan::ScanError;
use windows_sys::Win32::Foundation::{
    ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_DIR_NOT_ROOT, ERROR_INVALID_DRIVE,
    ERROR_INVALID_NAME, ERROR_MORE_DATA, ERROR_NETNAME_DELETED, ERROR_NETWORK_UNREACHABLE,
    ERROR_NO_MEDIA_IN_DRIVE, ERROR_NO_NETWORK, ERROR_NOT_CONNECTED, ERROR_NOT_READY,
    ERROR_SEM_TIMEOUT, ERROR_UNEXP_NET_ERR, FVE_E_LOCKED_VOLUME, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    DISK_SPACE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FileIdInfo, FindFirstVolumeW,
    FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDiskSpaceInformationW, GetDriveTypeW,
    GetFileInformationByHandleEx, GetLogicalDrives, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, GetVolumePathNamesForVolumeNameW,
    QueryDosDeviceW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    GetThreadErrorMode, SEM_FAILCRITICALERRORS, SetThreadErrorMode,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE};

/// How long a listing waits for network drives: a server that is gone can take a minute to fail.
const NETWORK_PATIENCE: Duration = Duration::from_secs(5);

/// Probes of network roots that have not come back, in the whole process.
static NETWORK_PROBES: Pending<Result<Volume, Option<SkipReason>>> = Mutex::new(BTreeMap::new());

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Other,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Volume {
    /// `C:\`, a folder a volume is mounted in, or `\\server\share\`; always ends with `\`.
    pub root: String,
    pub label: String,
    pub file_system: String,
    /// The serial number: 64 bits on NTFS and ReFS, 32 elsewhere.
    pub volume_id: u64,
    pub total: u64,
    pub free: u64,
    pub kind: DriveKind,
    /// `None` when the drive does not say.
    pub rotational: Option<bool>,
}

impl Volume {
    /// Windows can compress files where they are here, and read them.
    pub fn compresses_in_place(&self) -> bool {
        self.file_system.eq_ignore_ascii_case("NTFS") && self.kind != DriveKind::Network
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SkipReason {
    /// Encrypted and not unlocked.
    Locked,
    /// A network drive whose server does not answer.
    NotResponding,
    /// Unformatted, damaged or closed to this user.
    Unreadable,
}

/// A volume that is there but could not be queried.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SkippedVolume {
    pub root: String,
    pub reason: SkipReason,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct VolumeSurvey {
    pub volumes: Vec<Volume>,
    pub skipped: Vec<SkippedVolume>,
}

/// Every volume that can be read: drive letters first, then volumes mounted only in folders.
pub fn list_volumes() -> Vec<Volume> {
    survey_volumes().volumes
}

/// [`list_volumes`], with the volumes it had to leave out. Drives without media are in neither:
/// there is nothing to report about them.
pub fn survey_volumes() -> VolumeSurvey {
    let _quiet = QuietErrors::new();
    let mut roots = drive_roots();
    roots.extend(folder_mounts());

    let (network, local): (Vec<_>, Vec<_>) = roots
        .into_iter()
        .partition(|root| drive_type(root) == DRIVE_REMOTE);
    // Started first, so that the local drives are queried while the servers answer.
    let probes = Probes::start(
        &NETWORK_PROBES,
        network.clone(),
        NETWORK_PATIENCE,
        Arc::new(|root: &str| query(root.to_string()).map_err(|error| skip_reason(&error))),
    );

    let mut survey = VolumeSurvey {
        volumes: Vec::new(),
        skipped: Vec::new(),
    };
    let local: Vec<_> = local
        .into_iter()
        .map(|root| {
            let answer = query(root.clone()).map_err(|error| skip_reason(&error));
            (root, Some(answer))
        })
        .collect();
    for (root, answer) in local
        .into_iter()
        .chain(network.into_iter().zip(probes.answers()))
    {
        let reason = match answer {
            Some(Ok(volume)) => {
                survey.volumes.push(volume);
                continue;
            }
            Some(Err(reason)) => reason,
            None => Some(SkipReason::NotResponding),
        };
        if let Some(reason) = reason {
            survey.skipped.push(SkippedVolume { root, reason });
        }
    }
    // Drive letters, then folders (which always sit below a letter and are longer).
    survey
        .volumes
        .sort_by(|a, b| (a.root.len() > 3, &a.root).cmp(&(b.root.len() > 3, &b.root)));
    survey
}

/// Why a volume is left out; `None` for a drive without media.
fn skip_reason(error: &io::Error) -> Option<SkipReason> {
    let silent_server = [
        ERROR_BAD_NETPATH,
        ERROR_BAD_NET_NAME,
        ERROR_UNEXP_NET_ERR,
        ERROR_NETNAME_DELETED,
        ERROR_SEM_TIMEOUT,
        ERROR_NO_NETWORK,
        ERROR_NETWORK_UNREACHABLE,
        ERROR_NOT_CONNECTED,
    ];
    let code = error.raw_os_error().unwrap_or_default();
    if code == FVE_E_LOCKED_VOLUME {
        Some(SkipReason::Locked)
    } else if [ERROR_NOT_READY, ERROR_NO_MEDIA_IN_DRIVE].contains(&(code as u32)) {
        None
    } else if silent_server.contains(&(code as u32)) {
        Some(SkipReason::NotResponding)
    } else {
        Some(SkipReason::Unreadable)
    }
}

/// The volume that holds `path`, which need not exist.
pub fn volume_of(path: &Path) -> Result<Volume, ScanError> {
    let _quiet = QuietErrors::new();
    // `C:` alone means the drive here, not the current directory on it.
    let path = match path.as_os_str().as_encoded_bytes() {
        [letter, b':'] if letter.is_ascii_alphabetic() => format!("{}:\\", *letter as char).into(),
        _ => std::path::absolute(path)?,
    };
    let path = extended(&path);

    // The mount point is never longer than the path, plus a trailing separator.
    let mut root = vec![0u16; path.len() + 1];
    // SAFETY: `path` is null-terminated and `root` is writable for the length passed.
    let found = unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if found == 0 {
        return Err(scan_error(io::Error::last_os_error()));
    }
    query(plain_root(&text(&root))).map_err(scan_error)
}

pub fn is_elevated() -> bool {
    let mut token = ptr::null_mut();
    // SAFETY: the pseudo handle of this process is always valid and `token` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    // SAFETY: the call succeeded, so `token` is a handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let size = mem::size_of::<TOKEN_ELEVATION>() as u32;
    let mut written = 0;
    // SAFETY: `elevation` is writable for `size` bytes and the token is open for querying.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size,
            &mut written,
        )
    };
    read != 0 && elevation.TokenIsElevated != 0
}

/// Keeps a drive without media from opening a system dialog, for this thread.
pub(crate) struct QuietErrors(Option<u32>);

impl QuietErrors {
    pub(crate) fn new() -> Self {
        let mut previous = 0;
        // SAFETY: takes no arguments.
        let mode = unsafe { GetThreadErrorMode() } | SEM_FAILCRITICALERRORS;
        // SAFETY: `previous` is writable.
        let set = unsafe { SetThreadErrorMode(mode, &mut previous) };
        Self((set != 0).then_some(previous))
    }
}

impl Drop for QuietErrors {
    fn drop(&mut self) {
        if let Some(previous) = self.0 {
            // SAFETY: a null pointer is allowed for the previous mode.
            unsafe { SetThreadErrorMode(previous, ptr::null_mut()) };
        }
    }
}

pub(crate) fn query(root: String) -> io::Result<Volume> {
    let _quiet = QuietErrors::new();
    let wide_root = extended(Path::new(&root));

    let mut label = [0u16; 261];
    let mut file_system = [0u16; 261];
    let mut serial = 0;
    // SAFETY: `wide_root` is null-terminated, both buffers are writable for the lengths passed
    // and the outputs that are not wanted may be null.
    let read = unsafe {
        GetVolumeInformationW(
            wide_root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            &mut serial,
            ptr::null_mut(),
            ptr::null_mut(),
            file_system.as_mut_ptr(),
            file_system.len() as u32,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }

    let (mut total, mut free) = (0, 0);
    // Both as this user sees them: under a quota, the free bytes of the whole volume would not
    // match the total.
    // SAFETY: `wide_root` is null-terminated and the outputs are writable or null.
    let read =
        unsafe { GetDiskFreeSpaceExW(wide_root.as_ptr(), &mut free, &mut total, ptr::null_mut()) };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }

    let kind = match drive_type(&root) {
        DRIVE_FIXED => DriveKind::Fixed,
        DRIVE_REMOVABLE => DriveKind::Removable,
        DRIVE_REMOTE => DriveKind::Network,
        _ => DriveKind::Other,
    };

    Ok(Volume {
        label: told(until_null(&label)),
        file_system: told(until_null(&file_system)),
        volume_id: long_serial(&root).unwrap_or(u64::from(serial)),
        total,
        free,
        kind,
        rotational: if kind == DriveKind::Network {
            None
        } else {
            rotational(&root)
        },
        root,
    })
}

/// [`ScanError::NotFound`] if nothing is mounted at the root any more: a folder that a volume was
/// mounted in is still there then, and is empty.
pub(crate) fn check_mounted(root: &str) -> Result<(), ScanError> {
    let _quiet = QuietErrors::new();
    let root = extended(Path::new(root));
    // SAFETY: `root` is null-terminated, and every output may be null if it is not wanted.
    let read = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code) if code as u32 == ERROR_DIR_NOT_ROOT => Err(ScanError::NotFound),
        _ => Err(scan_error(error)),
    }
}

fn drive_type(root: &str) -> u32 {
    let root = extended(Path::new(root));
    // SAFETY: `root` is null-terminated.
    unsafe { GetDriveTypeW(root.as_ptr()) }
}

/// The 64-bit serial number, which needs no privileges through the root directory.
fn long_serial(root: &str) -> Option<u64> {
    let directory = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(from_wide(&extended(Path::new(root))))
        .ok()?;
    let info: FILE_ID_INFO = {
        let mut info = MaybeUninit::<FILE_ID_INFO>::zeroed();
        // SAFETY: the handle is open and `info` is writable for the size passed.
        let read = unsafe {
            GetFileInformationByHandleEx(
                directory.as_raw_handle(),
                FileIdInfo,
                info.as_mut_ptr().cast(),
                mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        if read == 0 {
            return None;
        }
        // SAFETY: plain integers, zeroed before the call filled them.
        unsafe { info.assume_init() }
    };
    Some(info.VolumeSerialNumber).filter(|serial| *serial != 0)
}

/// Whether seeking costs time, as on a spinning disk.
fn rotational(root: &str) -> Option<bool> {
    // The volume device is named without the trailing separator.
    let device = volume_name(root).ok()?;
    let device: File = OpenOptions::new()
        .access_mode(0)
        .open(device.trim_end_matches('\\'))
        .ok()?;

    let question = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR {
        Version: 0,
        Size: 0,
        IncursSeekPenalty: 0,
    };
    let size = mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32;
    let mut written = 0;
    // SAFETY: the handle is open, both structures are valid for the sizes passed and the call
    // is synchronous.
    let answered = unsafe {
        DeviceIoControl(
            device.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const question).cast(),
            mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&raw mut answer).cast(),
            size,
            &mut written,
            ptr::null_mut(),
        )
    };
    (answered != 0 && written >= size).then_some(answer.IncursSeekPenalty != 0)
}

/// The `\\?\Volume{...}\` name of a mount point; network and substituted drives have none.
pub(crate) fn volume_name(root: impl AsRef<Path>) -> io::Result<String> {
    let root = extended(root.as_ref());
    let mut name = [0u16; 64];
    // SAFETY: `root` is null-terminated and `name` is writable for the length passed.
    let read = unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(text(&name))
}

/// Whether the root is that of a drive which only stands for a folder, as `subst` makes them.
pub fn is_substituted(root: &str) -> bool {
    let drive: Vec<u16> = root
        .trim_end_matches('\\')
        .encode_utf16()
        .chain([0])
        .collect();
    leads_to_a_path(|target| {
        // SAFETY: `drive` is null-terminated and `target` is writable for the length passed.
        unsafe { QueryDosDeviceW(drive.as_ptr(), target.as_mut_ptr(), target.len() as u32) }
    })
}

/// Whether `ask`, which fills in what a drive letter stands for as `QueryDosDeviceW` does,
/// names a path.
fn leads_to_a_path(ask: impl FnOnce(&mut [u16]) -> u32) -> bool {
    // The longest a path can be: the call gives nothing into a buffer that is too small.
    let mut target = vec![0u16; 32 * 1024];
    // A volume leads to a device, a substituted drive to another path.
    ask(&mut target) != 0 && text(&target).starts_with(r"\??\")
}

/// The bytes in use on the whole volume. [`Volume::total`] and [`Volume::free`] are what this
/// user sees, which under a quota is only their share; they are what is left to go by where the
/// system cannot tell more.
pub fn used_space(volume: &Volume) -> u64 {
    let _quiet = QuietErrors::new();
    let root = extended(Path::new(&volume.root));
    let mut space = MaybeUninit::<DISK_SPACE_INFORMATION>::zeroed();
    // SAFETY: `root` is null-terminated and `space` is writable for the structure expected.
    let status = unsafe { GetDiskSpaceInformationW(root.as_ptr(), space.as_mut_ptr()) };
    // SAFETY: plain integers, zeroed before the call.
    let space = unsafe { space.assume_init() };
    (status >= 0)
        .then(|| used_bytes(&space))
        .flatten()
        .unwrap_or_else(|| volume.total.saturating_sub(volume.free))
}

/// `None` for figures that do not add up.
fn used_bytes(space: &DISK_SPACE_INFORMATION) -> Option<u64> {
    let unit = u64::from(space.SectorsPerAllocationUnit) * u64::from(space.BytesPerSector);
    space
        .ActualTotalAllocationUnits
        .checked_sub(space.ActualAvailableAllocationUnits)?
        .checked_sub(space.ActualPoolUnavailableAllocationUnits)?
        .checked_mul(unit)
        .filter(|_| unit > 0)
}

fn drive_roots() -> Vec<String> {
    // SAFETY: takes no arguments.
    let drives = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(bit, _)| drives & (1 << bit) != 0)
        .map(|(_, letter)| format!("{letter}:\\"))
        .collect()
}

/// The folders that are the only way into a volume.
fn folder_mounts() -> Vec<String> {
    let mut mounts = Vec::new();
    let mut name = [0u16; 64];
    // SAFETY: `name` is writable for the length passed.
    let search = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if search == INVALID_HANDLE_VALUE {
        return mounts;
    }
    let search = VolumeSearch(search);
    loop {
        mounts.extend(folder_root(mount_points(&name)));
        // SAFETY: the search is open and `name` is writable for the length passed.
        if unsafe { FindNextVolumeW(search.0, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }
    mounts
}

/// An open volume search, closed when dropped.
struct VolumeSearch(HANDLE);

impl Drop for VolumeSearch {
    fn drop(&mut self) {
        // SAFETY: the handle is open and owned by this value alone.
        unsafe { FindVolumeClose(self.0) };
    }
}

/// Every path a volume is mounted at; `name` is its null-terminated `\\?\Volume{...}\` name.
fn mount_points(name: &[u16]) -> Vec<String> {
    let paths = mount_paths(name).into_iter();
    paths
        .map(|path| told(&path.encode_wide().collect::<Vec<_>>()))
        .collect()
}

/// [`mount_points`] as Windows gives them, for who is to open one.
pub(crate) fn mount_paths(name: &[u16]) -> Vec<OsString> {
    let mut paths = vec![0u16; 261];
    loop {
        let mut needed = 0;
        // SAFETY: `name` is null-terminated, `paths` is writable for the length passed.
        let read = unsafe {
            GetVolumePathNamesForVolumeNameW(
                name.as_ptr(),
                paths.as_mut_ptr(),
                paths.len() as u32,
                &mut needed,
            )
        };
        if read != 0 {
            return texts(&paths);
        }
        let too_small = io::Error::last_os_error().raw_os_error() == Some(ERROR_MORE_DATA as i32);
        if !too_small || needed as usize <= paths.len() {
            return Vec::new();
        }
        paths.resize(needed as usize, 0);
    }
}

/// The folder to list a volume under, unless a drive letter lists it already.
fn folder_root(mount_points: Vec<String>) -> Option<String> {
    if mount_points.iter().any(|path| path.len() <= 3) {
        return None;
    }
    mount_points.into_iter().min()
}

/// Turns the `\\?\` spellings into the usual ones, so that one volume has one root.
pub fn plain_root(root: &str) -> String {
    let mut root = match root.strip_prefix(r"\\?\") {
        Some(rest)
            if rest
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\")) =>
        {
            format!(r"\\{}", &rest[4..])
        }
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
        _ => root.to_string(),
    };
    if root.as_bytes().get(1) == Some(&b':') {
        root[..1].make_ascii_uppercase();
    }
    if !root.ends_with('\\') {
        root.push('\\');
    }
    root
}

/// The probes running now, by root.
type Pending<R> = Mutex<BTreeMap<String, Arc<Slot<R>>>>;

/// Where one probe leaves its answer for everyone waiting on it.
struct Slot<R> {
    /// `None` while running; `Some(None)` if the probe ended without an answer.
    answer: Mutex<Option<Option<R>>>,
    ended: Condvar,
}

/// Questions to drives that may never answer, each on its own thread. A root has one probe at a
/// time: callers that come while it runs wait for its answer, each only as long as it likes.
struct Probes<R> {
    slots: Vec<Arc<Slot<R>>>,
    deadline: Instant,
}

impl<R: Clone + Send + 'static> Probes<R> {
    fn start(
        pending: &'static Pending<R>,
        roots: Vec<String>,
        patience: Duration,
        ask: Arc<dyn Fn(&str) -> R + Send + Sync>,
    ) -> Self {
        let deadline = Instant::now() + patience;
        let slots = roots
            .into_iter()
            .map(|root| {
                let slot = match lock(pending).entry(root.clone()) {
                    Entry::Occupied(running) => return Arc::clone(running.get()),
                    Entry::Vacant(free) => Arc::clone(free.insert(Arc::new(Slot {
                        answer: Mutex::new(None),
                        ended: Condvar::new(),
                    }))),
                };
                let probe = Probe {
                    pending,
                    root,
                    slot: Arc::clone(&slot),
                    answer: None,
                };
                let ask = Arc::clone(&ask);
                // If the thread cannot start, dropping the closure ends the probe.
                let _ = thread::Builder::new().spawn(move || probe.run(&*ask));
                slot
            })
            .collect();
        Self { slots, deadline }
    }

    /// The answers in the order of the roots, `None` for those that did not come in time.
    fn answers(self) -> Vec<Option<R>> {
        self.slots
            .iter()
            .map(|slot| {
                let left = self.deadline.saturating_duration_since(Instant::now());
                let (answer, _) = slot
                    .ended
                    .wait_timeout_while(lock(&slot.answer), left, |answer| answer.is_none())
                    .unwrap_or_else(PoisonError::into_inner);
                answer.clone().flatten()
            })
            .collect()
    }
}

/// The running end of a slot. Dropping it, even in a panic, frees the root and wakes the callers.
struct Probe<R: 'static> {
    pending: &'static Pending<R>,
    root: String,
    slot: Arc<Slot<R>>,
    answer: Option<R>,
}

impl<R> Probe<R> {
    fn run(mut self, ask: &(dyn Fn(&str) -> R + Send + Sync)) {
        self.answer = Some(ask(&self.root));
    }
}

impl<R> Drop for Probe<R> {
    fn drop(&mut self) {
        // Before the answer: whoever receives it may ask again at once.
        lock(self.pending).remove(&self.root);
        *lock(&self.slot.answer) = Some(self.answer.take());
        self.slot.ended.notify_all();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every change made under these locks is a single step, so a panic leaves nothing half done.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn scan_error(error: io::Error) -> ScanError {
    let gone = [
        ERROR_NOT_READY,
        ERROR_BAD_NETPATH,
        ERROR_BAD_NET_NAME,
        ERROR_INVALID_DRIVE,
        // What a share that does not exist answers.
        ERROR_INVALID_NAME,
    ];
    match error.raw_os_error() {
        Some(code) if gone.contains(&(code as u32)) => ScanError::NotFound,
        _ => error.into(),
    }
}

/// An absolute path as Win32 takes it at any length, null-terminated: without the `\\?\` prefix
/// it stops at 260 characters unless both Windows and the executable opt in.
fn extended(path: &Path) -> Vec<u16> {
    const SEPARATOR: u16 = b'\\' as u16;
    let path: Vec<u16> = path.as_os_str().encode_wide().collect();
    let (prefix, rest) = match path.as_slice() {
        // Already a verbatim or device path.
        [SEPARATOR, SEPARATOR, mark, SEPARATOR, ..]
            if *mark == u16::from(b'?') || *mark == u16::from(b'.') =>
        {
            ("", &path[..])
        }
        [SEPARATOR, SEPARATOR, share @ ..] => (r"\\?\UNC\", share),
        [_, colon, SEPARATOR, ..] if *colon == u16::from(b':') => (r"\\?\", &path[..]),
        _ => ("", &path[..]),
    };
    prefix
        .encode_utf16()
        .chain(rest.iter().copied())
        .chain([0])
        .collect()
}

/// The text of a null-terminated path, lossless.
fn from_wide(path: &[u16]) -> OsString {
    OsString::from_wide(path.strip_suffix(&[0]).unwrap_or(path))
}

/// The text before the first null.
fn text(buffer: &[u16]) -> String {
    String::from_utf16_lossy(until_null(buffer))
}

fn until_null(buffer: &[u16]) -> &[u16] {
    let end = buffer.iter().position(|&unit| unit == 0);
    &buffer[..end.unwrap_or(buffer.len())]
}

/// A name to be shown, with half of a surrogate pair written by its number, as `<U+D800>`.
fn told(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied())
        .map(|unit| match unit {
            Ok(c) => c.to_string(),
            Err(half) => format!("<U+{:04X}>", half.unpaired_surrogate()),
        })
        .collect()
}

/// A list of null-terminated texts, ended by an empty one.
fn texts(buffer: &[u16]) -> Vec<OsString> {
    buffer
        .split(|&unit| unit == 0)
        .take_while(|part| !part.is_empty())
        .map(OsString::from_wide)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_NO_MEDIA_IN_DRIVE, ERROR_SEM_TIMEOUT, ERROR_UNRECOGNIZED_VOLUME,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        GetThreadErrorMode, SEM_NOGPFAULTERRORBOX,
    };

    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn error_mode() -> u32 {
        // SAFETY: takes no arguments.
        unsafe { GetThreadErrorMode() }
    }

    #[test]
    fn error_dialogs_are_off_only_while_a_drive_is_queried() {
        let original = error_mode();
        // SAFETY: a null pointer is allowed for the previous mode.
        unsafe { SetThreadErrorMode(SEM_NOGPFAULTERRORBOX, ptr::null_mut()) };

        let quiet = QuietErrors::new();
        assert_eq!(error_mode(), SEM_NOGPFAULTERRORBOX | SEM_FAILCRITICALERRORS);
        drop(quiet);

        assert_eq!(error_mode(), SEM_NOGPFAULTERRORBOX);
        // SAFETY: as above.
        unsafe { SetThreadErrorMode(original, ptr::null_mut()) };
    }

    type Ask = Arc<dyn Fn(&str) -> usize + Send + Sync>;

    /// A probe that waits until the sender is dropped or used, then tells which run it was.
    fn gated_probe() -> (mpsc::Sender<()>, Arc<AtomicUsize>, Ask) {
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let runs = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&runs);
        let ask = Arc::new(move |_: &str| {
            let run = count.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = gate.lock().unwrap().recv();
            run
        });
        (release, runs, ask)
    }

    #[test]
    fn a_substituted_drive_is_told_however_long_its_folder_is() {
        // As the system answers: nothing, if the buffer is too small for the target.
        let answer = |target: String| {
            move |buffer: &mut [u16]| {
                let wide: Vec<u16> = target.encode_utf16().chain([0, 0]).collect();
                let Some(room) = buffer.get_mut(..wide.len()) else {
                    return 0;
                };
                room.copy_from_slice(&wide);
                wide.len() as u32
            }
        };
        let long = "a".repeat(600);

        assert!(leads_to_a_path(answer(format!(r"\??\C:\{long}"))));
        assert!(leads_to_a_path(answer(r"\??\C:\a".to_string())));
        assert!(!leads_to_a_path(answer(
            r"\Device\HarddiskVolume3".to_string()
        )));
    }

    #[test]
    fn used_space_is_that_of_the_volume_and_not_of_the_user() {
        // SAFETY: plain integers.
        let mut space: DISK_SPACE_INFORMATION = unsafe { mem::zeroed() };
        space.SectorsPerAllocationUnit = 8;
        space.BytesPerSector = 512;
        space.ActualTotalAllocationUnits = 1000;
        space.ActualAvailableAllocationUnits = 300;
        // A quota leaves this user less of both.
        space.CallerTotalAllocationUnits = 100;
        space.CallerAvailableAllocationUnits = 40;

        assert_eq!(used_bytes(&space), Some(700 * 4096));
        // Space the pool behind the volume cannot give is not in use.
        space.ActualPoolUnavailableAllocationUnits = 50;
        assert_eq!(used_bytes(&space), Some(650 * 4096));
        space.ActualAvailableAllocationUnits = 1001;
        assert_eq!(used_bytes(&space), None);
    }

    #[test]
    fn a_stuck_drive_does_not_hold_up_the_others() {
        static PENDING: Pending<usize> = Mutex::new(BTreeMap::new());
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let ask = Arc::new(move |root: &str| {
            if root == "stuck" {
                let _ = gate.lock().unwrap().recv();
            }
            root.len()
        });

        let patience = Duration::from_secs(60);
        let roots = strings(&["a", "stuck", "bbb"]);
        let mut probes = Probes::start(&PENDING, roots, patience, ask);
        // The others answer while the stuck one is still out, however long their threads take.
        for (quick, expected) in [(0, 1), (2, 3)] {
            let slots = vec![Arc::clone(&probes.slots[quick])];
            let deadline = probes.deadline;
            assert_eq!(Probes { slots, deadline }.answers(), [Some(expected)]);
        }
        // Out of patience: what has come is told, and the stuck one is not waited for.
        probes.deadline = Instant::now();

        assert_eq!(probes.answers(), [Some(1), None, Some(3)]);
        drop(release);
    }

    #[test]
    fn callers_at_the_same_time_share_one_probe() {
        static PENDING: Pending<usize> = Mutex::new(BTreeMap::new());
        let (release, runs, ask) = gated_probe();
        let patience = Duration::from_secs(30);

        let first = Probes::start(&PENDING, strings(&["share"]), patience, ask.clone());
        let second = Probes::start(&PENDING, strings(&["share"]), patience, ask);
        let second = thread::spawn(move || second.answers());
        drop(release);

        assert_eq!(first.answers(), [Some(1)]);
        assert_eq!(second.join().unwrap(), [Some(1)]);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_stuck_probe_is_not_repeated_until_it_ends() {
        static PENDING: Pending<usize> = Mutex::new(BTreeMap::new());
        let (release, runs, ask) = gated_probe();
        let short = Duration::from_millis(200);

        let first = Probes::start(&PENDING, strings(&["share"]), short, ask.clone());
        let second = Probes::start(&PENDING, strings(&["share"]), short, ask.clone());
        // Both wait on the same question, whenever its thread gets to run.
        assert!(Arc::ptr_eq(&first.slots[0], &second.slots[0]));
        assert_eq!(first.answers(), [None]);
        assert_eq!(second.answers(), [None]);
        let started = Instant::now();
        while runs.load(Ordering::SeqCst) == 0 {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "the probe did not start"
            );
            thread::yield_now();
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        drop(release);
        let started = Instant::now();
        while !lock(&PENDING).is_empty() {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "the probe did not end"
            );
            thread::yield_now();
        }
        let long = Duration::from_secs(30);
        let answers = Probes::start(&PENDING, strings(&["share"]), long, ask).answers();
        assert_eq!(answers, [Some(2)]);
    }

    #[test]
    fn win32_calls_get_extended_length_paths() {
        for (path, expected) in [
            (r"C:\", r"\\?\C:\"),
            (r"C:\mnt\data", r"\\?\C:\mnt\data"),
            (r"\\server\share\folder", r"\\?\UNC\server\share\folder"),
            (r"\\?\C:\x", r"\\?\C:\x"),
            (r"\\?\UNC\server\share\", r"\\?\UNC\server\share\"),
            (r"\\?\Volume{0}\", r"\\?\Volume{0}\"),
            (r"\\.\NUL", r"\\.\NUL"),
        ] {
            let wide: Vec<u16> = expected.encode_utf16().chain([0]).collect();
            assert_eq!(extended(Path::new(path)), wide, "{path}");
        }
    }

    #[test]
    fn a_local_drive_has_a_volume_name() {
        let root = format!("{}\\", std::env::var("SystemDrive").unwrap());

        let name = volume_name(&root).unwrap();
        assert!(!is_substituted(&root));

        assert!(name.starts_with(r"\\?\Volume{"), "{name}");
    }

    #[test]
    fn a_volume_that_cannot_be_read_is_reported_unless_it_is_empty() {
        for (code, reason) in [
            (ERROR_NOT_READY as i32, None),
            (ERROR_NO_MEDIA_IN_DRIVE as i32, None),
            (FVE_E_LOCKED_VOLUME, Some(SkipReason::Locked)),
            (ERROR_BAD_NETPATH as i32, Some(SkipReason::NotResponding)),
            (ERROR_SEM_TIMEOUT as i32, Some(SkipReason::NotResponding)),
            (ERROR_ACCESS_DENIED as i32, Some(SkipReason::Unreadable)),
            (
                ERROR_UNRECOGNIZED_VOLUME as i32,
                Some(SkipReason::Unreadable),
            ),
        ] {
            let error = io::Error::from_raw_os_error(code);
            assert_eq!(skip_reason(&error), reason, "{code}");
        }
    }

    #[test]
    fn only_volumes_without_a_drive_letter_are_listed_under_a_folder() {
        assert_eq!(folder_root(strings(&[r"C:\mnt\data\", r"D:\"])), None);
        assert_eq!(folder_root(strings(&[])), None);
        assert_eq!(
            folder_root(strings(&[r"C:\mnt\two\", r"C:\mnt\one\"])),
            Some(r"C:\mnt\one\".to_string())
        );
    }

    #[test]
    fn roots_are_spelled_one_way() {
        for (spelled, root) in [
            (r"c:\", r"C:\"),
            (r"\\?\c:\", r"C:\"),
            (r"\\?\C:\mnt\data", "C:\\mnt\\data\\"),
            (r"\\?\UNC\server\share\", "\\\\server\\share\\"),
            (r"\\server\share", "\\\\server\\share\\"),
            (r"\\?\Volume{0}\", "\\\\?\\Volume{0}\\"),
        ] {
            assert_eq!(plain_root(spelled), root, "{spelled}");
        }
    }

    #[test]
    fn a_list_of_paths_ends_at_the_empty_one() {
        let buffer: Vec<u16> = "C:\\\0D:\\mnt\\\0\0junk\0".encode_utf16().collect();

        assert_eq!(texts(&buffer), [r"C:\", "D:\\mnt\\"]);
        assert_eq!(text(&buffer), r"C:\");
        let half = [u16::from(b'a'), 0xd800, 0xd83d, 0xde00, 0xdc00];
        assert_eq!(told(&half), "a<U+D800>\u{1f600}<U+DC00>");
    }
}
