//! Shared removal reviews, execution and outcomes.

use std::io;
use std::path::PathBuf;

use gigasift_actions::{Action, FinalPlan, Item, ItemWarning, Loss, Lost, Plan, Reason, Shared};
use gigasift_archive::{ErrorKind, Refusals};
use gigasift_core::record::Flags;
use gigasift_core::scan::{Method, ScanOutcome};
use gigasift_core::tree::{NodeId, Tree};

use crate::Viewport;

mod engine;
mod execute;
mod follow_up;
mod result;
mod zip;

pub use engine::{NoArchive, RemovalEngine};
pub use execute::{
    ExecutedReview, LostCopies, PreparedFinal, PublishedArchive, Released, RemovalConsent,
    execute_final, execute_review, review_set_aside, run_window_removal,
};
pub use follow_up::{FinalItem, FollowUp, FollowUpDetails, ReviewKind, run_follow_up};
pub use result::{
    ItemFate, RemovalLocation, RemovalResult, ResultItem, ResultMessage, ResultPage, ResultSummary,
    ResultTitle, item_status,
};
pub use zip::{
    PreparedReview, RemovalMode, ReviewCancelled, ZipRefusal, ZipSpaceWarning, prepare,
    zip_space_needed, zip_space_warnings,
};

type Path = Vec<Vec<u8>>;

pub struct PlanDescription {
    pub items: Vec<ItemDescription>,
    /// Each path and the index of the item that includes it.
    pub included: Vec<(Path, usize)>,
    /// A refusal can lack a path if the requested node is absent from the tree.
    pub refused: Vec<(Option<Path>, Reason)>,
    pub shared: Vec<Shared>,
    pub gross_space: u64,
    pub net_space: u64,
    pub all_names: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ItemDescription {
    pub path: Path,
    pub action: Action,
    pub space: u64,
    pub files: Option<u64>,
    pub warnings: Vec<ItemWarning>,
    pub is_directory: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemovalError {
    Unavailable,
    Cancelled,
    SourceChanged,
    Failed,
}

/// Preparation data lent by the host while the worker serves the review.
pub struct ReviewDetails<'r, 't> {
    pub prepared: &'r PreparedReview<'t>,
    pub unopenable: &'r [NodeId],
    /// Duplicates of which no other copy would stay.
    pub last_copies: &'r [NodeId],
    pub zip_refusals: &'r [(NodeId, ZipRefusal)],
    pub all_names: bool,
    pub zip_space_warnings: &'r [ZipSpaceWarning],
}

/// One review of one scan. The serial is unique across workers in this process.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ReviewId {
    pub(crate) session: u64,
    pub(crate) generation: u64,
    pub(crate) serial: u64,
}

impl ReviewId {
    pub fn serial(self) -> u64 {
        self.serial
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewPage {
    pub id: ReviewId,
    pub kind: ReviewKind,
    pub first: u64,
    pub total: u64,
    pub actions: u64,
    pub rows: Vec<ReviewRow>,
    pub summary: ReviewSummary,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewSummary {
    pub gross_space: u64,
    pub net_space: u64,
    pub shared_groups: usize,
    pub all_names: bool,
    pub zip_space_warnings: Vec<ZipSpaceWarning>,
}

impl From<&ReviewDetails<'_, '_>> for ReviewSummary {
    fn from(review: &ReviewDetails<'_, '_>) -> Self {
        let plan = &review.prepared.plan;
        let (gross_space, net_space) = plan.space_totals();
        Self {
            gross_space,
            net_space,
            shared_groups: plan.shared().len(),
            all_names: review.all_names,
            zip_space_warnings: review.zip_space_warnings.to_vec(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReviewRow {
    Item {
        item: ItemDescription,
        zip_estimate: Option<Result<u64, ArchiveProblem>>,
    },
    Included {
        path: Path,
        in_item: Path,
    },
    Refused {
        path: Option<Path>,
        reason: ReviewRefusal,
    },
    Final(FinalItem),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReviewRefusal {
    Plan(Reason),
    Unopenable,
    /// A duplicate of which no other copy would stay.
    LastCopy,
    ZipVolume(NoArchive),
    ZipExists,
    ZipCannotKeep(ArchiveProblem),
    /// It is in the Bin, which does not tell where.
    NoReceipt,
    /// It is no longer as it was when the Bin did not take it.
    Lost(Loss),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ArchiveProblem {
    Refused(Refusals),
    Cancelled,
    InUse(PathBuf),
    Changed(PathBuf),
    NoSpace {
        needed: u64,
        free: u64,
    },
    DiskFull,
    Exists(PathBuf),
    Corrupt(PathBuf),
    Io {
        path: PathBuf,
        kind: io::ErrorKind,
        code: Option<i32>,
    },
}

impl From<&ErrorKind> for ArchiveProblem {
    fn from(kind: &ErrorKind) -> Self {
        match kind {
            ErrorKind::Refused(refusals) => Self::Refused(refusals.clone()),
            ErrorKind::Cancelled => Self::Cancelled,
            ErrorKind::InUse(path) => Self::InUse(path.clone()),
            ErrorKind::Changed(path) => Self::Changed(path.clone()),
            ErrorKind::NoSpace { needed, free } => Self::NoSpace {
                needed: *needed,
                free: *free,
            },
            ErrorKind::DiskFull => Self::DiskFull,
            ErrorKind::Exists(path) => Self::Exists(path.clone()),
            ErrorKind::Corrupt(path) => Self::Corrupt(path.clone()),
            ErrorKind::Io { path, source } => Self::Io {
                path: path.clone(),
                kind: source.kind(),
                code: source.raw_os_error(),
            },
        }
    }
}

impl From<&ZipRefusal> for ReviewRefusal {
    fn from(reason: &ZipRefusal) -> Self {
        match reason {
            ZipRefusal::Volume(why) => Self::ZipVolume(*why),
            ZipRefusal::Exists => Self::ZipExists,
            ZipRefusal::CannotKeep(error) => Self::ZipCannotKeep((&error.kind).into()),
        }
    }
}

impl ReviewPage {
    pub(crate) fn from_review(
        review: &ReviewDetails<'_, '_>,
        summary: &ReviewSummary,
        id: ReviewId,
        mode: RemovalMode,
        viewport: Viewport,
    ) -> Self {
        let plan = &review.prepared.plan;
        let items = plan.items();
        let included = plan.included();
        let refused = plan.refused();
        let total = (items.len()
            + included.len()
            + refused.len()
            + review.zip_refusals.len()
            + review.unopenable.len()
            + review.last_copies.len()) as u64;
        let count = Viewport {
            first: 0,
            ..viewport
        }
        .count(total);
        let first = viewport.first.min(total - count as u64);
        let tree = plan.tree();
        let rows = (first as usize..first as usize + count)
            .map(|index| {
                if index < items.len() {
                    let item = &items[index];
                    let zip_estimate = review.prepared.zip_estimate(item.node).map(|estimate| {
                        estimate
                            .as_ref()
                            .copied()
                            .map_err(|error| (&error.kind).into())
                    });
                    ReviewRow::Item {
                        item: describe_item(tree, item),
                        zip_estimate,
                    }
                } else if index < items.len() + included.len() {
                    let row = included[index - items.len()];
                    ReviewRow::Included {
                        path: describe_path(tree, row.node),
                        in_item: describe_path(tree, items[row.item].node),
                    }
                } else {
                    let index = index - items.len() - included.len();
                    let (node, reason) = if let Some(row) = refused.get(index) {
                        (row.node, ReviewRefusal::Plan(row.reason))
                    } else if let Some((node, reason)) =
                        review.zip_refusals.get(index - refused.len())
                    {
                        (*node, reason.into())
                    } else {
                        let index = index - refused.len() - review.zip_refusals.len();
                        match review.unopenable.get(index) {
                            Some(&node) => (node, ReviewRefusal::Unopenable),
                            None => (
                                review.last_copies[index - review.unopenable.len()],
                                ReviewRefusal::LastCopy,
                            ),
                        }
                    };
                    ReviewRow::Refused {
                        path: describe_existing_path(tree, node),
                        reason,
                    }
                }
            })
            .collect();
        Self {
            id,
            kind: mode.into(),
            first,
            total,
            actions: items.len() as u64,
            rows,
            summary: summary.clone(),
        }
    }
}

pub fn describe_plan(plan: &Plan<'_>, all_names: bool) -> PlanDescription {
    let tree = plan.tree();
    let items = plan
        .items()
        .iter()
        .map(|item| describe_item(tree, item))
        .collect();
    let included = plan
        .included()
        .iter()
        .map(|held| (describe_path(tree, held.node), held.item))
        .collect();
    let refused = plan
        .refused()
        .iter()
        .map(|refused| (describe_existing_path(tree, refused.node), refused.reason))
        .collect();
    let (gross_space, net_space) = plan.space_totals();

    PlanDescription {
        items,
        included,
        refused,
        shared: plan.shared().to_vec(),
        gross_space,
        net_space,
        all_names,
    }
}

pub struct FinalDescription {
    pub items: Vec<ItemDescription>,
    pub included: Vec<(Path, usize)>,
    pub refused: Vec<(Path, Reason)>,
    pub lost: Vec<Lost>,
    pub shared: Vec<Shared>,
    pub space: u64,
}

pub fn describe_final(plan: &FinalPlan<'_>) -> FinalDescription {
    let tree = plan.tree();
    let path = |node| tree.path(node).into_iter().map(<[u8]>::to_vec).collect();
    FinalDescription {
        items: plan
            .items()
            .iter()
            .map(|item| describe_item(tree, item))
            .collect(),
        included: plan
            .included()
            .iter()
            .map(|held| (path(held.node), held.item))
            .collect(),
        refused: plan
            .refused()
            .iter()
            .map(|refused| (path(refused.node), refused.reason))
            .collect(),
        lost: plan.lost().to_vec(),
        shared: plan.shared().to_vec(),
        space: plan.space(),
    }
}

fn describe_item(tree: &Tree, item: &Item) -> ItemDescription {
    let files = file_count(tree, item.node);
    ItemDescription {
        path: describe_path(tree, item.node),
        action: item.action,
        space: item.space,
        files,
        warnings: item.warnings.clone(),
        is_directory: files.is_some() && tree.flags(item.node).contains(Flags::DIRECTORY),
    }
}

fn describe_path(tree: &Tree, node: NodeId) -> Path {
    tree.path(node).into_iter().map(<[u8]>::to_vec).collect()
}

fn describe_existing_path(tree: &Tree, node: NodeId) -> Option<Path> {
    tree.contains(node).then(|| describe_path(tree, node))
}

/// Whether every name of a file here is known, so that what frees no space is not taken for
/// free: only the index has the names outside the folders that were asked for.
pub fn has_all_names(outcome: &ScanOutcome) -> bool {
    outcome.method == Method::FileIndex && outcome.unreadable == 0
}

pub fn file_count(tree: &Tree, node: NodeId) -> Option<u64> {
    let flags = tree.flags(node);
    if flags.contains(Flags::LINK) {
        None
    } else if flags.contains(Flags::DIRECTORY) {
        Some(tree.totals(node).files)
    } else {
        Some(1)
    }
}
