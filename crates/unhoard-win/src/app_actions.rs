//! Windows services for shared removal preparation.

use std::path::{Path, PathBuf};

use unhoard_app::removal::{NoArchive, RemovalEngine};
use unhoard_archive::Error;
use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};

use crate::act::{disk_path, estimate_zip_at, no_archive, unopenable_in};
use crate::volume::volume_of;

pub struct WindowsActions;

impl RemovalEngine for WindowsActions {
    fn unopenable(&self, tree: &Tree, node: NodeId) -> Option<String> {
        unopenable_in(tree, node)
    }

    fn disk_path(&self, tree: &Tree, node: NodeId) -> PathBuf {
        disk_path(&tree.path(node))
    }

    fn zip_name_key(&self, name: &[u8]) -> String {
        String::from_utf8_lossy(name).to_lowercase()
    }

    fn zip_exists(&self, destination: &Path) -> bool {
        destination.symlink_metadata().is_ok()
    }

    fn no_archive(&self, folder: &Path) -> Option<NoArchive> {
        // What cannot be looked at fails where it is read, which tells why.
        no_archive(folder).ok().flatten()
    }

    fn zip_volume(&self, folder: &Path) -> Option<(String, u64)> {
        let volume = volume_of(folder).ok()?;
        Some((volume.root, volume.free))
    }

    fn estimate(&self, folder: &Path, progress: &Progress) -> Result<u64, Error> {
        Ok(estimate_zip_at(folder, progress)?.archive_bytes)
    }
}
