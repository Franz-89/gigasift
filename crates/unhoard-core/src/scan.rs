//! The interface every platform scanner implements.

use std::error::Error;
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::snapshot::SnapshotMeta;
use crate::tree::{NodeId, Tree};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    /// The file system's own index of files.
    FileIndex,
    /// Directory by directory.
    Walk,
}

/// What a scan found.
///
/// How it was made matters to whoever uses the tree further:
/// - The ids of folders are those of the file system only with [`Method::FileIndex`]. A walk
///   makes them up, so they mean nothing outside of that one tree.
/// - Both methods count a file with several names once, but not always under the same one. The
///   whole adds up to the same, while the sizes of single folders can differ between methods
///   without anything having changed.
pub struct ScanOutcome {
    pub tree: Tree,
    pub meta: SnapshotMeta,
    pub method: Method,
    /// Entries that could not be read.
    pub unreadable: u64,
    /// Folders that are in the tree without all of their content: they could not be listed,
    /// or not to the end. Only a walk can name them. An index scan leaves this empty, as a
    /// record that cannot be read does not say which folder it was in.
    pub unreadable_folders: Vec<NodeId>,
}

// By hand: a tree has no `Debug`, and printing millions of nodes would not help.
impl fmt::Debug for ScanOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScanOutcome")
            .field("nodes", &self.tree.len())
            .field("meta", &self.meta)
            .field("method", &self.method)
            .field("unreadable", &self.unreadable)
            .finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FullScanReason {
    NoSnapshot,
    SnapshotUnusable,
    VolumeChanged,
    HistoryLost,
    TooManyChanges,
    Requested,
    NotSupported,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refresh {
    Updated { changed: u64 },
    FullScanNeeded(FullScanReason),
}

#[derive(Debug)]
pub enum ScanError {
    AccessDenied,
    NotFound,
    Cancelled,
    Io(io::Error),
    Unsupported(String),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied => f.write_str("access denied"),
            Self::NotFound => f.write_str("not found"),
            Self::Cancelled => f.write_str("scan cancelled"),
            Self::Io(error) => write!(f, "read error: {error}"),
            Self::Unsupported(what) => write!(f, "not supported: {what}"),
        }
    }
}

impl Error for ScanError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ScanError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::PermissionDenied => Self::AccessDenied,
            io::ErrorKind::NotFound => Self::NotFound,
            _ => Self::Io(error),
        }
    }
}

/// Counters shared between a running scan and whoever watches or cancels it.
#[derive(Default, Debug)]
pub struct Progress {
    items: AtomicU64,
    bytes_done: AtomicU64,
    bytes_total: AtomicU64,
    cancelled: AtomicBool,
}

// Relaxed throughout: each value stands alone and publishes no other data.
impl Progress {
    pub fn add_items(&self, count: u64) {
        add(&self.items, count);
    }

    pub fn add_bytes(&self, count: u64) {
        add(&self.bytes_done, count);
    }

    /// Takes back bytes that were counted and counts what turned out to be there instead.
    pub fn correct_bytes(&self, counted: u64, actual: u64) {
        // The difference alone is applied, so that only the end result can reach a limit.
        let corrected = |done: u64| {
            Some(if actual >= counted {
                done.saturating_add(actual - counted)
            } else {
                done.saturating_sub(counted - actual)
            })
        };
        // Cannot fail: the closure always gives a value.
        let _ = self
            .bytes_done
            .try_update(Ordering::Relaxed, Ordering::Relaxed, corrected);
    }

    pub fn set_bytes_total(&self, total: u64) {
        self.bytes_total.store(total, Ordering::Relaxed);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn items(&self) -> u64 {
        self.items.load(Ordering::Relaxed)
    }

    pub fn bytes_done(&self) -> u64 {
        self.bytes_done.load(Ordering::Relaxed)
    }

    /// Zero while unknown.
    pub fn bytes_total(&self) -> u64 {
        self.bytes_total.load(Ordering::Relaxed)
    }
}

/// Stops at `u64::MAX`: what is counted comes from the disk, and a count must not start over.
fn add(counter: &AtomicU64, count: u64) {
    // Cannot fail: the closure always gives a value.
    let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |done| {
        Some(done.saturating_add(count))
    });
}

pub trait Scanner {
    fn scan(&self, progress: &Progress) -> Result<ScanOutcome, ScanError>;

    /// Does ahead what a [`refresh`](Self::refresh) would have to wait for, while the earlier
    /// scan is still being loaded. `None` if there is nothing to gain, or if it fails: why is
    /// for the refresh to find out.
    fn prepare(&self, _progress: &Progress) -> Option<Box<dyn PreparedRefresh + '_>> {
        None
    }

    /// Brings an earlier scan up to date, or says why only a full scan can.
    fn refresh(
        &self,
        tree: &mut Tree,
        meta: &mut SnapshotMeta,
        progress: &Progress,
    ) -> Result<Refresh, ScanError>;
}

/// What [`Scanner::prepare`] has made ready for one refresh. If there is none after all, dropping
/// it lets go of the volume.
pub trait PreparedRefresh {
    /// [`Scanner::refresh`], in less time and with the same result.
    fn refresh(
        self: Box<Self>,
        tree: &mut Tree,
        meta: &mut SnapshotMeta,
        progress: &Progress,
    ) -> Result<Refresh, ScanError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counting_stops_at_the_limit() {
        let progress = Progress::default();
        for count in [u64::MAX, 5] {
            progress.add_items(count);
            progress.add_bytes(count);
        }

        assert_eq!(
            (progress.items(), progress.bytes_done()),
            (u64::MAX, u64::MAX)
        );
    }

    #[test]
    fn a_correction_never_wraps_the_bytes_counted() {
        let progress = Progress::default();
        progress.add_bytes(100);

        progress.correct_bytes(200, 50);
        assert_eq!(progress.bytes_done(), 0);

        progress.correct_bytes(0, u64::MAX);
        progress.correct_bytes(5, 10);
        assert_eq!(progress.bytes_done(), u64::MAX);
    }
}
