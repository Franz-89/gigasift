//! Compresses files where they are for the window, in what it has scanned.

use gigasift_actions::{InPlaceItem, InPlaceOutcome, InPlacePlan, Place};
use gigasift_app::display::printable;
use gigasift_app::host::OpenedScan;
use gigasift_app::shrink::{ShrinkError, Shrinker};
use gigasift_archive::Platform as _;
use gigasift_core::scan::{Progress, ScanOutcome};

use crate::act::{
    ArchivePlatform, NotBegun, estimate_item, operate_in_place, places::protected_places,
};
use crate::app_actions::WindowsActions;
use crate::app_suggest::ScannedRoot;
use crate::programs::program_folders;

/// Leaves everything that can wait for a disk to the thread that compresses.
pub(crate) struct WinShrinker(pub Option<ScannedRoot>);

impl WinShrinker {
    fn root<'s>(
        &'s self,
        scan: &'s OpenedScan,
    ) -> Result<(&'s ScannedRoot, &'s ScanOutcome), ShrinkError> {
        let outcome = scan.outcome.as_ref().ok_or(ShrinkError::Changed)?;
        let root = ScannedRoot::still_there(self.0.as_ref(), &outcome.tree)
            .map_err(|_| ShrinkError::Changed)?;
        Ok((root, outcome))
    }
}

impl Shrinker for WinShrinker {
    fn places(&self, scan: &OpenedScan) -> Result<Vec<Place>, ShrinkError> {
        let (root, outcome) = self.root(scan)?;
        let places = protected_places(&outcome.tree, &root.path)
            .map_err(|error| ShrinkError::System(printable(&error.to_string())))?;
        Ok(places.places)
    }

    fn program_folders(&self) -> Vec<String> {
        program_folders()
    }

    fn free_space(&self) -> Option<u64> {
        ArchivePlatform.free_space(&self.0.as_ref()?.path).ok()
    }

    fn expected(&self, plan: &InPlacePlan<'_>, item: &InPlaceItem, stop: &Progress) -> Option<u64> {
        estimate_item(plan, item, stop)
    }

    fn carry_out(
        &self,
        scan: &OpenedScan,
        plan: &InPlacePlan<'_>,
        progress: &Progress,
    ) -> Result<InPlaceOutcome, ShrinkError> {
        let (root, outcome) = self.root(scan)?;
        let platform = WindowsActions::platform(&root.path, outcome)
            .ok()
            .filter(|platform| platform.root_mark() == root.mark)
            .ok_or(ShrinkError::Changed)?;
        operate_in_place(&platform, plan, progress).map_err(|error| match NotBegun::of(&error) {
            Some(NotBegun::Log(why)) => ShrinkError::NoLog(printable(&why.to_string())),
            Some(_) => ShrinkError::Changed,
            None => ShrinkError::System(printable(&error.to_string())),
        })
    }
}
