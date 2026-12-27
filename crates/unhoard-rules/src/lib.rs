//! Says what is worth deleting or compressing. It reads nothing from the disk and deletes nothing.

mod claims;
mod engine;
mod index;
mod pattern;
mod projects;
mod rules;
mod system;
mod types;
mod user;

pub use projects::project_internals;
pub use types::{
    Action, Answer, Evidence, Facts, Level, Outcome, Place, PlaceKind, Question, RuleId,
    Suggestion, Thresholds,
};

use unhoard_core::tree::Tree;

/// Everything worth cleaning up, and what must be read from the disk to find more.
pub fn suggest(tree: &Tree, facts: &Facts<'_>) -> Outcome {
    // A cloud service shown as a disk: deleting there deletes from the cloud.
    if facts.cloud_drive {
        return Outcome::default();
    }
    let mut run = engine::Run::new(tree, facts);
    for &entry in rules::TABLE {
        rules::apply(entry, &mut run);
    }
    run.finish()
}
