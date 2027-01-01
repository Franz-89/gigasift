//! What Windows tells the rules about a scan of the window.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gigasift_app::display::printable;
use gigasift_app::host::{HostError, OpenedScan};
use gigasift_app::settings::Limits;
use gigasift_app::suggest::{Suggester, SuggestionFacts};
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_rules::{Answer, Outcome, Question, suggest};

use crate::act::{WinPlatform, item::Mark, places::protected_places};
use crate::facts::Known;

/// The folder or volume of a scan, as it was found then.
#[derive(Clone)]
pub(crate) struct ScannedRoot {
    /// The number of its tree.
    pub tree: u64,
    pub mark: Mark,
    pub path: PathBuf,
}

impl ScannedRoot {
    /// The root that `tree` was scanned from, if that is still what is there. Otherwise what is
    /// read would be of another disk that has taken its letter.
    pub fn still_there<'a>(scanned: Option<&'a Self>, tree: &Tree) -> Result<&'a Self, HostError> {
        scanned
            .filter(|scanned| scanned.tree == tree.number())
            .filter(|scanned| WinPlatform::read_root_mark(&scanned.path).ok() == Some(scanned.mark))
            .ok_or(HostError::VolumeChanged)
    }
}

/// Leaves everything that can wait for a disk to the thread that looks for suggestions.
pub(crate) struct WinSuggester(pub Option<ScannedRoot>);

impl Suggester for WinSuggester {
    fn facts(
        &self,
        scan: &OpenedScan,
        limits: Limits,
        stop: Arc<Progress>,
    ) -> Result<Box<dyn SuggestionFacts>, HostError> {
        let outcome = scan.outcome.as_ref().ok_or(HostError::NotFound)?;
        let tree = &outcome.tree;
        let scanned = ScannedRoot::still_there(self.0.as_ref(), tree)?;
        let failed = |why: String| HostError::ReadFailed(printable(&why));
        let protected =
            protected_places(tree, &scanned.path).map_err(|error| failed(error.to_string()))?;
        let known = Known::of(tree, &scanned.path, &protected, &outcome.unreadable_folders)
            .map_err(|error| failed(error.to_string()))?
            .keeping_to(limits.rules, limits.ignored)
            .stopping_with(stop);
        Ok(Box::new(WinFacts {
            cloud_drive: protected.cloud_drive,
            known,
        }))
    }
}

struct WinFacts {
    cloud_drive: bool,
    known: Known,
}

impl SuggestionFacts for WinFacts {
    fn cloud_drive(&self) -> bool {
        self.cloud_drive
    }

    fn whole_volume(&self) -> bool {
        self.known.whole_volume()
    }

    fn suggest(&self, tree: &Tree, answers: &[Answer]) -> Outcome {
        self.known.with_facts(answers, |facts| suggest(tree, facts))
    }

    fn answers_in_use(&self, tree: &Tree, nodes: &[NodeId], until: Instant) -> Vec<Answer> {
        self.known.answers_in_use(tree, nodes, until)
    }

    fn answer(
        &self,
        tree: &Tree,
        question: &Question,
        until: Option<Instant>,
        counted: &Progress,
    ) -> Option<Answer> {
        // Only an estimate looks at the time, and it always has an end.
        let until = until.unwrap_or_else(Instant::now);
        self.known.answer_counted(tree, question, until, counted)
    }
}
