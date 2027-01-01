//! The search for duplicates in a scan of the window.

use gigasift_app::display::printable;
use gigasift_app::duplicates::{Finder, SearchNotes, Sought};
use gigasift_app::host::{HostError, OpenedScan};
use gigasift_app::settings::Limits;
use gigasift_core::scan::Progress;
use gigasift_core::tree::NodeId;
use gigasift_dupes::{Options, Report};

use crate::act::{DupeSource, WinPlatform};
use crate::app_suggest::ScannedRoot;
use crate::duplicates::{Grounds, NotSearched, search};
use crate::fingerprints::Fingerprints;

/// Leaves everything that can wait for a disk to the thread that looks for duplicates.
pub(crate) struct WinFinder {
    pub root: Option<ScannedRoot>,
    pub saved: Option<Fingerprints>,
}

impl Finder for WinFinder {
    fn find(
        &self,
        scan: &OpenedScan,
        within: Option<NodeId>,
        limits: &Limits,
        progress: &Progress,
    ) -> Result<Sought, HostError> {
        let outcome = scan.outcome.as_ref().ok_or(HostError::NotFound)?;
        let tree = &outcome.tree;
        let root = &ScannedRoot::still_there(self.root.as_ref(), tree)?.path;
        let failed = |why: String| HostError::ReadFailed(printable(&why));
        let grounds = match Grounds::of(tree, root) {
            Ok(grounds) => grounds.leaving_out(&limits.ignored),
            Err(NotSearched::Places(error)) => return Err(failed(error.to_string())),
            Err(NotSearched::LeftOut(_)) => return Ok(nothing_searched()),
        };
        if within.is_some_and(|folder| grounds.leaves_out(tree, folder)) {
            return Ok(nothing_searched());
        }
        let volume_id = outcome.meta.volume_id;
        let platform = WinPlatform::new(root, tree, volume_id, outcome.method)
            .map_err(|error| failed(error.to_string()))?;
        let options = Options {
            within,
            min_size: limits.duplicate_bytes,
            ..grounds.options(&outcome.unreadable_folders)
        };
        let source = DupeSource::new(&platform, tree);
        let saved = self.saved.as_ref();
        let searched = search(tree, &source, &options, saved, volume_id, progress);
        Ok(Sought {
            report: searched.report,
            kept: searched.kept,
            notes: SearchNotes {
                nothing_searched: false,
                data_of_programs: grounds.left_out_place,
                internals_left_out: grounds.internals_left_out,
                not_kept: searched.unsaved.is_some(),
                ..SearchNotes::default()
            },
        })
    }
}

fn nothing_searched() -> Sought {
    Sought {
        report: Some(Report::default()),
        kept: false,
        notes: SearchNotes {
            nothing_searched: true,
            ..SearchNotes::default()
        },
    }
}
