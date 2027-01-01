//! What the rules ask of the disk, put to it until nothing new comes up.

mod seek;
mod shrinks;

use std::cmp::Reverse;
use std::collections::HashSet;
use std::time::{Duration, Instant};

use gigasift_core::tree::{NodeId, Tree};
use gigasift_rules::{Answer, Level, Outcome, Question, Suggestion};

pub(crate) use seek::{Found, Looking, NoSuggester, Seen, Shown, advise, run};
pub use seek::{
    SeekStep, SuggestId, Suggested, Suggester, SuggestionFacts, SuggestionPage, SuggestionRow,
    SuggestionSummary, Suggestions,
};
pub use shrinks::{SHRINKS, ShrinkSums, ToCompress};

/// How long all the questions about use may take together, from the first one.
const IN_USE_TIME: Duration = Duration::from_secs(30);
/// And how long the estimates of the zips may take together: past it, the one that is running
/// is given up and no further one begins.
const ZIP_TIME: Duration = Duration::from_secs(60);

/// What the rules say once nothing more is to be asked.
pub struct Settled {
    pub outcome: Outcome,
    /// The folders that could have been zipped and were not estimated.
    pub not_estimated: usize,
}

/// A question told apart from the others.
fn key(question: &Question) -> (u8, NodeId, Vec<NodeId>) {
    match question {
        &Question::InUse(node) => (0, node, Vec::new()),
        &Question::Versioned(folder) => (1, folder, Vec::new()),
        Question::ZipSaving { folder, without } => (2, *folder, without.clone()),
    }
}

/// The bytes that asking about the use of `node` may settle, for each entry to be asked about.
fn worth(tree: &Tree, node: NodeId) -> u64 {
    let totals = tree.totals(node);
    totals.allocated / totals.files.saturating_add(totals.dirs).max(1)
}

/// The entry a question is about.
fn subject(question: &Question) -> NodeId {
    match *question {
        Question::InUse(node) | Question::Versioned(node) => node,
        Question::ZipSaving { folder, .. } => folder,
    }
}

pub fn largest_first(tree: &Tree, nodes: &[NodeId]) -> Vec<NodeId> {
    let mut nodes = nodes.to_vec();
    nodes.sort_by_key(|&node| Reverse(tree.totals(node).allocated));
    nodes
}

/// How far the estimates of the zips have got.
#[derive(Default)]
pub struct ZipCount {
    seen: HashSet<NodeId>,
    begun: usize,
}

impl ZipCount {
    pub fn seen(&mut self, questions: &[Question]) {
        // One without an answer is asked for again, and is still one.
        self.seen
            .extend(questions.iter().filter_map(|question| match question {
                Question::ZipSaving { folder, .. } => Some(*folder),
                _ => None,
            }));
    }

    /// Which one begins, and out of how many.
    pub fn begin(&mut self) -> (usize, usize) {
        self.begun += 1;
        (self.begun, self.seen.len())
    }
}

/// Answers what the rules ask until there is nothing new. `None` if stopped.
pub fn settle(
    tree: &Tree,
    suggest: impl Fn(&[Answer]) -> Outcome,
    mut in_use: impl FnMut(&[NodeId], Instant) -> Vec<Answer>,
    mut answer: impl FnMut(&Question, Option<Instant>) -> Option<Answer>,
    now: impl Fn() -> Instant,
    stopped: impl Fn() -> bool,
) -> Option<Settled> {
    let mut answers = Vec::new();
    let mut asked = HashSet::new();
    let mut in_use_until = None;
    let mut zips_until = None;
    let mut not_estimated = 0;
    let mut outcome = suggest(&answers);
    loop {
        if stopped() {
            return None;
        }
        let new: Vec<&Question> = outcome
            .questions
            .iter()
            .filter(|&question| !asked.contains(&key(question)))
            .collect();
        // A zip leaves out what the other answers have settled, so it is estimated after them.
        let (zips, mut batch): (Vec<_>, Vec<_>) = new
            .into_iter()
            .partition(|question| matches!(question, Question::ZipSaving { .. }));
        if batch.is_empty() {
            batch = zips;
        }
        if batch.is_empty() {
            return Some(Settled {
                outcome,
                not_estimated,
            });
        }
        batch.sort_by_key(|&question| Reverse(tree.totals(subject(question)).allocated));
        let before = answers.len();
        let mut used = Vec::new();
        for question in batch {
            if stopped() {
                return None;
            }
            asked.insert(key(question));
            match *question {
                Question::InUse(node) => used.push(node),
                Question::ZipSaving { .. } => {
                    let until = *zips_until.get_or_insert_with(|| now() + ZIP_TIME);
                    let found = (now() < until)
                        .then(|| answer(question, Some(until)))
                        .flatten();
                    // Not begun, or cut short.
                    if found.is_none() && now() >= until {
                        not_estimated += 1;
                    }
                    answers.extend(found);
                }
                // Git has no time of its own.
                Question::Versioned(_) => answers.extend(answer(question, None)),
            }
        }
        if !used.is_empty() {
            // So that many small entries do not take the time of a few large ones.
            used.sort_by_key(|&node| Reverse(worth(tree, node)));
            let until = *in_use_until.get_or_insert_with(|| now() + IN_USE_TIME);
            answers.extend(in_use(&used, until));
        }
        // The rules take seconds on a large volume.
        if stopped() {
            return None;
        }
        // The same answers would only bring the same questions back.
        if answers.len() > before {
            outcome = suggest(&answers);
        }
    }
}

/// The sum of what is proposed at a level.
pub fn sum(suggestions: &[Suggestion], level: Level) -> u64 {
    suggestions
        .iter()
        .filter(|suggestion| suggestion.level == level)
        .fold(0, |sum, suggestion| sum.saturating_add(suggestion.bytes))
}

#[cfg(test)]
mod tests;
