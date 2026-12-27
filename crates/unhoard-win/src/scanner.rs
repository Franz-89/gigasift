//! Which way of scanning suits a target, and the fast one for NTFS volumes.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use unhoard_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::Tree;

use crate::ntfs::journal::{
    Cursor, MOST_READERS, RETRIES, Retries, VolumeChanges, commit, gather, most_changed,
};
use crate::ntfs::layout::{Geometry, MAX_GAP_LEN};
use crate::ntfs::reader::{
    Pace, VolumeReader, cancellable, open_volume_for, read_index, read_index_only,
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
        // On a disk that seeks, more reads at a time only make it go back and forth.
        let readers = match self.pace == PACE_ROTATIONAL {
            true => self.pace.reads,
            false => MOST_READERS,
        };
        let limit = most_changed(tree.len());
        let listed = self.retries.listed;
        let changes = VolumeChanges::new(source, geometry, progress, limit, readers, listed);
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
