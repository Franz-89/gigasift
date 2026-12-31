//! What a removal asks of `unhoard-win`: the calls alone, so that tests can answer them. Which is
//! made, and what follows from its answer, is decided by whoever makes it.

use std::io;
use std::path::{Path, PathBuf};

use unhoard_app::removal::RemovalEngine;
use unhoard_core::scan::{Method, Progress, ScanError, ScanOutcome};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::Tree;
use unhoard_win::act::WinPlatform;
use unhoard_win::act::places::{PlacesError, Protected, protected_places};
pub use unhoard_win::app_actions::WindowsActions as Windows;
use unhoard_win::locate::{Located, roots};
use unhoard_win::scanner::{Target, method_for};
use unhoard_win::store::{Opened, Store, open_unsaved};
use unhoard_win::volume::{Volume, is_elevated, volume_of};

use crate::words;

pub trait Engine: RemovalEngine {
    fn roots(&self, paths: &[PathBuf]) -> (Vec<Located>, Vec<(PathBuf, io::Error)>);
    fn volume_of(&self, path: &Path) -> Result<Volume, ScanError>;
    /// With the rights this process has.
    fn method_for(&self, target: &Target) -> Method;
    /// With the saved scans of the user.
    fn open_unsaved(
        &self,
        target: &Target,
        progress: &Progress,
        on_fallback: impl Fn(&ScanError) + Send + Sync + 'static,
    ) -> Result<Opened, ScanError>;
    fn save(&self, tree: &Tree, meta: &SnapshotMeta) -> io::Result<()>;
    fn protected_places(&self, tree: &Tree, root: &Path) -> Result<Protected, PlacesError>;
    fn platform(&self, root: &Path, scan: &ScanOutcome) -> io::Result<Self::Platform>;
}

impl Engine for Windows {
    fn roots(&self, paths: &[PathBuf]) -> (Vec<Located>, Vec<(PathBuf, io::Error)>) {
        roots(paths)
    }

    fn volume_of(&self, path: &Path) -> Result<Volume, ScanError> {
        volume_of(path)
    }

    fn method_for(&self, target: &Target) -> Method {
        method_for(target, is_elevated())
    }

    fn open_unsaved(
        &self,
        target: &Target,
        progress: &Progress,
        on_fallback: impl Fn(&ScanError) + Send + Sync + 'static,
    ) -> Result<Opened, ScanError> {
        let store = Store::for_user();
        open_unsaved(target, store.as_ref(), false, progress, on_fallback)
    }

    fn save(&self, tree: &Tree, meta: &SnapshotMeta) -> io::Result<()> {
        Store::for_user()
            .ok_or_else(|| io::Error::other(words::NO_LOCAL_APP_DATA))?
            .save(tree, meta)
    }

    fn protected_places(&self, tree: &Tree, root: &Path) -> Result<Protected, PlacesError> {
        protected_places(tree, root)
    }

    fn platform(&self, root: &Path, scan: &ScanOutcome) -> io::Result<WinPlatform> {
        WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method)
    }
}
