//! Data for reviewing a removal before it runs.

use unhoard_actions::{Action, ItemWarning, Plan, Reason, Shared};
use unhoard_core::record::Flags;
use unhoard_core::scan::{Method, ScanOutcome};
use unhoard_core::tree::{NodeId, Tree};

mod engine;
mod zip;

pub use engine::{NoArchive, RemovalEngine};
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
        .map(|item| {
            let files = file_count(tree, item.node);
            ItemDescription {
                path: path(item.node),
                action: item.action,
                space: item.space,
                files,
                warnings: item.warnings.clone(),
                is_directory: files.is_some() && tree.flags(item.node).contains(Flags::DIRECTORY),
            }
        })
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
