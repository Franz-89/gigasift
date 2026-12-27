//! Keeps the scan of a volume between runs, so that the next one reads only what changed.
//!
//! A saved scan holds the name of every file, and its reader may run elevated while any program
//! of the user can write it: it is kept private, and nothing in it is taken on trust.

mod private;

use std::fs;
use std::io::{self, Read};
use std::mem;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use unhoard_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_core::snapshot::{self, SnapshotMeta};
use unhoard_core::tree::Tree;
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::scanner::{NtfsScanner, Target, choose_scanner_telling, method_for};
use crate::volume::{Volume, is_elevated};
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
/// How long to wait for a file that another program holds for a moment: an instance replacing
/// it, or a scanner for viruses reading what was just written.
const PATIENCE: Duration = Duration::from_secs(2);
const PAUSE: Duration = Duration::from_millis(20);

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
        let reason = |error: io::Error| match error.kind() {
            io::ErrorKind::NotFound => FullScanReason::NoSnapshot,
            _ => unusable,
        };
        let user = private::current_user().map_err(reason)?;
        let folder = private::open_folder(&self.dir, &user, false).map_err(reason)?;
        let path = folder.path.join(file_name(volume_id));
        let file = private::open_file(&path, &user).map_err(reason)?;
        let length = file.metadata().map_err(|_| unusable)?.len();
        if length > largest.min(available_memory() / MEMORY_PER_BYTE) {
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
        let user = private::current_user()?;
        let folder = private::open_folder(&self.dir, &user, true)?;
        let dir = &folder.path;
        remove_leftovers(dir);

        let name = file_name(meta.volume_id);
        let target = dir.join(&name);
        // Nothing that is not ours is replaced.
        match patiently(|| private::open_file(&target, &user)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{name}.{}-{nanos}-{count}.tmp", process::id()));
        let file = private::create_file(&path, &user)?;
        let provisional = Provisional(path);
        // Declared after the guard: it must be closed before the file can be removed.
        let mut file = file;
        snapshot::save(tree, meta, &mut file)?;
        file.sync_all()?;
        drop(file);
        patiently(|| fs::rename(&provisional.0, &target))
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
    let mut opened = open_unsaved(target, store, force_full, progress, |_| ())?;
    if let Some(store) = store {
        opened.save(store);
    }
    Ok(opened)
}

/// [`open`] up to the save, for a caller that shows the result first. `on_fallback` is told
/// why an index cannot be used before the folders are scanned instead.
pub fn open_unsaved(
    target: &Target,
    store: Option<&Store>,
    force_full: bool,
    progress: &Progress,
    on_fallback: impl Fn(&ScanError) + Send + Sync + 'static,
) -> Result<Opened, ScanError> {
    match target {
        Target::Volume(volume) if method_for(target, is_elevated()) == Method::FileIndex => {
            let scanner = NtfsScanner::new(volume).on_fallback(on_fallback);
            reopen(volume, &scanner, store, force_full, progress)
        }
        // Nothing else can be refreshed, so there is nothing to look for.
        _ => {
            let reason = if force_full {
                FullScanReason::Requested
            } else {
                FullScanReason::NotSupported
            };
            let scanner = choose_scanner_telling(target, on_fallback);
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
    // The folder ids of a folder scan are invented, and without a place in the journal
    // there is nothing to resume from: neither could be refreshed.
    let save_due = outcome.method == Method::FileIndex
        && outcome.meta.volume_id != 0
        && !outcome.meta.cursor.is_empty();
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
            private::is_plain_file(&metadata)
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

/// Tries again for a while what fails because the file is in use.
fn patiently<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match attempt() {
            Err(error)
                if Instant::now() < deadline
                    && (error.kind() == io::ErrorKind::PermissionDenied
                        || error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)) =>
            {
                thread::sleep(PAUSE);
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
