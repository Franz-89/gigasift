use std::path::{Path, PathBuf};

use unhoard_archive::Error;
use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};

/// Why no archive is made of anything on a volume.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoArchive {
    /// It is, or may be, on another computer: a server may answer the time of the last change
    /// with that of the last write, and has no Bin for the original either.
    Network,
    /// The disk keeps no time of the last change.
    NoChangeTime,
}

/// Platform checks used to prepare a removal review.
pub trait RemovalEngine {
    fn unopenable(&self, tree: &Tree, node: NodeId) -> Option<String>;
    fn disk_path(&self, tree: &Tree, node: NodeId) -> PathBuf;
    /// The comparison key for a scanned sibling name when checking for a zip.
    fn zip_name_key(&self, name: &[u8]) -> String;
    /// Whether a zip destination exists now.
    fn zip_exists(&self, destination: &Path) -> bool;
    fn no_archive(&self, folder: &Path) -> Option<NoArchive>;
    /// Volume root and available bytes, if known.
    fn zip_volume(&self, folder: &Path) -> Option<(String, u64)>;
    fn estimate(&self, folder: &Path, progress: &Progress) -> Result<u64, Error>;
}
