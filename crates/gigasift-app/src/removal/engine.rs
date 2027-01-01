use std::io;
use std::path::{Path, PathBuf};

use gigasift_actions::{FinalPlan, Guard, Irrevocable, Outcome, Plan};
use gigasift_archive::Error;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::Group;

use super::{LostCopies, Released, RemovalConsent};
use crate::text::{Locale, TextKey, text};

/// Why no archive is made of anything on a volume.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoArchive {
    /// It is, or may be, on another computer: a server may answer the time of the last change
    /// with that of the last write, and has no Bin for the original either.
    Network,
    /// The disk keeps no time of the last change.
    NoChangeTime,
}

/// Platform services for removal reviews and actions.
pub trait RemovalEngine {
    type Platform;
    type Receipt;
    type Operated;
    type Second<'t>;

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

    fn left_without_copy_by(
        &self,
        platform: &Self::Platform,
        plan: &Plan<'_>,
        groups: &[Group],
    ) -> io::Result<Vec<usize>>;
    /// Whether what goes to the Bin from this disk can be found there again, to delete it.
    fn finds_again(&self, platform: &Self::Platform) -> bool;
    /// Whether anything of this disk can go to a Bin.
    fn has_bin(&self, platform: &Self::Platform) -> bool;
    /// The published archive of this item, even if the original stayed.
    fn archive(&self, operated: &Self::Operated, item: &[&[u8]]) -> Option<PathBuf>;
    fn temporary_zip<'o>(
        &self,
        _operated: &'o Self::Operated,
        _item: usize,
    ) -> Option<&'o [Vec<u8>]> {
        None
    }
    fn explain_refusal(
        &self,
        _locale: Locale,
        _error: &(dyn std::error::Error + 'static),
    ) -> Option<String> {
        None
    }
    fn explain_start_error(&self, locale: Locale, _error: &io::Error) -> (String, bool) {
        (
            text(locale, TextKey::ReviewError(super::RemovalError::Failed)),
            false,
        )
    }
    fn journal_finish_error<'o>(&self, _operated: &'o Self::Operated) -> Option<&'o io::Error> {
        None
    }

    fn operate(
        &self,
        platform: &Self::Platform,
        plan: &Plan<'_>,
        groups: &[Group],
        consent: RemovalConsent,
        progress: &Progress,
    ) -> io::Result<Self::Operated>;
    fn outcome<'o>(&self, operated: &'o Self::Operated) -> &'o Outcome<Self::Receipt>;

    fn free(
        &self,
        platform: &Self::Platform,
        operated: Self::Operated,
        consent: Irrevocable,
        progress: &Progress,
    ) -> Released<Self::Operated>;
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
