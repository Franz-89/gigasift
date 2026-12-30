//! Windows services for the scan worker.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicU64, Ordering};

use unhoard_app::display::printable;
use unhoard_app::host::{
    Host, HostError, LocalDateTime, OpenedScan, ScanSignals, ScanTarget, SkippedVolume, VolumeInfo,
    VolumeKey, VolumeKind, VolumeListing, VolumeSkipReason,
};
use unhoard_core::scan::{Progress, ScanError};
use windows_sys::Win32::Foundation::{
    ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_BAD_UNIT, ERROR_DEV_NOT_EXIST,
    ERROR_DEVICE_NOT_CONNECTED, ERROR_DEVICE_REMOVED, ERROR_DEVICE_UNREACHABLE, ERROR_FILE_INVALID,
    ERROR_INVALID_DRIVE, ERROR_INVALID_HANDLE, ERROR_INVALID_NAME, ERROR_MEDIA_CHANGED,
    ERROR_NETNAME_DELETED, ERROR_NO_MEDIA_IN_DRIVE, ERROR_NO_SUCH_DEVICE, ERROR_NOT_CONNECTED,
    ERROR_NOT_READY, ERROR_UNRECOGNIZED_VOLUME, ERROR_WRONG_DISK,
};
use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;

use crate::act::places::system::{names_volume, same_name};
use crate::display::{disk, joined, local_date};
use crate::locate::loses_a_name;
use crate::scanner::Target;
use crate::store::{Opened, Store, open_unsaved};
use crate::volume::{self, DriveKind, SkipReason, Volume, VolumeSurvey};
use crate::walk::{absolute, os_name};

struct Choice {
    volume: Volume,
    mount: Option<OsString>,
}

/// Windows volume choices and the store for their scans.
pub struct WinHost {
    store: Option<Store>,
    choices: HashMap<VolumeKey, Choice>,
    #[cfg(feature = "test-hooks")]
    test: Option<TestIo>,
}

impl WinHost {
    pub fn new() -> Self {
        Self::with_store(Store::for_user())
    }

    pub fn with_store(store: Option<Store>) -> Self {
        Self {
            store,
            choices: HashMap::new(),
            #[cfg(feature = "test-hooks")]
            test: None,
        }
    }

    fn survey(&self) -> VolumeSurvey {
        #[cfg(feature = "test-hooks")]
        if let Some(test) = &self.test {
            return (test.survey)();
        }
        volume::survey_volumes()
    }

    fn mount_id(&self, volume: &Volume) -> Option<OsString> {
        let root = Path::new(&volume.root);
        if let Some(Component::Prefix(prefix)) = root.components().next()
            && matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
        {
            return Some(root.as_os_str().to_owned());
        }
        #[cfg(feature = "test-hooks")]
        if let Some(test) = &self.test {
            return (test.mount_id)(volume);
        }
        volume::volume_name(root)
            .ok()
            .map(OsString::from)
            .or_else(|| mapped_device(&volume.root))
    }

    fn volume_at(&self, root: &Path) -> Result<Volume, HostError> {
        #[cfg(feature = "test-hooks")]
        if let Some(test) = &self.test {
            return (test.volume_at)(root).map_err(scan_error);
        }
        volume::volume_of(root).map_err(scan_error)
    }

    fn used_space(&self, volume: &Volume) -> u64 {
        #[cfg(feature = "test-hooks")]
        if let Some(test) = &self.test {
            return (test.used_space)(volume);
        }
        volume::used_space(volume)
    }

    fn chosen_volume(&self, key: VolumeKey) -> Result<(Volume, Option<&OsStr>), HostError> {
        let choice = self.choices.get(&key).ok_or(HostError::NotFound)?;
        let root = Path::new(&choice.volume.root);
        let current = self.volume_at(root)?;
        if !same_name(root.as_os_str(), Path::new(&current.root).as_os_str()) {
            // A mount that was in a folder can now be an ordinary folder.
            return Err(HostError::NotFound);
        }
        if current.volume_id != choice.volume.volume_id
            || current.kind != choice.volume.kind
            || current.file_system != choice.volume.file_system
            || self.mount_id(&current) != choice.mount
            || (current.volume_id == 0 && choice.mount.is_none())
        {
            return Err(HostError::VolumeChanged);
        }
        Ok((current, choice.mount.as_deref()))
    }

    fn open(
        &self,
        target: &Target,
        progress: &Progress,
        fallback: impl Fn(&ScanError) + Send + Sync + 'static,
    ) -> Result<Opened, ScanError> {
        #[cfg(feature = "test-hooks")]
        if let Some(test) = &self.test {
            return (test.open)(target, self.store.as_ref(), progress, Box::new(fallback));
        }
        open_unsaved(target, self.store.as_ref(), false, progress, fallback)
    }

    fn open_target(
        &self,
        choice: &ScanTarget,
        progress: &Progress,
        fallback: impl Fn(&ScanError) + Send + Sync + 'static,
    ) -> Result<OpenedScan, HostError> {
        let target = match choice {
            ScanTarget::Volume { key } => Target::Volume(self.chosen_volume(*key)?.0),
            ScanTarget::Folder { path } => Target::Folder(folder_path(path)?),
        };
        check_cancelled(progress)?;
        let opened = self.open(&target, progress, fallback).map_err(scan_error)?;
        check_cancelled(progress)?;

        let used_bytes = if let ScanTarget::Volume { key } = choice {
            let (volume, mount) = self.chosen_volume(*key)?;
            if !serials_match(volume.volume_id, opened.outcome.meta.volume_id) {
                return Err(HostError::VolumeChanged);
            }
            let substituted = mount.is_some_and(|id| id.as_encoded_bytes().starts_with(br"\??\"));
            (!substituted).then(|| self.used_space(&volume))
        } else {
            None
        };
        Ok(OpenedScan {
            outcome: opened.outcome,
            full_scan_reason: opened.full_scan_reason,
            used_bytes,
            save_due: opened.save_due,
        })
    }
}

impl Default for WinHost {
    fn default() -> Self {
        Self::new()
    }
}

impl Host for WinHost {
    fn volumes(&mut self) -> VolumeListing {
        self.choices.clear();
        let survey = self.survey();
        let volumes = survey
            .volumes
            .into_iter()
            .map(|volume| {
                let info = volume_info(&volume);
                let mount = self.mount_id(&volume);
                self.choices.insert(info.key, Choice { volume, mount });
                info
            })
            .collect();
        let skipped = survey
            .skipped
            .into_iter()
            .map(|volume| SkippedVolume {
                root: shown_root(&volume.root),
                reason: match volume.reason {
                    SkipReason::Locked => VolumeSkipReason::Locked,
                    SkipReason::NotResponding => VolumeSkipReason::NotResponding,
                    SkipReason::Unreadable => VolumeSkipReason::Unreadable,
                },
            })
            .collect();
        VolumeListing { volumes, skipped }
    }

    fn is_elevated(&self) -> bool {
        volume::is_elevated()
    }

    fn open_scan(
        &mut self,
        target: &ScanTarget,
        signals: ScanSignals,
    ) -> Result<OpenedScan, HostError> {
        let ScanSignals { progress, fallback } = signals;
        check_cancelled(&progress)?;
        let result = self.open_target(target, &progress, move |error| {
            let _ = fallback.send(scan_error_ref(error));
        });
        check_cancelled(&progress)?;
        result
    }

    fn save_scan(&mut self, scan: &OpenedScan) -> Result<(), HostError> {
        if scan.save_due
            && let Some(store) = &self.store
        {
            store
                .save(&scan.outcome.tree, &scan.outcome.meta)
                .map_err(|error| HostError::SaveFailed(printable(&error.to_string())))?;
        }
        Ok(())
    }

    fn display_path(&self, parts: &[Vec<u8>]) -> String {
        printable(&joined(parts))
    }

    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime> {
        local_date(unix_seconds)
    }
}

fn volume_info(volume: &Volume) -> VolumeInfo {
    static NEXT_KEY: AtomicU64 = AtomicU64::new(0);
    let token = NEXT_KEY
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |key| {
            key.checked_add(1)
        })
        .expect("volume keys exhausted");
    VolumeInfo {
        key: VolumeKey::new(token),
        root: shown_root(&volume.root),
        label: printable(&volume.label),
        file_system: printable(&volume.file_system),
        kind: match volume.kind {
            DriveKind::Fixed => VolumeKind::Fixed,
            DriveKind::Removable => VolumeKind::Removable,
            DriveKind::Network => VolumeKind::Network,
            DriveKind::Other => VolumeKind::Other,
        },
        total: volume.total,
        free: volume.free,
    }
}

fn shown_root(root: &str) -> String {
    printable(&disk(Path::new(root)))
}

/// Whether two serial numbers can be of the same volume. Zero is unknown, and Windows gives the
/// low 32 bits alone where it cannot give all 64.
fn serials_match(first: u64, second: u64) -> bool {
    first == 0
        || second == 0
        || first == second
        || (first.min(second) <= u64::from(u32::MAX) && first as u32 == second as u32)
}

/// A mapped share has no volume name. Its device target changes when it is remapped.
fn mapped_device(root: &str) -> Option<OsString> {
    let [letter, b':', b'\\'] = root.as_bytes() else {
        return None;
    };
    let drive = [u16::from(*letter), u16::from(b':'), 0];
    let mut target = vec![0; 32 * 1024];
    // SAFETY: the drive name is terminated and the output buffer is writable.
    let read = unsafe { QueryDosDeviceW(drive.as_ptr(), target.as_mut_ptr(), target.len() as u32) };
    let first = target[..read as usize].split(|unit| *unit == 0).next()?;
    (!first.is_empty()).then(|| OsString::from_wide(first))
}

fn folder_path(bytes: &[u8]) -> Result<PathBuf, HostError> {
    let name = os_name(bytes);
    // The decoder takes trusted names. A round trip checks external bytes.
    if name.as_encoded_bytes() != bytes || bytes.contains(&0) {
        return Err(HostError::InvalidPath);
    }
    let path = Path::new(&name);
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Err(HostError::InvalidPath);
    };
    let rooted = match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => components.next() == Some(Component::RootDir),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            !server.is_empty() && !share.is_empty()
        }
        Prefix::Verbatim(name) => {
            names_volume(name) && components.next() == Some(Component::RootDir)
        }
        Prefix::DeviceNS(_) => false,
    };
    if !rooted || loses_a_name(path) {
        return Err(HostError::InvalidPath);
    }
    absolute(path).map_err(|_| HostError::InvalidPath)
}

fn check_cancelled(progress: &Progress) -> Result<(), HostError> {
    if progress.is_cancelled() {
        Err(HostError::Cancelled)
    } else {
        Ok(())
    }
}

fn io_error(error: &io::Error) -> HostError {
    const GONE: &[u32] = &[
        ERROR_BAD_NET_NAME,
        ERROR_BAD_NETPATH,
        ERROR_BAD_UNIT,
        ERROR_DEV_NOT_EXIST,
        ERROR_DEVICE_NOT_CONNECTED,
        ERROR_DEVICE_REMOVED,
        ERROR_DEVICE_UNREACHABLE,
        ERROR_FILE_INVALID,
        ERROR_INVALID_DRIVE,
        ERROR_INVALID_HANDLE,
        ERROR_INVALID_NAME,
        ERROR_NETNAME_DELETED,
        ERROR_NO_MEDIA_IN_DRIVE,
        ERROR_NO_SUCH_DEVICE,
        ERROR_NOT_CONNECTED,
        ERROR_NOT_READY,
        ERROR_UNRECOGNIZED_VOLUME,
    ];
    let code = error.raw_os_error().map(|code| code as u32);
    if matches!(code, Some(ERROR_MEDIA_CHANGED | ERROR_WRONG_DISK)) {
        HostError::VolumeChanged
    } else if error.kind() == io::ErrorKind::NotFound
        || code.is_some_and(|code| GONE.contains(&code))
    {
        HostError::NotFound
    } else {
        HostError::ReadFailed(printable(&error.to_string()))
    }
}

fn scan_error_ref(error: &ScanError) -> HostError {
    match error {
        ScanError::NotFound => HostError::NotFound,
        ScanError::AccessDenied => HostError::AccessDenied,
        ScanError::Cancelled => HostError::Cancelled,
        ScanError::Unsupported(detail) => HostError::Unsupported(printable(detail)),
        ScanError::Io(error) => io_error(error),
    }
}

fn scan_error(error: ScanError) -> HostError {
    scan_error_ref(&error)
}

#[cfg(feature = "test-hooks")]
type Fallback = Box<dyn Fn(&ScanError) + Send + Sync>;
#[cfg(feature = "test-hooks")]
type Open =
    dyn Fn(&Target, Option<&Store>, &Progress, Fallback) -> Result<Opened, ScanError> + Send;
#[cfg(feature = "test-hooks")]
type MountId = dyn Fn(&Volume) -> Option<OsString> + Send;
#[cfg(feature = "test-hooks")]
type VolumeAt = dyn Fn(&Path) -> Result<Volume, ScanError> + Send;

#[cfg(feature = "test-hooks")]
struct TestIo {
    survey: Box<dyn Fn() -> VolumeSurvey + Send>,
    mount_id: Box<MountId>,
    volume_at: Box<VolumeAt>,
    used_space: Box<dyn Fn(&Volume) -> u64 + Send>,
    open: Box<Open>,
}

#[cfg(feature = "test-hooks")]
impl WinHost {
    #[doc(hidden)]
    pub fn with_test_io(
        store: Option<Store>,
        survey: impl Fn() -> VolumeSurvey + Send + 'static,
        mount_id: impl Fn(&Volume) -> Option<OsString> + Send + 'static,
        volume_at: impl Fn(&Path) -> Result<Volume, ScanError> + Send + 'static,
        used_space: impl Fn(&Volume) -> u64 + Send + 'static,
        open: impl Fn(&Target, Option<&Store>, &Progress, Fallback) -> Result<Opened, ScanError>
        + Send
        + 'static,
    ) -> Self {
        let mut host = Self::with_store(store);
        host.test = Some(TestIo {
            survey: Box::new(survey),
            mount_id: Box::new(mount_id),
            volume_at: Box::new(volume_at),
            used_space: Box::new(used_space),
            open: Box::new(open),
        });
        host
    }
}
