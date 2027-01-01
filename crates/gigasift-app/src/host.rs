//! The platform services used by the app.

use std::sync::Arc;
use std::sync::mpsc::Sender;

use gigasift_actions::{History, Irrevocable, Request};
use gigasift_core::scan::{FullScanReason, Progress, ScanOutcome};
use gigasift_dupes::Group;

use crate::change_journal::{ChangeJournal, Enlargement, JournalError, VolumeJournal};
use crate::duplicates::{Finder, NoFinder, NoPreviewer, Previewer};
use crate::programs::{NoPrograms, Programs};
use crate::removal::{
    FollowUp, FollowUpDetails, RemovalConsent, RemovalError, RemovalMode, RemovalResult,
    ReviewDetails,
};
use crate::settings::{NoStore, SettingsStore};
use crate::shrink::Shrinker;
use crate::suggest::{NoSuggester, Suggester};

/// A choice in a volume listing, meaningful only to the host that issued it.
/// A new listing keeps the key if the root, serial number, kind, file system
/// and mount still identify the same volume. If the volume is gone or replaced
/// in the new listing, the old key gives [`HostError::NotFound`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VolumeKey(u64);

impl VolumeKey {
    /// The host supplies a token it has not issued for another choice.
    pub fn new(token: u64) -> Self {
        Self(token)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeKind {
    Fixed,
    Removable,
    Network,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeInfo {
    pub key: VolumeKey,
    /// The root as it is shown to the user.
    pub root: String,
    pub label: String,
    pub file_system: String,
    pub kind: VolumeKind,
    pub total: u64,
    pub free: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeSkipReason {
    Locked,
    NotResponding,
    Unreadable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkippedVolume {
    pub root: String,
    pub reason: VolumeSkipReason,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VolumeListing {
    pub volumes: Vec<VolumeInfo>,
    pub skipped: Vec<SkippedVolume>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScanTarget {
    Volume {
        key: VolumeKey,
    },
    /// The absolute path in the platform selector's encoding.
    Folder {
        path: Vec<u8>,
    },
}

/// The live scan stays with the worker.
#[derive(Debug)]
pub struct OpenedScan {
    pub target: ScanTarget,
    /// Absent if a refresh discarded the tree.
    pub outcome: Option<ScanOutcome>,
    pub full_scan_reason: Option<FullScanReason>,
    /// Space used on the whole volume, when known.
    pub used_bytes: Option<u64>,
    pub save_due: bool,
    pub save_history: SaveHistory,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SaveHistory {
    /// The saved scan's Unix timestamp, if known.
    pub saved_at: Option<i64>,
    /// Entries reported changed since the last save.
    pub changed: u64,
}

pub struct ScanSignals {
    pub progress: Arc<Progress>,
    /// Send the reason before switching to walking folders.
    /// Reports belong to this scan, even if a newer one has been requested.
    pub fallback: Sender<HostError>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostError {
    NotFound,
    VolumeChanged,
    InvalidPath,
    AccessDenied,
    Cancelled,
    Unsupported(String),
    ReadFailed(String),
    SaveFailed(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
}

pub trait Host: Send + 'static {
    fn volumes(&mut self) -> VolumeListing;

    fn is_elevated(&self) -> bool;

    /// Opens a scan without saving it.
    fn open_scan(
        &mut self,
        target: &ScanTarget,
        signals: ScanSignals,
    ) -> Result<OpenedScan, HostError>;

    /// Refreshes the same target. If an error leaves the old tree intact and usable,
    /// the scan is unchanged. A walk or a refresh without a cursor keeps the old tree
    /// until the new one is ready, so both can be in memory and cancellation leaves
    /// the scan unchanged. A successful full scan starts with empty save history.
    /// If an updated tree cannot be accepted, or a full scan fails after discarding
    /// the old tree, `outcome` is `None`, used space and save history are cleared and
    /// saving is disabled. The reason for a full scan is kept. A later refresh can
    /// scan the target anew.
    fn refresh_scan(
        &mut self,
        target: &ScanTarget,
        scan: &mut OpenedScan,
        signals: ScanSignals,
    ) -> Result<(), HostError>;

    /// Saves a usable scan if due and a store is configured. A successful write clears
    /// `save_due` and resets the save history. A failed write leaves both unchanged.
    fn save_scan(&mut self, scan: &mut OpenedScan) -> Result<(), HostError>;

    /// Prepares a plan from the live scan using cancellable progress. The host
    /// may execute that plan only with the consent returned by the review callback.
    /// Once the executor is called, return its report with `executed` set.
    /// An error after consent also triggers a refresh.
    fn remove(
        &mut self,
        _scan: &mut OpenedScan,
        _requests: &[Request],
        _kept_copies: &[Group],
        _mode: RemovalMode,
        _progress: Arc<Progress>,
        _review: &mut dyn FnMut(&ReviewDetails<'_, '_>) -> Option<RemovalConsent>,
    ) -> Result<Option<RemovalResult>, RemovalError> {
        Err(RemovalError::Unavailable)
    }

    /// Reviews one permanent action on what the last `remove` left, and carries it out only with
    /// the consent returned by the callback. Returns whether the executor was called, with what
    /// happened in `report`. An error without consent means that nothing was touched.
    fn follow_up(
        &mut self,
        _scan: &OpenedScan,
        _follow_up: FollowUp,
        _report: &mut RemovalResult,
        _progress: Arc<Progress>,
        _review: &mut dyn FnMut(&FollowUpDetails) -> Option<Irrevocable>,
    ) -> Result<bool, RemovalError> {
        Err(RemovalError::Unavailable)
    }

    /// Forgets the last operation, so that no permanent action on it is possible any more.
    fn close_removal_result(&mut self) {}

    /// Path parts, root first, for display with invisible characters made visible.
    fn display_path(&self, parts: &[Vec<u8>]) -> String;

    /// Who answers the rules, on a thread beside the one of the host.
    fn suggester(&self) -> Box<dyn Suggester> {
        Box::new(NoSuggester)
    }

    /// Who looks for duplicates, on a thread beside the one of the host.
    fn finder(&self) -> Box<dyn Finder> {
        Box::new(NoFinder)
    }

    /// Who compresses files where they are on the disk of the scan, on a thread beside the one of
    /// the host. `None` if they cannot be there.
    fn shrinker(&self, _scan: &OpenedScan) -> Option<Box<dyn Shrinker>> {
        None
    }

    /// Who lists the installed programs, on a thread beside the one of the host.
    fn programs(&self) -> Box<dyn Programs> {
        Box::new(NoPrograms)
    }

    /// Who makes the small pictures of the copies, on a thread of its own.
    fn previewer(&self) -> Box<dyn Previewer> {
        Box::new(NoPreviewer)
    }

    /// Where the settings of the window are kept. Asked for once, when the worker starts.
    fn settings_store(&mut self) -> Box<dyn SettingsStore> {
        Box::new(NoStore)
    }

    /// The change journals of the volumes that can have one, by the keys of the last listing.
    fn change_journals(&mut self) -> Vec<VolumeJournal> {
        Vec::new()
    }

    /// Lets a change journal grow further, only if it is still as it was shown.
    fn enlarge_journal(&mut self, _asked: &Enlargement) -> Result<ChangeJournal, JournalError> {
        Err(JournalError::Failed)
    }

    /// Reads the journal of the operations, and never writes to it.
    fn action_history(&self) -> Result<History, HostError> {
        Err(HostError::Unsupported("no journal".into()))
    }

    /// The local date and time at `unix_seconds`, if it can be represented.
    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime>;
}
