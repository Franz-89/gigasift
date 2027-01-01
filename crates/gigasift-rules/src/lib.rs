//! Says what is worth deleting or compressing. It reads nothing from the disk and deletes nothing.
//!
//! What only the disk can tell comes back as [`Question`]s. The caller answers
//! them and asks again, until nothing is left to ask:
//!
//! ```
//! use gigasift_core::record::{Flags, Link, Record};
//! use gigasift_core::tree::TreeBuilder;
//! use gigasift_rules::{Answer, Facts, Outcome, Question, Thresholds, suggest};
//!
//! // A volume with one folder of old data.
//! let mut builder = TreeBuilder::new(1, b"C:");
//! for (file_id, parent_id, name, bytes, flags) in [
//!     (2, 1, "old", 0, Flags::DIRECTORY),
//!     (3, 2, "data", 200 << 20, Flags::default()),
//! ] {
//!     builder.add(&Record {
//!         file_id,
//!         links: &[Link { parent_id, name: name.as_bytes() }],
//!         logical: bytes,
//!         allocated: bytes,
//!         modified: 0,
//!         flags,
//!     });
//! }
//! let tree = builder.finish();
//!
//! let mut answers = Vec::new();
//! let outcome: Outcome = loop {
//!     let outcome = suggest(
//!         &tree,
//!         &Facts {
//!             now: 100_000_000,
//!             thresholds: Thresholds::default(),
//!             cloud_drive: false,
//!             whole_volume: true,
//!             places: &[],
//!             running: None,
//!             ignored: &[],
//!             kept: &[],
//!             unreadable: &[],
//!             answers: &answers,
//!         },
//!     );
//!     if outcome.questions.is_empty() {
//!         break outcome;
//!     }
//!     // Every question must get an answer, or the loop would not end.
//!     for question in outcome.questions {
//!         answers.push(match question {
//!             Question::InUse(node) => Answer::InUse(node, false),
//!             Question::Versioned(node) => Answer::Versioned(node, false),
//!             // Estimate the archive here, leaving out `without`.
//!             Question::ZipSaving { folder, .. } => Answer::ZipSaving {
//!                 folder,
//!                 archive_bytes: 50 << 20,
//!             },
//!         });
//!     }
//! };
//! assert_eq!(outcome.suggestions[0].bytes, 150 << 20);
//! ```

mod claims;
mod engine;
mod index;
mod pattern;
mod projects;
mod rules;
mod still;
mod system;
mod types;
mod user;

pub use projects::project_internals;
pub use types::{
    Action, Answer, Evidence, Facts, Level, Outcome, Place, PlaceKind, Question, RuleId,
    Suggestion, Thresholds,
};

use gigasift_core::tree::Tree;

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
