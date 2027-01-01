//! Compression in place of files that do not exist. Nothing is read from a disk or written to it.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use gigasift_actions::{
    InPlaceItem, InPlaceOutcome, InPlacePlan, InPlaceStop, Left, Place, Resized, Way,
};
use gigasift_app::host::{OpenedScan, ScanTarget};
use gigasift_app::shrink::{ShrinkError, Shrinker};
use gigasift_core::{
    change::{Change, OwnedLink, OwnedRecord},
    scan::Progress,
    tree::{NodeId, Tree},
};

/// What was done to each disk of the demo, for the next scan.
pub type Edits = Arc<Mutex<Vec<(ScanTarget, Vec<Change>)>>>;

pub struct Demo {
    /// How long an estimate takes, and how long each tenth of the work.
    pub step: Duration,
    pub edits: Edits,
    /// Where each folder is a program.
    pub program_folders: Vec<String>,
}

/// What the file takes once it is as asked, if it is not so already.
fn resized(tree: &Tree, file: NodeId, way: Way) -> Option<u64> {
    let own = tree.own(file);
    match way {
        Way::Compress => (own.allocated >= own.logical).then(|| own.logical / 100 * 62),
        Way::Decompress => Some(own.logical),
    }
}

impl Demo {
    /// Returns whether it was stopped.
    fn pause(&self, stop: &Progress) -> bool {
        let mut left = self.step;
        while !left.is_zero() && !stop.is_cancelled() {
            let now = left.min(Duration::from_millis(20));
            thread::sleep(now);
            left -= now;
        }
        stop.is_cancelled()
    }
}

impl Shrinker for Demo {
    fn places(&self, _: &OpenedScan) -> Result<Vec<Place>, ShrinkError> {
        Ok(Vec::new())
    }

    fn program_folders(&self) -> Vec<String> {
        self.program_folders.clone()
    }

    fn free_space(&self) -> Option<u64> {
        Some(24 << 30)
    }

    fn expected(&self, plan: &InPlacePlan<'_>, item: &InPlaceItem, stop: &Progress) -> Option<u64> {
        let tree = plan.tree();
        let files = item.files.iter();
        let sizes = files.map(|&file| {
            resized(tree, file, plan.way()).unwrap_or_else(|| tree.own(file).allocated)
        });
        let expected = sizes.sum();
        (!self.pause(stop)).then_some(expected)
    }

    fn carry_out(
        &self,
        scan: &OpenedScan,
        plan: &InPlacePlan<'_>,
        progress: &Progress,
    ) -> Result<InPlaceOutcome, ShrinkError> {
        let tree = plan.tree();
        let whole = plan.items().iter().map(|item| item.logical).sum();
        progress.set_bytes_total(whole);
        let mut outcome = InPlaceOutcome {
            results: Vec::new(),
            stopped: None,
        };
        let mut changes = Vec::new();
        for item in plan.items() {
            let mut done = Resized {
                left: item.left.clone(),
                ..Resized::default()
            };
            for (reached, &file) in item.files.iter().enumerate() {
                let own = tree.own(file);
                for _ in 0..10 {
                    if self.pause(progress) {
                        outcome.stopped = Some(InPlaceStop::Cancelled);
                        break;
                    }
                    progress.add_bytes(own.logical / 10);
                }
                if outcome.stopped.is_some() {
                    done.not_reached = (item.files.len() - reached) as u64;
                    break;
                }
                let Some(after) = resized(tree, file, plan.way()) else {
                    *done.left.entry(Left::Already).or_default() += 1;
                    continue;
                };
                done.files += 1;
                done.before += own.allocated;
                done.after += after;
                changes.push(changed(tree, file, after));
            }
            outcome.results.push(done);
        }
        let mut edits = self.edits.lock().unwrap();
        edits.push((scan.target.clone(), changes));
        Ok(outcome)
    }
}

fn changed(tree: &Tree, file: NodeId, allocated: u64) -> Change {
    let id = tree.file_id(file);
    let names = tree.nodes_of(id).into_iter();
    let links = names.filter_map(|name| {
        Some(OwnedLink {
            parent_id: tree.file_id(tree.parent(name)?),
            name: tree.name(name).to_vec(),
        })
    });
    let own = tree.own(file);
    Change::Set(OwnedRecord {
        file_id: id,
        links: links.collect(),
        logical: own.logical,
        allocated,
        modified: 1_589_448_600,
        flags: tree.flags(file),
    })
}
