//! Which way of scanning suits a target, and the fast one for NTFS volumes.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use unhoard_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::Tree;

use crate::ntfs::journal::{
    Cursor, Gathered, MOST_READERS, RETRIES, Retries, VolumeChanges, commit, gather, most_changed,
};
use crate::ntfs::layout::{Geometry, MAX_GAP_LEN};
use crate::ntfs::reader::{
    Pace, VolumeReader, VolumeSource, cancellable, open_volume_for, read_index, read_index_only,
};
use crate::volume::{DriveKind, QuietErrors, Volume, is_elevated, volume_of};
use crate::walk::{WalkScanner, default_threads, unix_now};

/// For disks without moving parts. Measured on one of them, on SATA: with 8 reads at a time,
/// reading through gaps of up to 8 KiB is quicker than through those of up to 16 KiB.
const PACE: Pace = Pace {
    reads: 8,
    max_gap_len: 8 * 1024,
};
/// For disks that seek, where every gap that is skipped can cost a turn of the disk.
const PACE_ROTATIONAL: Pace = Pace {
    reads: 2,
    max_gap_len: MAX_GAP_LEN,
};

pub enum Target {
    Volume(Volume),
    Folder(PathBuf),
}

/// How a target is scanned, if nothing unexpected is found on the way.
pub fn method_for(target: &Target, elevated: bool) -> Method {
    match target {
        Target::Volume(volume)
            if elevated && volume.file_system == "NTFS" && volume.kind != DriveKind::Network =>
        {
            Method::FileIndex
        }
        _ => Method::Walk,
    }
}

pub fn choose_scanner(target: &Target) -> Box<dyn Scanner> {
    choose_scanner_telling(target, |_| ())
}

/// [`choose_scanner`], with [`NtfsScanner::on_fallback`].
pub fn choose_scanner_telling(
    target: &Target,
    on_fallback: impl Fn(&ScanError) + Send + Sync + 'static,
) -> Box<dyn Scanner> {
    match (method_for(target, is_elevated()), target) {
        (Method::FileIndex, Target::Volume(volume)) => {
            Box::new(NtfsScanner::new(volume).on_fallback(on_fallback))
        }
        (_, Target::Volume(volume)) => Box::new(folder_scanner(volume)),
        (_, Target::Folder(folder)) => Box::new(WalkScanner {
            root: folder.clone(),
            // Without the facts about the volume the folder can still be scanned.
            threads: volume_of(folder).as_ref().map_or(4, default_threads),
        }),
    }
}

fn folder_scanner(volume: &Volume) -> WalkScanner {
    WalkScanner {
        root: PathBuf::from(&volume.root),
        threads: default_threads(volume),
    }
}

/// Taking a seeking disk for another kind costs far more than the reverse, so one that does not
/// say what it is counts as seeking.
fn pace(volume: &Volume) -> Pace {
    if volume.rotational == Some(false) {
        PACE
    } else {
        PACE_ROTATIONAL
    }
}

/// Scans a whole NTFS volume by reading its index of files, which needs an administrator.
///
/// If the index cannot be used the volume is scanned folder by folder instead, and the outcome
/// says so. Errors while it is being read are errors: what a drive that is gone or failing has
/// left to say would not be the truth.
pub struct NtfsScanner {
    /// `C:\`, or the folder the volume is mounted in; ends with `\`.
    root: String,
    pace: Pace,
    /// Opened by each scan if not given.
    source: Option<(Arc<dyn VolumeReader>, Geometry)>,
    fallback: Option<WalkScanner>,
    on_fallback: Option<FallbackNotice>,
    retries: Retries,
    prepared: Mutex<Option<Prepared>>,
}

/// A volume that has been read from once, before a refresh.
struct Prepared {
    /// `None` for the volume the scanner was given.
    opened: Option<(VolumeSource, Geometry)>,
    /// Where the journal was before that read.
    journal: Cursor,
}

/// Told why the index cannot be used.
type FallbackNotice = Box<dyn Fn(&ScanError) + Send + Sync>;

impl NtfsScanner {
    /// Has `tell` called when the scan turns to the folders, before that long way begins.
    pub fn on_fallback(mut self, tell: impl Fn(&ScanError) + Send + Sync + 'static) -> Self {
        self.on_fallback = Some(Box::new(tell));
        self
    }

    pub fn new(volume: &Volume) -> Self {
        Self {
            root: volume.root.clone(),
            pace: pace(volume),
            source: None,
            fallback: Some(folder_scanner(volume)),
            on_fallback: None,
            retries: RETRIES,
            prepared: Mutex::default(),
        }
    }

    /// Sets how long a refresh waits before each further look at the files that did not fit
    /// together, and how many records it reads again at most.
    #[doc(hidden)]
    pub fn with_refresh_limits(mut self, pauses: [Duration; 2], records: usize) -> Self {
        self.retries = Retries {
            pauses,
            records,
            ..self.retries
        };
        self
    }

    /// Sets how many entries of attribute lists a refresh keeps at most.
    #[doc(hidden)]
    pub fn with_list_limit(mut self, listed: usize) -> Self {
        self.retries.listed = listed;
        self
    }

    /// Sets the longest free stretch of the table to read through, in bytes.
    #[doc(hidden)]
    pub fn with_gap_limit(mut self, max_gap_len: u64) -> Self {
        self.pace.max_gap_len = max_gap_len;
        self
    }

    /// Scans a volume that is already open, or is not on a disk at all.
    pub fn with_source(
        root: &str,
        source: Arc<dyn VolumeReader>,
        geometry: Geometry,
        fallback: Option<WalkScanner>,
    ) -> Self {
        Self {
            root: root.to_string(),
            pace: PACE,
            source: Some((source, geometry)),
            fallback,
            on_fallback: None,
            retries: RETRIES,
            prepared: Mutex::default(),
        }
    }

    fn scan_index(&self, progress: &Progress) -> Result<ScanOutcome, ScanError> {
        let _quiet = QuietErrors::new();
        let taken_at = unix_now();
        self.with_volume(progress, |source, geometry| {
            self.scan_volume(source, geometry, taken_at, progress)
        })
    }

    /// Reads the index as a scan does and drops it, for measuring what the disk alone costs.
    #[doc(hidden)]
    pub fn read_only(&self, progress: &Progress) -> Result<(), ScanError> {
        let _quiet = QuietErrors::new();
        self.with_volume(progress, |source, geometry| {
            read_index_only(source, geometry, self.pace, progress)
        })
    }

    /// Does `work` on the volume, opened as a scan needs it.
    fn with_volume<T>(
        &self,
        progress: &Progress,
        work: impl FnOnce(&dyn VolumeReader, &Geometry) -> Result<T, ScanError>,
    ) -> Result<T, ScanError> {
        if progress.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let opened;
        let (source, geometry) = match &self.source {
            Some((source, geometry)) => (&**source, geometry),
            None => {
                opened = open_volume_for(&self.root, progress)?;
                (&opened.0 as &dyn VolumeReader, &opened.1)
            }
        };
        work(&*source.for_one_scan(), geometry)
    }

    fn read_ahead(&self, progress: &Progress) -> Result<Prepared, ScanError> {
        let opened = match &self.source {
            Some(_) => None,
            None => Some(open_volume_for(&self.root, progress)?),
        };
        let (source, geometry) = self.volume_of(&opened)?;
        let journal = read_a_sector(&*source.for_one_scan(), geometry, progress)?;
        Ok(Prepared { opened, journal })
    }

    fn lock_prepared(&self) -> MutexGuard<'_, Option<Prepared>> {
        self.prepared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The volume that was given, or else the one that was opened.
    fn volume_of<'a>(
        &'a self,
        opened: &'a Option<(VolumeSource, Geometry)>,
    ) -> Result<(&'a dyn VolumeReader, &'a Geometry), ScanError> {
        match (&self.source, opened) {
            (Some((source, geometry)), _) => Ok((&**source, geometry)),
            (None, Some((source, geometry))) => Ok((source, geometry)),
            (None, None) => Err(ScanError::NotFound),
        }
    }

    /// [`gather`] on a prepared volume, if what it finds is beyond doubt. Records come as the
    /// file system has them, but attribute lists outside of them as they are on the disk, which
    /// can be older by now. So nothing may have changed in the files whose list was read, and
    /// all must fit together.
    fn gather_prepared(
        &self,
        prepared: &Prepared,
        tree: &Tree,
        meta: &SnapshotMeta,
        progress: &Progress,
    ) -> Result<Option<Gathered>, ScanError> {
        let (source, geometry) = self.volume_of(&prepared.opened)?;
        if meta.volume_id != source.volume_id() {
            return Ok(None);
        }
        let source = &*source.for_one_scan();
        let changes = self.changes(source, geometry, tree, progress);
        // Another look has to be on a volume opened anew.
        let retries = Retries {
            rounds: 0,
            ..self.retries
        };
        cancellable(source, progress, || {
            let gathered = gather(&changes, tree, meta, retries, &|| source.cancel_reads())?;
            let certain = matches!(
                gathered,
                Gathered::Changes {
                    in_doubt: false,
                    ..
                }
            );
            let certain = certain && changes.lists_unchanged_since(&prepared.journal)?;
            Ok(certain.then_some(gathered))
        })
    }

    fn changes<'a>(
        &self,
        source: &'a dyn VolumeReader,
        geometry: &'a Geometry,
        tree: &Tree,
        progress: &'a Progress,
    ) -> VolumeChanges<'a> {
        // On a disk that seeks, more reads at a time only make it go back and forth.
        let readers = match self.pace == PACE_ROTATIONAL {
            true => self.pace.reads,
            false => MOST_READERS,
        };
        let limit = most_changed(tree.len());
        let listed = self.retries.listed;
        VolumeChanges::new(source, geometry, progress, limit, readers, listed)
    }

    fn scan_volume(
        &self,
        source: &dyn VolumeReader,
        geometry: &Geometry,
        taken_at: i64,
        progress: &Progress,
    ) -> Result<ScanOutcome, ScanError> {
        // Before the first read: what changes from here on may or may not be in the tree, and
        // a later refresh looks at it again.
        let cursor = cancellable(source, progress, || Ok(source.journal_position()))?;
        let (tree, unreadable) =
            read_index(source, geometry, self.root.as_bytes(), self.pace, progress)?;
        Ok(ScanOutcome {
            tree,
            meta: SnapshotMeta {
                volume_id: source.volume_id(),
                taken_at,
                cursor: cursor.as_ref().map_or_else(Vec::new, Cursor::to_bytes),
            },
            method: Method::FileIndex,
            unreadable,
        })
    }
}

/// Gets the first read on a volume over with: NTFS seems to write out its pending changes then,
/// which takes some tenths of a second even if there are none. Returns where the journal was
/// before: what changes from there on may not have been written out.
fn read_a_sector(
    source: &dyn VolumeReader,
    geometry: &Geometry,
    progress: &Progress,
) -> Result<Cursor, ScanError> {
    geometry.check()?;
    cancellable(source, progress, || {
        let journal = source.journal_position();
        let journal = journal.ok_or(ScanError::Unsupported("no journal".to_string()))?;
        let mut sector = vec![0; geometry.bytes_per_sector as usize];
        // Of the file table: NTFS hands out the boot sector without that.
        let table = geometry.mft_start_lcn * u64::from(geometry.bytes_per_cluster);
        source.read_at(table, &mut sector).map_err(ScanError::Io)?;
        Ok(journal)
    })
}

impl Scanner for NtfsScanner {
    fn scan(&self, progress: &Progress) -> Result<ScanOutcome, ScanError> {
        let result = self.scan_index(progress);
        // Whoever has cancelled expects neither a result nor another cause.
        if progress.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        match (result, &self.fallback) {
            (
                Err(reason @ (ScanError::Unsupported(_) | ScanError::AccessDenied)),
                Some(folders),
            ) => {
                if let Some(tell) = &self.on_fallback {
                    tell(&reason);
                }
                folders.scan(progress)
            }
            (result, _) => result,
        }
    }

    fn prepare(&self, progress: &Progress) {
        // On a disk that seeks, this and the loading would only get in each other's way.
        if self.pace == PACE_ROTATIONAL {
            return;
        }
        let _quiet = QuietErrors::new();
        let prepared = self.read_ahead(progress).ok();
        *self.lock_prepared() = prepared;
    }

    /// Brings the tree of an earlier index scan up to date from the change journal, much
    /// faster than a new scan.
    ///
    /// A file held open for writing can keep an old size and time until it is closed, as the
    /// journal does not mention it again while it grows.
    fn refresh(
        &self,
        tree: &mut Tree,
        meta: &mut SnapshotMeta,
        progress: &Progress,
    ) -> Result<Refresh, ScanError> {
        let _quiet = QuietErrors::new();
        let cancelled = || match progress.is_cancelled() {
            true => Err(ScanError::Cancelled),
            false => Ok(()),
        };
        cancelled()?;
        let prepared = self.lock_prepared().take();
        if let Some(prepared) = prepared {
            // Whatever went wrong is met again below.
            let gathered = self.gather_prepared(&prepared, tree, meta, progress);
            cancelled()?;
            if let Ok(Some(gathered)) = gathered {
                return Ok(commit(gathered, tree, meta));
            }
        }
        let opened;
        let (source, geometry) = match &self.source {
            Some((source, geometry)) => (&**source, geometry),
            None => match open_volume_for(&self.root, progress) {
                Ok(volume) => {
                    opened = volume;
                    (&opened.0 as &dyn VolumeReader, &opened.1)
                }
                Err(ScanError::Unsupported(_) | ScanError::AccessDenied) => {
                    return Ok(Refresh::FullScanNeeded(FullScanReason::NotSupported));
                }
                Err(error) => return Err(error),
            },
        };
        if meta.volume_id != source.volume_id() {
            return Ok(Refresh::FullScanNeeded(FullScanReason::VolumeChanged));
        }
        // The check the layout of a full scan makes before anything is sized after these.
        if geometry.check().is_err() {
            return Ok(Refresh::FullScanNeeded(FullScanReason::NotSupported));
        }
        let source = &*source.for_one_scan();
        let changes = self.changes(source, geometry, tree, progress);
        let cancel_reads = || source.cancel_reads();
        let gathered = cancellable(source, progress, || {
            gather(&changes, tree, meta, self.retries, &cancel_reads)
        })?;
        cancelled()?;
        Ok(commit(gathered, tree, meta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_disks_known_not_to_seek_get_many_small_reads() {
        for (rotational, expected) in [
            (Some(false), PACE),
            (Some(true), PACE_ROTATIONAL),
            (None, PACE_ROTATIONAL),
        ] {
            let volume = Volume {
                root: "T:\\".to_string(),
                label: String::new(),
                file_system: "NTFS".to_string(),
                volume_id: 1,
                total: 0,
                free: 0,
                kind: DriveKind::Fixed,
                rotational,
            };
            assert_eq!(NtfsScanner::new(&volume).pace, expected, "{rotational:?}");
        }
    }
}
