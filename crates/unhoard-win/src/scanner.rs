//! Which way of scanning suits a target, and the fast one for NTFS volumes.

use std::path::PathBuf;
use std::sync::Arc;

use unhoard_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::Tree;

use crate::ntfs::journal::{Cursor, VolumeChanges, most_changed, refresh_tree};
use crate::ntfs::layout::{Geometry, MAX_GAP_LEN};
use crate::ntfs::reader::{Pace, VolumeReader, open_volume, read_index};
use crate::volume::{DriveKind, QuietErrors, Volume, is_elevated, volume_of};
use crate::walk::{WalkScanner, default_threads, unix_now};

/// For disks without moving parts. Measured on a SATA one: gaps of 64 KiB are quicker skipped
/// than read, and more reads at a time gain nothing that stands out, while each needs memory.
const PACE: Pace = Pace {
    reads: 8,
    max_gap_len: 16 * 1024,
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
    match (method_for(target, is_elevated()), target) {
        (Method::FileIndex, Target::Volume(volume)) => Box::new(NtfsScanner::new(volume)),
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
}

impl NtfsScanner {
    pub fn new(volume: &Volume) -> Self {
        Self {
            root: volume.root.clone(),
            pace: pace(volume),
            source: None,
            fallback: Some(folder_scanner(volume)),
        }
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
        }
    }

    fn scan_index(&self, progress: &Progress) -> Result<ScanOutcome, ScanError> {
        let _quiet = QuietErrors::new();
        let taken_at = unix_now();
        if progress.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let opened;
        let (source, geometry) = match &self.source {
            Some((source, geometry)) => (&**source, geometry),
            None => {
                opened = open_volume(&self.root)?;
                (&opened.0 as &dyn VolumeReader, &opened.1)
            }
        };
        // Before the first read: what changes from here on may or may not be in the tree, and
        // a later refresh looks at it again.
        let cursor = source.journal_position();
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
        match (self.scan_index(progress), &self.fallback) {
            (Err(ScanError::Unsupported(_) | ScanError::AccessDenied), Some(folders)) => {
                folders.scan(progress)
            }
            (result, _) => result,
        }
    }

    fn refresh(
        &self,
        tree: &mut Tree,
        meta: &mut SnapshotMeta,
        progress: &Progress,
    ) -> Result<Refresh, ScanError> {
        let _quiet = QuietErrors::new();
        let opened;
        let (source, geometry) = match &self.source {
            Some((source, geometry)) => (&**source, geometry),
            None => match open_volume(&self.root) {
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
        let changes = VolumeChanges {
            source,
            geometry,
            progress,
            limit: most_changed(tree.len()),
        };
        refresh_tree(&changes, tree, meta)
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
