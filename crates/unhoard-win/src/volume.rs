//! Volumes: which drives exist and what they are.

use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{self, MaybeUninit};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use unhoard_core::scan::ScanError;
use windows_sys::Win32::Foundation::{
    ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_INVALID_DRIVE, ERROR_INVALID_NAME,
    ERROR_MORE_DATA, ERROR_NOT_READY, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FileIdInfo, FindFirstVolumeW, FindNextVolumeW,
    FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileInformationByHandleEx,
    GetLogicalDrives, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    GetVolumePathNamesForVolumeNameW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE};

/// How long a listing waits for network drives: a server that is gone can take a minute to fail.
const NETWORK_PATIENCE: Duration = Duration::from_secs(5);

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

/// Every volume that can be read: drive letters first, then volumes mounted only in folders.
///
/// Drives without media, locked or unformatted volumes and network drives that do not answer
/// are left out: there is nothing on them to measure.
pub fn list_volumes() -> Vec<Volume> {
    let _quiet = QuietErrors::new();
    let mut roots = drive_roots();
    roots.extend(folder_mounts());

    let (network, local): (Vec<_>, Vec<_>) = roots
        .into_iter()
        .partition(|root| drive_type(root) == DRIVE_REMOTE);
    let network = answered_in_time(network, NETWORK_PATIENCE, |root| query(root).ok());

    let mut volumes: Vec<Volume> = local
        .into_iter()
        .filter_map(|root| query(root).ok())
        .chain(network.into_iter().flatten())
        .collect();
    // Drive letters, then folders (which always sit below a letter and are longer).
    volumes.sort_by(|a, b| (a.root.len() > 3, &a.root).cmp(&(b.root.len() > 3, &b.root)));
    volumes
}

/// The volume that holds `path`, which need not exist.
pub fn volume_of(path: &Path) -> Result<Volume, ScanError> {
    let _quiet = QuietErrors::new();
    // `C:` alone means the drive here, not the current directory on it.
    let path = match path.as_os_str().as_encoded_bytes() {
        [letter, b':'] if letter.is_ascii_alphabetic() => format!("{}:\\", *letter as char).into(),
        _ => std::path::absolute(path)?,
    };
    let path = wide(&path);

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
struct QuietErrors(u32);

impl QuietErrors {
    fn new() -> Self {
        let mut previous = 0;
        // SAFETY: `previous` is writable.
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut previous) };
        Self(previous)
    }
}

impl Drop for QuietErrors {
    fn drop(&mut self) {
        // SAFETY: a null pointer is allowed for the previous mode.
        unsafe { SetThreadErrorMode(self.0, ptr::null_mut()) };
    }
}

fn query(root: String) -> io::Result<Volume> {
    let _quiet = QuietErrors::new();
    let wide_root = wide(Path::new(&root));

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
    // SAFETY: `wide_root` is null-terminated and the outputs are writable or null.
    let read =
        unsafe { GetDiskFreeSpaceExW(wide_root.as_ptr(), ptr::null_mut(), &mut total, &mut free) };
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
        label: text(&label),
        file_system: text(&file_system),
        volume_id: long_serial(&root).unwrap_or(u64::from(serial)),
        total,
        // A per-user quota limits `total` but not the free bytes of the volume.
        free: free.min(total),
        kind,
        rotational: if kind == DriveKind::Network {
            None
        } else {
            rotational(&root)
        },
        root,
    })
}

fn drive_type(root: &str) -> u32 {
    let root = wide(Path::new(root));
    // SAFETY: `root` is null-terminated.
    unsafe { GetDriveTypeW(root.as_ptr()) }
}

/// The 64-bit serial number, which needs no privileges through the root directory.
fn long_serial(root: &str) -> Option<u64> {
    let directory = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(root)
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
    let device = volume_name(root)?;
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
fn volume_name(root: &str) -> Option<String> {
    let root = wide(Path::new(root));
    let mut name = [0u16; 64];
    // SAFETY: `root` is null-terminated and `name` is writable for the length passed.
    let read = unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    (read != 0).then(|| text(&name))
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
    loop {
        mounts.extend(folder_root(mount_points(&name)));
        // SAFETY: `search` is open and `name` is writable for the length passed.
        if unsafe { FindNextVolumeW(search, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }
    // SAFETY: `search` is open and not used again.
    unsafe { FindVolumeClose(search) };
    mounts
}

/// Every path a volume is mounted at; `name` is its null-terminated `\\?\Volume{...}\` name.
fn mount_points(name: &[u16]) -> Vec<String> {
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
fn plain_root(root: &str) -> String {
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

/// Runs `ask` on a thread per item and keeps the answers that arrive within `patience`, in the
/// order of the items. A thread that is still stuck is left to finish on its own.
fn answered_in_time<T, R>(items: Vec<T>, patience: Duration, ask: fn(T) -> R) -> Vec<R>
where
    T: Send + 'static,
    R: Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    let mut answers: Vec<Option<R>> = items.iter().map(|_| None).collect();
    for (index, item) in items.into_iter().enumerate() {
        let sender = sender.clone();
        // A thread that cannot start costs only its own answer.
        let _ = thread::Builder::new().spawn(move || sender.send((index, ask(item))));
    }
    drop(sender);

    let deadline = Instant::now() + patience;
    while let Ok((index, answer)) =
        receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        answers[index] = Some(answer);
    }
    answers.into_iter().flatten().collect()
}

fn scan_error(error: io::Error) -> ScanError {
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

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The text before the first null.
fn text(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&unit| unit == 0);
    String::from_utf16_lossy(&buffer[..end.unwrap_or(buffer.len())])
}

/// A list of null-terminated texts, ended by an empty one.
fn texts(buffer: &[u16]) -> Vec<String> {
    buffer
        .split(|&unit| unit == 0)
        .take_while(|part| !part.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Diagnostics::Debug::GetThreadErrorMode;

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
        let before = error_mode();
        assert_eq!(before & SEM_FAILCRITICALERRORS, 0);

        let quiet = QuietErrors::new();
        assert_ne!(error_mode() & SEM_FAILCRITICALERRORS, 0);
        drop(quiet);

        assert_eq!(error_mode(), before);
    }

    #[test]
    fn a_slow_answer_does_not_hold_up_the_others() {
        let started = Instant::now();
        let answers = answered_in_time(
            vec![0, 60_000, 1],
            Duration::from_millis(500),
            |milliseconds| {
                thread::sleep(Duration::from_millis(milliseconds));
                milliseconds
            },
        );

        assert_eq!(answers, [0, 1]);
        assert!(started.elapsed() < Duration::from_secs(10));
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
    }
}
