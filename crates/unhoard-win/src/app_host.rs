//! Windows services for the scan worker.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use unhoard_actions::{History, Irrevocable, Place, Request, read_journal};
use unhoard_app::change_journal::{ChangeJournal, Enlargement, JournalError, VolumeJournal};
use unhoard_app::display::printable;
use unhoard_app::duplicates::{Finder, Previewer};
use unhoard_app::host::{
    Host, HostError, LocalDateTime, OpenedScan, SaveHistory, ScanSignals, ScanTarget,
    SkippedVolume, VolumeInfo, VolumeKey, VolumeKind, VolumeListing, VolumeSkipReason,
};
use unhoard_app::programs::Programs;
use unhoard_app::removal::{
    FollowUp, FollowUpDetails, RemovalConsent, RemovalError, RemovalMode, RemovalResult,
    ReviewDetails, run_follow_up, run_window_removal,
};
use unhoard_app::settings::{NoStore, SettingsStore};
use unhoard_app::shrink::Shrinker;
use unhoard_app::suggest::Suggester;
use unhoard_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_dupes::Group;
use windows_sys::Win32::Foundation::{
    ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_BAD_UNIT, ERROR_DEV_NOT_EXIST,
    ERROR_DEVICE_NOT_CONNECTED, ERROR_DEVICE_REMOVED, ERROR_DEVICE_UNREACHABLE, ERROR_FILE_INVALID,
    ERROR_INVALID_DRIVE, ERROR_INVALID_HANDLE, ERROR_INVALID_NAME, ERROR_MEDIA_CHANGED,
    ERROR_NETNAME_DELETED, ERROR_NO_MEDIA_IN_DRIVE, ERROR_NO_SUCH_DEVICE, ERROR_NOT_CONNECTED,
    ERROR_NOT_READY, ERROR_UNRECOGNIZED_VOLUME, ERROR_WRONG_DISK,
};
use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;

use crate::act::places::system::{names_volume, same_name};
use crate::act::preview::WinPreviewer;
use crate::act::{
    ChangedRoot, Operated, Receipt, WinPlatform, journal_path, places::protected_places,
};
use crate::app_actions::WindowsActions;
use crate::app_duplicates::WinFinder;
use crate::app_shrink::WinShrinker;
use crate::app_suggest::{ScannedRoot, WinSuggester};
use crate::display::{disk, joined, local_date};
use crate::fingerprints::Fingerprints;
use crate::locate::loses_a_name;
use crate::ntfs::journal_size::{change_journal, enlarge_change_journal};
use crate::programs::WinPrograms;
use crate::scanner::{NtfsScanner, Target};
use crate::settings::SettingsFile;
use crate::store::{
    Opened, Store, can_save, open_unsaved_with_history, refresh_loaded, save_after_refresh,
    scan_replacing,
};
use crate::volume::{self, DriveKind, SkipReason, Volume, VolumeSurvey};
use crate::walk::{absolute, os_name};

struct Choice {
    volume: Volume,
    mount: Option<OsString>,
}

impl Choice {
    fn matches_volume_info(&self, volume: &Volume) -> bool {
        volume.volume_id == self.volume.volume_id
            && volume.kind == self.volume.kind
            && volume.file_system == self.volume.file_system
    }
}

/// Windows volume choices and the store for their scans.
pub struct WinHost {
    store: Option<Store>,
    /// What earlier searches for duplicates read, also those of the command line.
    fingerprints: Option<Fingerprints>,
    settings: Option<SettingsFile>,
    choices: HashMap<VolumeKey, Choice>,
    scanned_root: Option<ScannedRoot>,
    last_operation: Option<Operated<Receipt>>,
    #[cfg(feature = "test-hooks")]
    test: Option<TestIo>,
}

impl WinHost {
    pub fn new() -> Self {
        Self {
            fingerprints: Fingerprints::for_user(),
            settings: SettingsFile::for_user(),
            ..Self::with_store(Store::for_user())
        }
    }

    pub fn with_store(store: Option<Store>) -> Self {
        Self {
            store,
            fingerprints: None,
            settings: None,
            choices: HashMap::new(),
            scanned_root: None,
            last_operation: None,
            #[cfg(feature = "test-hooks")]
            test: None,
        }
    }

    /// Keeps there what the searches for duplicates read.
    pub fn keeping_fingerprints(mut self, fingerprints: Fingerprints) -> Self {
        self.fingerprints = Some(fingerprints);
        self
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
        if !choice.matches_volume_info(&current)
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
        store: Option<&Store>,
        progress: &Progress,
        fallback: impl Fn(&ScanError) + Send + Sync + 'static,
    ) -> Result<(Opened, SaveHistory), ScanError> {
        #[cfg(feature = "test-hooks")]
        if let Some(test) = &self.test {
            let opened = (test.open)(target, store, progress, Box::new(fallback))?;
            let history = SaveHistory {
                saved_at: opened
                    .full_scan_reason
                    .is_none()
                    .then_some(opened.outcome.meta.taken_at),
                ..SaveHistory::default()
            };
            return Ok((opened, history));
        }
        open_unsaved_with_history(target, store, false, progress, fallback)
    }

    fn checked_scan(
        &self,
        choice: &ScanTarget,
        progress: &Progress,
        previous_serial: Option<u64>,
        run: impl FnOnce(&Target) -> Result<(Opened, SaveHistory), HostError>,
    ) -> Result<(OpenedScan, Option<ScannedRoot>), HostError> {
        check_cancelled(progress)?;
        let result = (|| {
            let target = match choice {
                ScanTarget::Volume { key } => {
                    let (volume, _) = self.chosen_volume(*key)?;
                    if previous_serial.is_some_and(|id| !serials_match(volume.volume_id, id)) {
                        return Err(HostError::VolumeChanged);
                    }
                    Target::Volume(volume)
                }
                ScanTarget::Folder { path } => Target::Folder(folder_path(path)?),
            };
            check_cancelled(progress)?;
            #[cfg(feature = "test-hooks")]
            let mark = if self.test.is_some() {
                None
            } else {
                WinPlatform::read_root_mark(target.root()).ok()
            };
            #[cfg(not(feature = "test-hooks"))]
            let mark = WinPlatform::read_root_mark(target.root()).ok();
            let (opened, save_history) = run(&target)?;
            let scanned = mark.map(|mark| ScannedRoot {
                tree: opened.outcome.tree.number(),
                mark,
                path: target.root().to_owned(),
            });
            check_cancelled(progress)?;

            let used_bytes = if let ScanTarget::Volume { key } = choice {
                let (volume, mount) = self.chosen_volume(*key)?;
                let serial = opened.outcome.meta.volume_id;
                if !serials_match(volume.volume_id, serial)
                    || previous_serial.is_some_and(|id| !serials_match(id, serial))
                {
                    return Err(HostError::VolumeChanged);
                }
                let substituted =
                    mount.is_some_and(|id| id.as_encoded_bytes().starts_with(br"\??\"));
                (!substituted).then(|| self.used_space(&volume))
            } else {
                None
            };
            Ok((
                OpenedScan {
                    target: choice.clone(),
                    outcome: Some(opened.outcome),
                    full_scan_reason: opened.full_scan_reason,
                    used_bytes,
                    save_due: matches!(choice, ScanTarget::Volume { .. }) && opened.save_due,
                    save_history,
                },
                scanned,
            ))
        })();
        check_cancelled(progress)?;
        result
    }
}

impl Default for WinHost {
    fn default() -> Self {
        Self::new()
    }
}

/// What was scanned, checked to be still there, and what is protected on it now.
struct Source<'s> {
    outcome: &'s ScanOutcome,
    platform: WinPlatform,
    places: Vec<Place>,
}

impl WinHost {
    fn source<'s>(&self, scan: &'s OpenedScan) -> Result<Source<'s>, RemovalError> {
        let outcome = scan.outcome.as_ref().ok_or(RemovalError::Unavailable)?;
        let target = match &scan.target {
            ScanTarget::Volume { key } => {
                let (volume, _) = self
                    .chosen_volume(*key)
                    .map_err(|_| RemovalError::SourceChanged)?;
                Target::Volume(volume)
            }
            ScanTarget::Folder { path } => {
                Target::Folder(folder_path(path).map_err(|_| RemovalError::SourceChanged)?)
            }
        };
        let root = target.root();
        let platform = WindowsActions::platform(root, outcome).map_err(|error| {
            if error.get_ref().is_some_and(|e| e.is::<ChangedRoot>())
                || error.kind() == io::ErrorKind::NotFound
            {
                RemovalError::SourceChanged
            } else {
                RemovalError::Unavailable
            }
        })?;
        let known = self.scanned_root.as_ref().is_some_and(|scanned| {
            scanned.tree == outcome.tree.number() && scanned.mark == platform.root_mark()
        });
        if !known {
            return Err(RemovalError::SourceChanged);
        }
        let places =
            protected_places(&outcome.tree, root).map_err(|_| RemovalError::Unavailable)?;
        Ok(Source {
            outcome,
            platform,
            places: places.places,
        })
    }
}

/// Some drives let anyone read their change journal, but not change it.
fn allowed() -> Result<(), JournalError> {
    if volume::is_elevated() {
        Ok(())
    } else {
        Err(JournalError::Denied)
    }
}

impl Host for WinHost {
    fn volumes(&mut self) -> VolumeListing {
        let mut previous = std::mem::take(&mut self.choices);
        let survey = self.survey();
        let volumes = survey
            .volumes
            .into_iter()
            .map(|volume| {
                let mount = self.mount_id(&volume);
                let key = previous
                    .iter()
                    .find(|(_, choice)| {
                        choice.matches_volume_info(&volume)
                            && mount == choice.mount
                            && same_name(OsStr::new(&volume.root), OsStr::new(&choice.volume.root))
                    })
                    .map(|(&key, _)| key)
                    .unwrap_or_else(new_volume_key);
                previous.remove(&key);
                let info = volume_info(&volume, key);
                self.choices.insert(key, Choice { volume, mount });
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
        self.last_operation = None;
        let ScanSignals { progress, fallback } = signals;
        let (scan, root) = self.checked_scan(target, &progress, None, |target| {
            self.open(target, self.store.as_ref(), &progress, move |error| {
                let _ = fallback.send(scan_error_ref(error));
            })
            .map_err(scan_error)
        })?;
        self.scanned_root = root;
        Ok(scan)
    }

    fn refresh_scan(
        &mut self,
        target: &ScanTarget,
        scan: &mut OpenedScan,
        signals: ScanSignals,
    ) -> Result<(), HostError> {
        let ScanSignals { progress, fallback } = signals;
        check_cancelled(&progress)?;
        if target != &scan.target {
            return Err(match target {
                ScanTarget::Volume { .. } => HostError::VolumeChanged,
                ScanTarget::Folder { .. } => HostError::InvalidPath,
            });
        }
        let previous_serial = scan.outcome.as_ref().map(|outcome| outcome.meta.volume_id);
        let result = self.checked_scan(target, &progress, previous_serial, |target| {
            let tell = move |error: &ScanError| {
                let _ = fallback.send(scan_error_ref(error));
            };
            if let Target::Volume(volume) = target
                && scan.outcome.as_ref().is_some_and(|outcome| {
                    outcome.method == Method::FileIndex && !outcome.meta.cursor.is_empty()
                })
            {
                #[cfg(feature = "test-hooks")]
                if let Some(index) = self.test.as_ref().and_then(|test| test.index.as_deref()) {
                    return refresh_index(index, scan, &progress);
                }
                let index = NtfsScanner::new(volume).on_fallback(tell);
                return refresh_index(&index, scan, &progress);
            }
            let (opened, _) = self
                .open(target, None, &progress, tell)
                .map_err(scan_error)?;
            Ok((opened, SaveHistory::default()))
        });
        match result {
            Ok((refreshed, root)) => {
                self.scanned_root = root;
                *scan = refreshed;
                Ok(())
            }
            Err(error) => {
                if scan.outcome.is_none() {
                    scan.save_due = false;
                    scan.save_history = SaveHistory::default();
                    scan.used_bytes = None;
                }
                Err(error)
            }
        }
    }

    fn save_scan(&mut self, scan: &mut OpenedScan) -> Result<(), HostError> {
        if scan.save_due
            && matches!(scan.target, ScanTarget::Volume { .. })
            && let Some(store) = &self.store
            && let Some(outcome) = &scan.outcome
        {
            store
                .save(&outcome.tree, &outcome.meta)
                .map_err(|error| HostError::SaveFailed(printable(&error.to_string())))?;
            scan.save_due = false;
            scan.save_history = SaveHistory {
                saved_at: Some(outcome.meta.taken_at),
                ..SaveHistory::default()
            };
        }
        Ok(())
    }

    fn remove(
        &mut self,
        scan: &mut OpenedScan,
        requests: &[Request],
        kept_copies: &[Group],
        mode: RemovalMode,
        progress: Arc<Progress>,
        review: &mut dyn FnMut(&ReviewDetails<'_, '_>) -> Option<RemovalConsent>,
    ) -> Result<Option<RemovalResult>, RemovalError> {
        self.last_operation = None;
        let source = self.source(scan)?;
        run_window_removal(
            &WindowsActions,
            &source.platform,
            source.outcome,
            &source.places,
            requests,
            kept_copies,
            mode,
            &progress,
            review,
            &mut self.last_operation,
        )
    }

    fn follow_up(
        &mut self,
        scan: &OpenedScan,
        follow_up: FollowUp,
        report: &mut RemovalResult,
        progress: Arc<Progress>,
        review: &mut dyn FnMut(&FollowUpDetails) -> Option<Irrevocable>,
    ) -> Result<bool, RemovalError> {
        let source = self.source(scan)?;
        run_follow_up(
            &WindowsActions,
            &source.platform,
            source.outcome,
            &source.places,
            follow_up,
            report,
            &progress,
            review,
            &mut self.last_operation,
        )
    }

    fn suggester(&self) -> Box<dyn Suggester> {
        Box::new(WinSuggester(self.scanned_root.clone()))
    }

    /// Asked again when the work begins, with the disk itself.
    fn shrinker(&self, scan: &OpenedScan) -> Option<Box<dyn Shrinker>> {
        let volume = match &scan.target {
            ScanTarget::Volume { key } => self.choices.get(key)?.volume.clone(),
            ScanTarget::Folder { path } => self.volume_at(&folder_path(path).ok()?).ok()?,
        };
        let can = volume.file_system == "NTFS" && volume.kind != DriveKind::Network;
        can.then(|| Box::new(WinShrinker(self.scanned_root.clone())) as _)
    }

    fn programs(&self) -> Box<dyn Programs> {
        Box::new(WinPrograms::default())
    }

    fn previewer(&self) -> Box<dyn Previewer> {
        Box::new(WinPreviewer)
    }

    fn finder(&self) -> Box<dyn Finder> {
        Box::new(WinFinder {
            root: self.scanned_root.clone(),
            saved: self.fingerprints.clone(),
        })
    }

    fn settings_store(&mut self) -> Box<dyn SettingsStore> {
        match self.settings.take() {
            Some(file) => Box::new(file),
            None => Box::new(NoStore),
        }
    }

    fn change_journals(&mut self) -> Vec<VolumeJournal> {
        let mut journals: Vec<_> = self
            .choices
            .iter()
            .filter(|(_, choice)| choice.volume.file_system == "NTFS")
            .filter(|(_, choice)| choice.volume.kind != DriveKind::Network)
            .map(|(&key, choice)| {
                let now = self.chosen_volume(key);
                VolumeJournal {
                    volume: key,
                    root: shown_root(&choice.volume.root),
                    free: now.as_ref().map_or(0, |(volume, _)| volume.free),
                    journal: now
                        .map_err(|_| JournalError::Changed)
                        .and_then(|found| allowed().map(|()| found))
                        .and_then(|(volume, _)| change_journal(&volume.root)),
                }
            })
            .collect();
        journals.sort_by(|a, b| a.root.cmp(&b.root));
        journals
    }

    fn enlarge_journal(&mut self, asked: &Enlargement) -> Result<ChangeJournal, JournalError> {
        allowed()?;
        let (volume, _) = self
            .chosen_volume(asked.volume())
            .map_err(|_| JournalError::Changed)?;
        enlarge_change_journal(&volume.root, asked, volume.free)
    }

    fn action_history(&self) -> Result<History, HostError> {
        let path = journal_path().ok_or(HostError::NotFound)?;
        read_journal(&path).map_err(|error| HostError::ReadFailed(error.to_string()))
    }

    fn close_removal_result(&mut self) {
        self.last_operation = None;
    }

    fn display_path(&self, parts: &[Vec<u8>]) -> String {
        printable(&joined(parts))
    }

    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime> {
        local_date(unix_seconds)
    }
}

/// With an index scanner that gathers before committing, errors leave the tree untouched.
fn refresh_index(
    scanner: &dyn Scanner,
    scan: &mut OpenedScan,
    progress: &Progress,
) -> Result<(Opened, SaveHistory), HostError> {
    let mut opened = Opened {
        outcome: scan.outcome.take().expect("an index scan is open"),
        full_scan_reason: scan.full_scan_reason,
        seconds: Default::default(),
        save_due: scan.save_due,
        save_error: None,
    };
    let mut history = scan.save_history;
    match refresh_loaded(scanner, &mut opened, progress) {
        Ok(Refresh::Updated { changed }) => {
            scan.full_scan_reason = None;
            let due =
                save_after_refresh(&mut history, &opened.outcome.tree, changed, scan.save_due);
            opened.save_due = due && can_save(&opened.outcome);
            Ok((opened, history))
        }
        Ok(Refresh::FullScanNeeded(FullScanReason::VolumeChanged)) => {
            scan.outcome = Some(opened.outcome);
            Err(HostError::VolumeChanged)
        }
        Ok(Refresh::FullScanNeeded(reason)) => {
            scan.full_scan_reason = Some(reason);
            let replacement =
                scan_replacing(opened, scanner, reason, progress).map_err(scan_error)?;
            Ok((replacement, SaveHistory::default()))
        }
        Err(error) => {
            scan.outcome = Some(opened.outcome);
            Err(scan_error(error))
        }
    }
}

fn new_volume_key() -> VolumeKey {
    static NEXT_KEY: AtomicU64 = AtomicU64::new(0);
    let token = NEXT_KEY
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |key| {
            key.checked_add(1)
        })
        .expect("volume keys exhausted");
    VolumeKey::new(token)
}

fn volume_info(volume: &Volume, key: VolumeKey) -> VolumeInfo {
    VolumeInfo {
        key,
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
    index: Option<Box<dyn Scanner + Send>>,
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
            index: None,
        });
        host
    }

    /// Supplies a test index that, like the real one, leaves the tree untouched on error.
    #[doc(hidden)]
    pub fn with_test_index(mut self, index: impl Scanner + Send + 'static) -> Self {
        self.test.as_mut().expect("test I/O is configured").index = Some(Box::new(index));
        self
    }
}
