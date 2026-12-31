//! Shared removal reviews, execution and outcomes.

use unhoard_actions::{Action, FinalPlan, Item, ItemWarning, Lost, Plan, Reason, Shared};
use unhoard_core::record::Flags;
use unhoard_core::scan::{Method, ScanOutcome};
use unhoard_core::tree::{NodeId, Tree};

mod engine;
mod execute;
mod result;
mod zip;

pub use engine::{NoArchive, RemovalEngine};
pub use execute::{
    ExecutedReview, LostCopies, PreparedFinal, PublishedArchive, Released, RemovalConsent,
    execute_final, execute_review, review_set_aside,
};
pub use result::{ItemFate, RemovalLocation, RemovalResult, item_status};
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

pub struct ItemDescription {
    pub path: Path,
    pub action: Action,
    pub space: u64,
    pub files: Option<u64>,
    pub warnings: Vec<ItemWarning>,
    pub is_directory: bool,
}

pub fn describe_plan(plan: &Plan<'_>, all_names: bool) -> PlanDescription {
    let tree = plan.tree();
    let path = |node| tree.path(node).into_iter().map(<[u8]>::to_vec).collect();
    let items = plan
        .items()
        .iter()
        .map(|item| describe_item(tree, item))
        .collect();
    let included = plan
        .included()
        .iter()
        .map(|held| (path(held.node), held.item))
        .collect();
    let refused = plan
        .refused()
        .iter()
        .map(|refused| {
            (
                tree.contains(refused.node).then(|| path(refused.node)),
                refused.reason,
            )
        })
        .collect();
    // Not `plan.space()`, which has the zips taken off.
    let gross_space = plan
        .items()
        .iter()
        .map(|item| item.space)
        .chain(plan.shared().iter().map(|group| group.allocated))
        .fold(0, u64::saturating_add);

    PlanDescription {
        items,
        included,
        refused,
        shared: plan.shared().to_vec(),
        gross_space,
        net_space: plan.space(),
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
        path: tree
            .path(item.node)
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect(),
        action: item.action,
        space: item.space,
        files,
        warnings: item.warnings.clone(),
        is_directory: files.is_some() && tree.flags(item.node).contains(Flags::DIRECTORY),
    }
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
