//! Keeps the scan of a volume between runs, so that the next one reads only what changed.
//!
//! A saved scan holds the name of every file, and its reader may run elevated while any program
//! of the user can write it: it is kept private, and nothing in it is taken on trust.

mod private;
#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::mem;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gigasift_app::host::SaveHistory;
use gigasift_core::scan::{
    FullScanReason, Method, PreparedRefresh, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use gigasift_core::snapshot::{self, SnapshotMeta};
use gigasift_core::tree::{NodeId, Tree};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::scanner::{NtfsScanner, Target, choose_scanner_telling, method_for};
use crate::volume::{Volume, is_elevated};
use crate::walk::unix_now;

pub(crate) use private::{current_user, sid_text};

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
/// The record of the root folder of an NTFS volume, in the lower bits of its file id.
const ROOT_RECORD: u64 = 5;
const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
/// The longest name NTFS holds, in UTF-16 units.
const LONGEST_NAME: usize = 255;
/// The longest path Windows takes, which the folder a volume is mounted on may be.
const LONGEST_PATH: usize = 32_767;
/// How long to wait for a file that another program holds for a moment: an instance replacing
/// it, or a scanner for viruses reading what was just written.
const PATIENCE: Duration = Duration::from_secs(2);
const PAUSE: Duration = Duration::from_millis(20);

/// Where saved scans are, one file for each volume.
pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    /// `%LOCALAPPDATA%\Gigasift\scans`; `None` if Windows does not say where that is.
    pub fn for_user() -> Option<Self> {
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        local.is_absolute().then(|| Self {
            dir: local.join("Gigasift").join("scans"),
        })
    }

    pub fn load(&self, volume_id: u64) -> Loaded {
        self.find(volume_id, u64::MAX)?.read()
    }

    /// The saved scan of a volume, if it takes `largest` bytes at most.
    fn find(&self, volume_id: u64, largest: u64) -> Result<Saved, FullScanReason> {
        let unusable = FullScanReason::SnapshotUnusable;
        let reason = |error: io::Error| match error.kind() {
            io::ErrorKind::NotFound => FullScanReason::NoSnapshot,
            _ => unusable,
        };
        let file = open_private(&self.dir, &file_name(volume_id)).map_err(reason)?;
        let length = file.metadata().map_err(|_| unusable)?.len();
        if length > largest.min(available_memory() / MEMORY_PER_BYTE) {
            return Err(unusable);
        }
        Ok(Saved {
            volume_id,
            file,
            length,
        })
    }

    /// Replaces the saved scan of a volume in one step: if this fails the old one is intact.
    pub fn save(&self, tree: &Tree, meta: &SnapshotMeta) -> io::Result<()> {
        replace_private(&self.dir, &file_name(meta.volume_id), |file| {
            snapshot::save(tree, meta, file)
        })
    }
}

/// Opens a file of a private folder such as `scans` for reading, making nothing. The folder
/// above `dir` is taken to be the program's own too.
pub(crate) fn open_private(dir: &Path, name: &str) -> io::Result<File> {
    let user = private::current_user()?;
    private::open_folder(dir, &user, false)?.open_file(name.as_ref(), &user)
}

/// Writes `name` of a private folder, making the folder if needed, and puts it in place in one
/// step: if this fails the old file is intact. The folder above `dir` is taken to be the
/// program's own too.
///
/// `name` is one of the program's own, of 64 UTF-16 units at most: a longer one fails only once
/// the content is written. What a crash leaves behind is removed only for the names that
/// [`is_provisional`] knows, so a new kind of file is added there.
pub(crate) fn replace_private(
    dir: &Path,
    name: &str,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let user = private::current_user()?;
    let folder = private::open_folder(dir, &user, true)?;
    remove_leftovers(&folder, &user);

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let provisional = format!("{name}.{}-{nanos}-{count}.tmp", process::id());
    let mut provisional = folder.create_file(provisional.as_ref(), &user)?;
    write(&mut provisional.file)?;
    provisional.file.sync_all()?;
    let name = OsStr::new(name);
    patiently(|| {
        // Nothing that is not ours is replaced: no folder, link or file of another user.
        // Another program of this user may still put a file of its own there before the
        // rename; replacing that one is accepted, as the name is ours and nothing outside
        // the folder is touched.
        match folder.open_file(name, &user) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        provisional.rename(name)
    })
}

/// Where [`hold_private`] would find `folder`, told without making anything and without
/// asking anything of a server. Fails for what it would refuse as a link or as no folder.
pub(crate) fn find_private(folder: &Path) -> io::Result<PathBuf> {
    private::find_folder(folder)
}

/// Whether an open file belongs to the user, or to whoever may stand for them.
pub(crate) fn owned_by_user(file: &File) -> io::Result<bool> {
    private::is_of_user(file, &private::current_user()?)
}

/// Makes `folder` if it is missing, closed to other users as that of the saved scans is, and
/// keeps it and the folders above it in their place until what is returned is dropped. The folder
/// above it is taken to be the program's too, as `Gigasift` is above `scans`. Also says where
/// the folder held really is: what is in it must be reached there, not by the path given. It is
/// told with the volume's own name, which no other can take, and not with its letter. Fails if
/// Windows gives no such name.
pub(crate) fn hold_private(folder: &Path) -> io::Result<(impl Sized + use<>, PathBuf)> {
    let held = private::open_folder(folder, &private::current_user()?, true)?;
    let by_volume = held.volume_path()?;
    Ok((held, by_volume))
}

type Loaded = Result<(Tree, SnapshotMeta), FullScanReason>;

/// The file of a saved scan, not read yet.
struct Saved {
    volume_id: u64,
    file: File,
    length: u64,
}

impl Saved {
    fn read(&self) -> Loaded {
        let unusable = FullScanReason::SnapshotUnusable;
        // No further than the length that was checked, even if the file grows meanwhile.
        let (tree, meta) = snapshot::load_sized(&mut (&self.file).take(self.length), self.length)
            .map_err(|_| unusable)?;
        if meta.volume_id != self.volume_id {
            return Err(FullScanReason::VolumeChanged);
        }
        if !could_be_of_ntfs(&tree) {
            return Err(unusable);
        }
        Ok((tree, meta))
    }

    /// [`read`](Self::read), while the scanner prepares the refresh that follows.
    fn read_preparing<'a>(
        &self,
        scanner: &'a dyn Scanner,
        progress: &Progress,
    ) -> (Loaded, Option<Box<dyn PreparedRefresh + 'a>>) {
        thread::scope(|scope| {
            match thread::Builder::new().spawn_scoped(scope, || self.read()) {
                Ok(reader) => {
                    let prepared = scanner.prepare(progress);
                    let loaded = reader.join().unwrap_or_else(|cause| resume_unwind(cause));
                    (loaded, prepared)
                }
                // Without a thread to spare, one after the other as the refresh does it.
                Err(_) => (self.read(), None),
            }
        })
    }
}

/// Seconds spent in each stage; `None` for those that did not take place.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stages {
    /// Until the refresh can begin.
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
    open_unsaved_with_history(target, store, force_full, progress, on_fallback)
        .map(|(opened, _)| opened)
}

pub(crate) fn open_unsaved_with_history(
    target: &Target,
    store: Option<&Store>,
    force_full: bool,
    progress: &Progress,
    on_fallback: impl Fn(&ScanError) + Send + Sync + 'static,
) -> Result<(Opened, SaveHistory), ScanError> {
    match target {
        Target::Volume(volume) if method_for(target, is_elevated()) == Method::FileIndex => {
            let scanner = NtfsScanner::new(volume).on_fallback(on_fallback);
            reopen_with_history(volume, &scanner, store, force_full, progress)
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
                .map(|opened| (opened, SaveHistory::default()))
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
    reopen_with_history(volume, scanner, store, force_full, progress).map(|(opened, _)| opened)
}

fn reopen_with_history(
    volume: &Volume,
    scanner: &dyn Scanner,
    store: Option<&Store>,
    force_full: bool,
    progress: &Progress,
) -> Result<(Opened, SaveHistory), ScanError> {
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
    scan_anew(scanner, reason, seconds, progress).map(|opened| (opened, SaveHistory::default()))
}

/// The saved scan brought up to date, or why a full scan is needed instead.
type Reopened = Result<(Opened, SaveHistory), FullScanReason>;

fn refreshed(
    volume: &Volume,
    scanner: &dyn Scanner,
    store: &Store,
    seconds: &mut Stages,
    progress: &Progress,
) -> Result<Reopened, ScanError> {
    // Volumes without a serial number cannot be told apart.
    if volume.volume_id == 0 {
        return Ok(Err(FullScanReason::NoSnapshot));
    }
    let started = Instant::now();
    let largest = volume.total.saturating_add(SIZE_SLACK);
    // Every way out of here but the refresh drops what was prepared, before any full scan.
    let (loaded, prepared) = match store.find(volume.volume_id, largest) {
        Ok(saved) => saved.read_preparing(scanner, progress),
        Err(reason) => (Err(reason), None),
    };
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
    let refresh = match prepared {
        Some(prepared) => prepared.refresh(&mut tree, &mut meta, progress),
        None => scanner.refresh(&mut tree, &mut meta, progress),
    };
    seconds.refresh = Some(started.elapsed().as_secs_f64());
    let changed = match refresh {
        Ok(Refresh::Updated { changed }) => changed,
        Ok(Refresh::FullScanNeeded(reason)) => return Ok(Err(reason)),
        Err(error @ (ScanError::Cancelled | ScanError::NotFound)) => return Err(error),
        // Whatever else went wrong, a full scan reads the volume without the journal.
        Err(_) => return Ok(Err(FullScanReason::HistoryLost)),
    };
    check_cancelled(progress)?;

    let mut history = SaveHistory {
        saved_at: Some(saved_at),
        ..SaveHistory::default()
    };
    let save_due = save_after_refresh(&mut history, &tree, changed, false);
    let opened = Opened {
        outcome: ScanOutcome {
            unreadable: tree.skipped(),
            unreadable_folders: Vec::new(),
            tree,
            meta,
            method: Method::FileIndex,
        },
        full_scan_reason: None,
        seconds: *seconds,
        save_due,
        save_error: None,
    };
    Ok(Ok((opened, history)))
}

pub(crate) fn save_after_refresh(
    history: &mut SaveHistory,
    tree: &Tree,
    changed: u64,
    was_due: bool,
) -> bool {
    history.changed = history.changed.saturating_add(changed);
    let many = history.changed.saturating_mul(100) > (tree.len() as u64) * SAVE_AGAIN_PERCENT;
    let old = history.saved_at.is_none_or(|saved_at| {
        !(0..=SAVE_AGAIN_SECONDS).contains(&unix_now().saturating_sub(saved_at))
    });
    was_due || many || old
}

/// Refreshes the live cursor. The caller must validate an updated tree before using it.
pub(crate) fn refresh_loaded(
    scanner: &dyn Scanner,
    opened: &mut Opened,
    progress: &Progress,
) -> Result<Refresh, ScanError> {
    check_cancelled(progress)?;
    let outcome = &mut opened.outcome;
    let result = scanner.refresh(&mut outcome.tree, &mut outcome.meta, progress)?;
    if matches!(result, Refresh::Updated { .. }) {
        opened.full_scan_reason = None;
        outcome.unreadable = outcome.tree.skipped();
        outcome.unreadable_folders.clear();
    }
    Ok(result)
}

pub(crate) fn scan_replacing<T>(
    old: T,
    scanner: &dyn Scanner,
    reason: FullScanReason,
    progress: &Progress,
) -> Result<Opened, ScanError> {
    drop(old);
    check_cancelled(progress)?;
    scan_anew(scanner, reason, Stages::default(), progress)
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
    let save_due = can_save(&outcome);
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

pub(crate) fn can_save(outcome: &ScanOutcome) -> bool {
    // Folder scans have invented ids, and without a cursor there is nothing to resume from.
    outcome.method == Method::FileIndex
        && outcome.meta.volume_id != 0
        && !outcome.meta.cursor.is_empty()
}

fn check_cancelled(progress: &Progress) -> Result<(), ScanError> {
    if progress.is_cancelled() {
        Err(ScanError::Cancelled)
    } else {
        Ok(())
    }
}

/// Only scans of NTFS are saved, while the format takes what any system allows: a tree that
/// NTFS cannot have given is not one of ours. The root keeps the path of the volume.
fn could_be_of_ntfs(tree: &Tree) -> bool {
    tree.file_id(tree.root()) & RECORD_NUMBER_MASK == ROOT_RECORD
        && is_wtf8_within(tree.name(tree.root()), LONGEST_PATH)
        && (1..tree.id_limit() as u32)
            .map(NodeId)
            .all(|id| is_ntfs_name(tree.name(id)))
}

fn is_ntfs_name(name: &[u8]) -> bool {
    !name.contains(&b'\\') && is_wtf8_within(name, LONGEST_NAME)
}

/// Whether the bytes are WTF-8, as names of Windows are, of at most `most` UTF-16 units.
fn is_wtf8_within(mut bytes: &[u8], most: usize) -> bool {
    // A unit takes three bytes at most.
    if bytes.len() > 3 * most {
        return false;
    }
    // Most names, and much faster to tell than to decode.
    if bytes.is_ascii() {
        return bytes.len() <= most;
    }
    let mut units = 0;
    loop {
        let (text, rest) = match str::from_utf8(bytes) {
            Ok(text) => (text, &[][..]),
            Err(error) => {
                let (valid, rest) = bytes.split_at(error.valid_up_to());
                let Ok(text) = str::from_utf8(valid) else {
                    return false;
                };
                (text, rest)
            }
        };
        units += text.encode_utf16().count();
        // What UTF-8 lacks is a surrogate on its own. A pair would be one character.
        bytes = match rest {
            [] => return units <= most,
            [
                0xED,
                0xA0..=0xAF,
                0x80..=0xBF,
                0xED,
                0xB0..=0xBF,
                0x80..=0xBF,
                ..,
            ] => return false,
            [0xED, 0xA0..=0xBF, 0x80..=0xBF, after @ ..] => after,
            _ => return false,
        };
        units += 1;
    }
}

fn file_name(volume_id: u64) -> String {
    format!("{volume_id:016x}.unhd")
}

/// Whether the name is that of a provisional file of [`replace_private`], for a saved scan,
/// saved fingerprints or the settings.
fn is_provisional(name: &str) -> bool {
    let Some((id, rest)) = name.strip_suffix(".tmp").and_then(|name| {
        name.split_once(".unhd.")
            .or_else(|| name.split_once(".unhf."))
            .or_else(|| name.split_once(".json."))
    }) else {
        return false;
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let of_volume = id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (of_volume || matches!(id, "settings" | "settings-unusable"))
        && rest.split('-').count() == 3
        && rest.split('-').all(digits)
}

/// Best effort: what stays is tried again at the next save.
fn remove_leftovers(folder: &private::Folder, user: &str) {
    let Ok(names) = folder.names() else {
        return;
    };
    for name in names {
        if name.to_str().is_some_and(is_provisional) {
            // One that is being written cannot be opened.
            let _ = folder.remove_if(&name, user, |metadata| {
                metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.elapsed().ok())
                    .is_some_and(|age| age >= LEFTOVER_AGE)
            });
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
