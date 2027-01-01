//! Files compressed where they are, and brought back: the estimate, the question and the work, on
//! a thread of their own beside everything else.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

pub use gigasift_actions::Way;
use gigasift_actions::{
    InPlaceItem, InPlaceOutcome, InPlacePlan, InPlaceStop, LeftFiles, Place, ROOM_TO_LEAVE,
    Resized, Unfit,
};
use gigasift_core::scan::Progress;
use gigasift_core::tree::NodeId;

use crate::host::{OpenedScan, ScanTarget};
use crate::rows::RowKey;
use crate::suggest::SuggestId;

pub mod advice;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ShrinkId(pub(crate) u64);

/// What the user has chosen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToShrink {
    Row(RowKey),
    /// By their full paths. Those that are not in the scan are left out.
    Folders(Vec<String>),
    /// What a search for suggestions found worth it: one of them, or all. They are not
    /// estimated again.
    Advised {
        id: SuggestId,
        number: Option<u32>,
    },
}

/// Why nothing was done.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShrinkError {
    /// None of it is in the scan.
    NotFound,
    /// It is not as it was scanned, or as it was shown.
    Changed,
    /// To bring the files back takes more than is free.
    NoRoom { free: u64, needed: u64 },
    /// The log of operations cannot be written.
    NoLog(String),
    /// What the system said.
    System(String),
    /// The work broke off, and what became of it is not known.
    Broken,
}

/// The disk of one scan, if its files can be compressed where they are. Used on a thread of its
/// own.
pub trait Shrinker: Send {
    /// What is protected there now.
    fn places(&self, scan: &OpenedScan) -> Result<Vec<Place>, ShrinkError>;

    /// The full paths of the folders that hold a program in each of theirs.
    fn program_folders(&self) -> Vec<String> {
        Vec::new()
    }

    /// What is free there, if that can be told.
    fn free_space(&self) -> Option<u64>;

    /// What the files of an item would take if compressed. It only reads. `None` if cancelled.
    fn expected(&self, plan: &InPlacePlan<'_>, item: &InPlaceItem, stop: &Progress) -> Option<u64>;

    /// Carries out the plan and writes it in the log of operations.
    fn carry_out(
        &self,
        scan: &OpenedScan,
        plan: &InPlacePlan<'_>,
        progress: &Progress,
    ) -> Result<InPlaceOutcome, ShrinkError>;
}

/// One folder or file of the question.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Offered {
    pub path: String,
    /// How many files would be changed.
    pub files: u64,
    /// What they take now, and what they would take.
    pub before: u64,
    pub expected: u64,
    pub left: LeftFiles,
}

/// What the user is asked about.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Offer {
    pub folders: Vec<Offered>,
    pub refused: Vec<(String, Unfit)>,
}

impl Offer {
    /// What the files take now, and what they would take.
    pub fn sums(&self) -> (u64, u64) {
        let folders = self.folders.iter();
        folders.fold((0, 0), |(before, expected), folder| {
            (before + folder.before, expected + folder.expected)
        })
    }

    /// Whether there is anything to do that is worth it.
    pub fn is_worth_it(&self, way: Way) -> bool {
        let (before, expected) = self.sums();
        self.folders.iter().any(|folder| folder.files > 0)
            && (way == Way::Decompress || expected < before)
    }
}

/// Why it ended before the last file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Halt {
    Cancelled,
    NoRoom,
    Log(String),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Shrunk {
    /// Each folder with what became of it.
    pub folders: Vec<(String, Resized)>,
    pub halt: Option<Halt>,
}

impl Shrunk {
    /// What the files took, and what they take now.
    pub fn sums(&self) -> (u64, u64) {
        let folders = self.folders.iter();
        folders.fold((0, 0), |(before, after), (_, done)| {
            (before + done.before, after + done.after)
        })
    }

    pub fn files(&self) -> u64 {
        self.folders.iter().map(|(_, done)| done.files).sum()
    }

    pub fn not_reached(&self) -> u64 {
        self.folders.iter().map(|(_, done)| done.not_reached).sum()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Stage {
    Estimating,
    Asking(Offer),
    /// How much of the files it went through, of all of them.
    Working {
        done: u64,
        total: u64,
        stopping: bool,
    },
    Ended(Result<Shrunk, ShrinkError>),
}

/// The one that is going on or waits for the user.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Shrinking {
    pub id: ShrinkId,
    pub way: Way,
    /// What the user knows it by: the name of a folder or of a program.
    pub name: String,
    pub stage: Stage,
    /// What was scanned when it began.
    pub target: Option<ScanTarget>,
}

impl Shrinking {
    /// What is left is to see how it went.
    pub fn has_ended(&self) -> bool {
        matches!(self.stage, Stage::Ended(_))
    }

    /// Files are being changed now.
    pub fn is_working(&self) -> bool {
        matches!(self.stage, Stage::Working { .. })
    }

    /// The user can say yes.
    pub fn can_start(&self) -> bool {
        matches!(&self.stage, Stage::Asking(offer) if offer.is_worth_it(self.way))
    }
}

/// What was chosen, with the paths to show.
pub(crate) type Chosen = Arc<[(NodeId, String)]>;

/// Of what was chosen, what is no longer as it was scanned, or has nothing left to do.
pub(crate) fn gone_through(chosen: &Chosen, done: &Shrunk) -> Vec<NodeId> {
    let paths = paths(chosen);
    let through = done.folders.iter();
    let through = through.filter(|(_, done)| done.files > 0 || done.not_reached == 0);
    let through: HashSet<&String> = through.map(|(path, _)| path).collect();
    let nodes = paths.into_iter();
    nodes
        .filter(|(_, path)| through.contains(path))
        .map(|(node, _)| node)
        .collect()
}

fn plan<'t>(
    shrinker: &dyn Shrinker,
    scan: &'t OpenedScan,
    way: Way,
    chosen: &Chosen,
) -> Result<InPlacePlan<'t>, ShrinkError> {
    let tree = &scan.outcome.as_ref().ok_or(ShrinkError::Changed)?.tree;
    let places = shrinker.places(scan)?;
    let nodes: Vec<_> = chosen.iter().map(|&(node, _)| node).collect();
    InPlacePlan::new(tree, &places, way, &nodes).map_err(|_| ShrinkError::Changed)
}

fn paths(chosen: &Chosen) -> HashMap<NodeId, &String> {
    chosen.iter().map(|(node, path)| (*node, path)).collect()
}

/// What to ask the user. `None` if cancelled.
pub(crate) fn offer(
    shrinker: &dyn Shrinker,
    scan: &OpenedScan,
    way: Way,
    chosen: &Chosen,
    stop: &Progress,
) -> Result<Option<Offer>, ShrinkError> {
    let plan = plan(shrinker, scan, way, chosen)?;
    if way == Way::Decompress
        && plan.growth() > 0
        && let Some(free) = shrinker.free_space()
    {
        let needed = plan.growth().saturating_add(ROOM_TO_LEAVE);
        if free < needed {
            return Err(ShrinkError::NoRoom { free, needed });
        }
    }
    let paths = paths(chosen);
    let refused = plan.refused().iter();
    let mut offer = Offer {
        folders: Vec::new(),
        refused: refused
            .map(|(node, why)| (paths[node].clone(), *why))
            .collect(),
    };
    for item in plan.items() {
        let expected = match way {
            Way::Decompress => item.logical,
            Way::Compress => match shrinker.expected(&plan, item, stop) {
                Some(expected) => expected.min(item.allocated),
                None => return Ok(None),
            },
        };
        offer.folders.push(Offered {
            path: paths[&item.node].clone(),
            files: item.files.len() as u64,
            before: item.allocated,
            expected,
            left: item.left.clone(),
        });
    }
    Ok((!stop.is_cancelled()).then_some(offer))
}

/// Does it. `tell` is called now and then with how far it is.
pub(crate) fn carry_out(
    shrinker: &dyn Shrinker,
    scan: &OpenedScan,
    way: Way,
    chosen: &Chosen,
    progress: &Progress,
    tell: impl FnOnce(&AtomicBool) + Send,
) -> Result<Shrunk, ShrinkError> {
    let plan = plan(shrinker, scan, way, chosen)?;
    let done = AtomicBool::new(false);
    let outcome = thread::scope(|scope| {
        let watcher = scope.spawn(|| tell(&done));
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            shrinker.carry_out(scan, &plan, progress)
        }));
        done.store(true, Ordering::Release);
        watcher.thread().unpark();
        outcome.unwrap_or(Err(ShrinkError::Broken))
    })?;
    let paths = paths(chosen);
    let items = plan.items().iter().map(|item| paths[&item.node].clone());
    Ok(Shrunk {
        folders: items.zip(outcome.results).collect(),
        halt: outcome.stopped.map(|stop| match stop {
            InPlaceStop::Cancelled => Halt::Cancelled,
            InPlaceStop::NoRoom => Halt::NoRoom,
            InPlaceStop::Ledger { error, .. } => Halt::Log(error.to_string()),
        }),
    })
}
