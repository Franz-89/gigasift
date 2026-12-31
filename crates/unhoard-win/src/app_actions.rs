//! Windows services for shared removal reviews and actions.

use std::io;
use std::path::{Path, PathBuf};

use unhoard_actions::{FinalPlan, Guard, Irrevocable, Outcome, Plan};
use unhoard_app::removal::{LostCopies, NoArchive, Released, RemovalConsent, RemovalEngine};
use unhoard_archive::Error;
use unhoard_core::scan::{Progress, ScanOutcome};
use unhoard_core::tree::{NodeId, Tree};

use unhoard_dupes::Group;

use crate::act::{
    Operated, Receipt, SecondReview, WinPlatform, delete_for_good, disk_path, estimate_zip_at,
    free, left_without_copy, no_archive, operate, unopenable_in,
};
use crate::volume::volume_of;

pub struct WindowsActions;

impl WindowsActions {
    pub fn platform(root: &Path, scan: &ScanOutcome) -> io::Result<WinPlatform> {
        WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method)
    }
}

impl RemovalEngine for WindowsActions {
    type Platform = WinPlatform;
    type Receipt = Receipt;
    type Operated = Operated<Receipt>;
    type Second<'t> = SecondReview<'t>;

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

    fn left_without_copy_by(
        &self,
        platform: &WinPlatform,
        plan: &Plan<'_>,
        groups: &[Group],
    ) -> io::Result<Vec<usize>> {
        left_without_copy(platform, plan, groups)
    }

    fn finds_again(&self, platform: &WinPlatform) -> bool {
        platform.finds_again_in_bin()
    }

    fn has_bin(&self, platform: &WinPlatform) -> bool {
        platform.has_bin()
    }

    fn archive(&self, operated: &Operated<Receipt>, item: &[&[u8]]) -> Option<PathBuf> {
        operated.archive(item)
    }

    fn operate(
        &self,
        platform: &WinPlatform,
        plan: &Plan<'_>,
        kept_copies: &[Group],
        _consent: RemovalConsent,
        progress: &Progress,
    ) -> io::Result<Operated<Receipt>> {
        operate(platform, plan, kept_copies, progress)
    }

    fn outcome<'o>(&self, operated: &'o Operated<Receipt>) -> &'o Outcome<Receipt> {
        operated.outcome()
    }

    fn free(
        &self,
        platform: &WinPlatform,
        operated: Operated<Receipt>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> Released<Operated<Receipt>> {
        free(platform, operated, consent, progress)
    }

    fn review_again<'t>(
        &self,
        operated: &Operated<Receipt>,
        guard: &Guard<'t>,
        platform: &WinPlatform,
        chosen: &[usize],
        progress: &Progress,
    ) -> io::Result<SecondReview<'t>> {
        operated.review_again(guard, platform, chosen, progress)
    }

    fn plan<'s, 't>(&self, second: &'s Self::Second<'t>) -> &'s FinalPlan<'t> {
        second.plan()
    }

    fn left_without_copy(&self, second: &SecondReview<'_>) -> Vec<LostCopies> {
        second.left_without_copy()
    }

    fn delete_for_good(
        &self,
        platform: &WinPlatform,
        second: SecondReview<'_>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> io::Result<Outcome<Receipt>> {
        delete_for_good(platform, second, consent, progress)
    }
}
