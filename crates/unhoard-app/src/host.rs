//! The platform services used by the app.

use std::sync::Arc;
use std::sync::mpsc::Sender;

use unhoard_core::scan::{FullScanReason, Progress, ScanOutcome};

/// A choice in a volume listing, meaningful only to the host that issued it.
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
    pub outcome: ScanOutcome,
    pub full_scan_reason: Option<FullScanReason>,
    /// Space used on the whole volume, when known.
    pub used_bytes: Option<u64>,
    pub save_due: bool,
}

pub struct ScanSignals {
    pub progress: Arc<Progress>,
    /// Tells why the scan switched to walking folders, before the walk starts.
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

    /// Saves only if due and a store is configured.
    fn save_scan(&mut self, scan: &OpenedScan) -> Result<(), HostError>;

    /// Path parts, root first, for display with invisible characters made visible.
    fn display_path(&self, parts: &[Vec<u8>]) -> String;

    /// The local date and time at `unix_seconds`, if it can be represented.
    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime>;
}
