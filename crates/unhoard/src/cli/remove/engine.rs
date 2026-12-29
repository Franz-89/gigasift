//! What a removal asks of `unhoard-win`: the calls alone, so that tests can answer them. Which is
//! made, and what follows from its answer, is decided by whoever makes it.

use std::io;
use std::path::{Path, PathBuf};

use unhoard_actions::{FinalPlan, Freeing, Guard, Irrevocable, Outcome, Plan, Stop};
use unhoard_core::scan::{Method, Progress, ScanError, ScanOutcome};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::Group;
use unhoard_win::act::places::{PlacesError, Protected, protected_places};
use unhoard_win::act::{
    LostCopies, NoArchive, Operated, Receipt, SecondReview, WinPlatform, delete_for_good,
    disk_path, estimate_zip, free, left_without_copy, no_archive, operate,
};
use unhoard_win::locate::{Located, roots};
use unhoard_win::scanner::{Target, method_for};
use unhoard_win::store::{Opened, Store, open_unsaved};
use unhoard_win::volume::{Volume, is_elevated, volume_of};

use crate::words;

/// What became of what was in the Bin, as in [`unhoard_win::act::Released`].
pub struct Freed<O> {
    pub results: Vec<Freeing>,
    pub freed: u64,
    pub stopped: Option<Stop>,
    /// Why something of an item stayed, as its zip does not have it: where the item was, and that.
    pub lacking: Vec<(Vec<Vec<u8>>, String)>,
    pub left: O,
}

/// Each does what the function of the same name does.
pub trait Engine {
    /// The disk that one tree was scanned from.
    type Platform;
    type Receipt;
    /// What an operation did, for the steps that can follow it.
    type Operated;
    type Second<'t>;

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

    fn left_without_copy_by(
        &self,
        platform: &Self::Platform,
        plan: &Plan<'_>,
        groups: &[Group],
    ) -> io::Result<Vec<usize>>;
    /// Where the node is on the disk, with every name as it is.
    fn disk_path(&self, tree: &Tree, node: NodeId) -> PathBuf;
    /// Whether something is at the path now.
    fn is_there(&self, path: &Path) -> bool;
    /// Why no zip is made of anything on the volume of this folder.
    fn no_archive(&self, folder: &Path) -> Option<NoArchive>;
    /// Whether what goes to the Bin from this disk can be found there again, to delete it.
    fn finds_again(&self, platform: &Self::Platform) -> bool;
    /// Whether anything of this disk can go to a Bin.
    fn has_bin(&self, platform: &Self::Platform) -> bool;
    /// The expected size of the zip of this folder of the tree.
    fn estimate(
        &self,
        tree: &Tree,
        node: NodeId,
        progress: &Progress,
    ) -> Result<u64, unhoard_archive::Error>;
    /// The zip made of the item with these names, as in [`Operated::archive`].
    fn archive(&self, operated: &Self::Operated, item: &[&[u8]]) -> Option<PathBuf>;

    fn operate(
        &self,
        platform: &Self::Platform,
        plan: &Plan<'_>,
        kept_copies: &[Group],
        progress: &Progress,
    ) -> io::Result<Self::Operated>;
    fn outcome<'o>(&self, operated: &'o Self::Operated) -> &'o Outcome<Self::Receipt>;
    fn free(
        &self,
        platform: &Self::Platform,
        operated: Self::Operated,
        consent: Irrevocable,
        progress: &Progress,
    ) -> Freed<Self::Operated>;

    fn review_again<'t>(
        &self,
        operated: &Self::Operated,
        guard: &Guard<'t>,
        platform: &Self::Platform,
        chosen: &[usize],
        progress: &Progress,
    ) -> io::Result<Self::Second<'t>>;
    fn plan<'s, 't>(&self, second: &'s Self::Second<'t>) -> &'s FinalPlan<'t>;
    fn left_without_copy(&self, second: &Self::Second<'_>) -> Vec<LostCopies>;
    fn delete_for_good(
        &self,
        platform: &Self::Platform,
        second: Self::Second<'_>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> io::Result<Outcome<Self::Receipt>>;
}

/// This PC, with its Recycle Bin and the log of the user.
pub struct Windows;

impl Engine for Windows {
    type Platform = WinPlatform;
    type Receipt = Receipt;
    type Operated = Operated<Receipt>;
    type Second<'t> = SecondReview<'t>;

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

    fn left_without_copy_by(
        &self,
        platform: &WinPlatform,
        plan: &Plan<'_>,
        groups: &[Group],
    ) -> io::Result<Vec<usize>> {
        left_without_copy(platform, plan, groups)
    }

    fn disk_path(&self, tree: &Tree, node: NodeId) -> PathBuf {
        disk_path(&tree.path(node))
    }

    fn is_there(&self, path: &Path) -> bool {
        path.symlink_metadata().is_ok()
    }

    fn no_archive(&self, folder: &Path) -> Option<NoArchive> {
        // What cannot be looked at fails where it is read, which tells why.
        no_archive(folder).ok().flatten()
    }

    fn finds_again(&self, platform: &WinPlatform) -> bool {
        platform.finds_again_in_bin()
    }

    fn has_bin(&self, platform: &WinPlatform) -> bool {
        platform.has_bin()
    }

    fn estimate(
        &self,
        tree: &Tree,
        node: NodeId,
        progress: &Progress,
    ) -> Result<u64, unhoard_archive::Error> {
        let estimate = estimate_zip(&tree.path(node), progress)?;
        Ok(estimate.archive_bytes)
    }

    fn archive(&self, operated: &Operated<Receipt>, item: &[&[u8]]) -> Option<PathBuf> {
        operated.archive(item)
    }

    fn operate(
        &self,
        platform: &WinPlatform,
        plan: &Plan<'_>,
        kept_copies: &[Group],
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
    ) -> Freed<Operated<Receipt>> {
        let released = free(platform, operated, consent, progress);
        Freed {
            results: released.results,
            freed: released.freed,
            stopped: released.stopped,
            lacking: released.lacking,
            left: released.left,
        }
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
