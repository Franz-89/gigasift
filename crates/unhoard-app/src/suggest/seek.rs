//! The search for suggestions, and what the window shows of it.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Instant;

use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_rules::{Action, Answer, Evidence, Level, Outcome, Question, RuleId};

use super::{Settled, ZipCount, largest_first, settle, sum};
use crate::Viewport;
use crate::display::display_name;
use crate::host::{Host, HostError, OpenedScan};
use crate::session::Problem;

/// Goes to the thread that looks for suggestions, away from the [`Host`].
pub trait Suggester: Send {
    /// What is known of the scan. Cancelling `stop` also ends an answer that takes long.
    fn facts(
        &self,
        scan: &OpenedScan,
        stop: Arc<Progress>,
    ) -> Result<Box<dyn SuggestionFacts>, HostError>;
}

/// What the disk and the system tell the rules about one scan.
pub trait SuggestionFacts {
    fn cloud_drive(&self) -> bool;
    fn whole_volume(&self) -> bool;
    fn suggest(&self, tree: &Tree, answers: &[Answer]) -> Outcome;
    fn answers_in_use(&self, tree: &Tree, nodes: &[NodeId], until: Instant) -> Vec<Answer>;
    /// Only an estimate has an end to keep to. It counts in `counted` what it reads.
    fn answer(
        &self,
        tree: &Tree,
        question: &Question,
        until: Option<Instant>,
        counted: &Progress,
    ) -> Option<Answer>;
}

pub(crate) struct NoSuggester;

impl Suggester for NoSuggester {
    fn facts(
        &self,
        _: &OpenedScan,
        _: Arc<Progress>,
    ) -> Result<Box<dyn SuggestionFacts>, HostError> {
        Err(HostError::Unsupported("no suggestions".into()))
    }
}

/// One search. Unique in this process.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SuggestId(pub(crate) u64);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SeekStep {
    /// The rules are at work.
    #[default]
    Looking,
    CheckingUse {
        items: u64,
    },
    AskingGit,
    EstimatingZip {
        number: u64,
        of: u64,
    },
}

/// How the suggestions of the live scan stand.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Suggestions {
    /// Not asked for since the scan was read.
    #[default]
    None,
    Seeking(SeekStep),
    Stopped,
    Failed(Problem),
    Found(SuggestionPage),
}

/// Bytes of each level. Those of [`Level::Info`] are never to be added to the others.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SuggestionSummary {
    pub safe: u64,
    pub review: u64,
    pub info: u64,
    /// The folders that could have been zipped and were not estimated in time.
    pub not_estimated: u64,
    /// A cloud service shown as a disk gets no suggestions.
    pub cloud_drive: bool,
    /// If not, a project may be versioned from above the folder, out of sight.
    pub whole_volume: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuggestionPage {
    pub id: SuggestId,
    pub summary: SuggestionSummary,
    pub first: u64,
    pub total: u64,
    pub rows: Vec<SuggestionRow>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SuggestionRow {
    Level {
        level: Level,
        bytes: u64,
        suggestions: u64,
    },
    Suggestion(Suggested),
    Item {
        /// The [`Suggested::index`] it belongs to.
        suggestion: u32,
        name: String,
        path: String,
        bytes: u64,
        directory: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Suggested {
    pub index: u32,
    pub rule: RuleId,
    pub level: Level,
    pub action: Action,
    /// For a zip, what it saves.
    pub bytes: u64,
    pub items: u64,
    /// The folders to remove before a zip.
    pub waits_for: u64,
    pub evidence: Evidence,
    pub synced: bool,
    pub open: bool,
}

pub(crate) struct Found {
    settled: Settled,
    summary: SuggestionSummary,
    /// The largest first, for each suggestion.
    nodes: Vec<Vec<NodeId>>,
    open: Vec<bool>,
    rows: Vec<Place>,
}

#[derive(Clone, Copy)]
enum Place {
    Level(Level),
    Suggestion(usize),
    Item(usize, usize),
}

impl Found {
    fn new(tree: &Tree, settled: Settled, facts: &dyn SuggestionFacts) -> Self {
        let suggestions = &settled.outcome.suggestions;
        let mut found = Self {
            summary: SuggestionSummary {
                safe: sum(suggestions, Level::Safe),
                review: sum(suggestions, Level::Review),
                info: sum(suggestions, Level::Info),
                not_estimated: settled.not_estimated as u64,
                cloud_drive: facts.cloud_drive(),
                whole_volume: facts.whole_volume(),
            },
            nodes: suggestions
                .iter()
                .map(|suggestion| largest_first(tree, &suggestion.nodes))
                .collect(),
            open: vec![false; suggestions.len()],
            rows: Vec::new(),
            settled,
        };
        found.place_rows();
        found
    }

    fn place_rows(&mut self) {
        self.rows.clear();
        for level in [Level::Safe, Level::Review, Level::Info] {
            let suggestions = self.settled.outcome.suggestions.iter().enumerate();
            let mut of_level = suggestions
                .filter(|(_, suggestion)| suggestion.level == level)
                .peekable();
            if of_level.peek().is_some() {
                self.rows.push(Place::Level(level));
            }
            for (index, _) in of_level {
                self.rows.push(Place::Suggestion(index));
                if self.open[index] {
                    let items = 0..self.nodes[index].len();
                    self.rows.extend(items.map(|item| Place::Item(index, item)));
                }
            }
        }
    }

    pub fn set_open(&mut self, index: u32, open: bool) -> bool {
        let Some(is_open) = self.open.get_mut(index as usize) else {
            return false;
        };
        let changed = std::mem::replace(is_open, open) != open;
        if changed {
            self.place_rows();
        }
        changed
    }

    pub fn page(
        &self,
        id: SuggestId,
        tree: &Tree,
        host: &dyn Host,
        viewport: Viewport,
    ) -> SuggestionPage {
        let total = self.rows.len() as u64;
        let count = Viewport {
            first: 0,
            ..viewport
        }
        .count(total);
        let first = viewport.first.min(total - count as u64);
        let shown = &self.rows[first as usize..][..count];
        SuggestionPage {
            id,
            summary: self.summary,
            first,
            total,
            rows: shown
                .iter()
                .map(|&place| self.row(tree, host, place))
                .collect(),
        }
    }

    fn row(&self, tree: &Tree, host: &dyn Host, place: Place) -> SuggestionRow {
        let suggestions = &self.settled.outcome.suggestions;
        match place {
            Place::Level(level) => SuggestionRow::Level {
                level,
                bytes: match level {
                    Level::Safe => self.summary.safe,
                    Level::Review => self.summary.review,
                    Level::Info => self.summary.info,
                },
                suggestions: suggestions
                    .iter()
                    .filter(|suggestion| suggestion.level == level)
                    .count() as u64,
            },
            Place::Suggestion(index) => {
                let suggestion = &suggestions[index];
                SuggestionRow::Suggestion(Suggested {
                    index: index as u32,
                    rule: suggestion.rule,
                    level: suggestion.level,
                    action: suggestion.action,
                    bytes: suggestion.bytes,
                    items: suggestion.nodes.len() as u64,
                    waits_for: suggestion.after.len() as u64,
                    evidence: suggestion.evidence,
                    synced: suggestion.synced,
                    open: self.open[index],
                })
            }
            Place::Item(index, item) => {
                let node = self.nodes[index][item];
                let path: Vec<_> = tree.path(node).into_iter().map(<[u8]>::to_vec).collect();
                SuggestionRow::Item {
                    suggestion: index as u32,
                    name: display_name(tree.name(node)),
                    path: host.display_path(&path),
                    bytes: tree.totals(node).allocated,
                    directory: tree
                        .flags(node)
                        .contains(unhoard_core::record::Flags::DIRECTORY),
                }
            }
        }
    }
}

pub(crate) enum Seen {
    Step(SeekStep),
    /// `None` if stopped.
    End(Result<Option<Found>, HostError>),
}

/// Runs on a thread of its own. The scan is let go before the end is told.
pub(crate) fn run(
    suggester: Box<dyn Suggester>,
    scan: Arc<OpenedScan>,
    stop: Arc<Progress>,
    seen: &Sender<Seen>,
    wake: impl Fn(),
) {
    let tell = |what| {
        let _ = seen.send(what);
        wake();
    };
    let end = catch_unwind(AssertUnwindSafe(|| {
        let tree = &scan
            .outcome
            .as_ref()
            .ok_or(HostError::Unsupported("no tree".into()))?
            .tree;
        let facts = suggester.facts(&scan, Arc::clone(&stop))?;
        let settled = seek(
            tree,
            facts.as_ref(),
            || stop.is_cancelled(),
            |step| tell(Seen::Step(step)),
        );
        Ok(settled.map(|settled| Found::new(tree, settled, facts.as_ref())))
    }))
    .unwrap_or_else(|_| Err(HostError::ReadFailed("the search failed".into())));
    drop(scan);
    tell(Seen::End(end));
}

fn seek(
    tree: &Tree,
    facts: &dyn SuggestionFacts,
    stopped: impl Fn() -> bool,
    show: impl Fn(SeekStep),
) -> Option<Settled> {
    let zips = RefCell::new(ZipCount::default());
    settle(
        tree,
        |answers| {
            show(SeekStep::Looking);
            let outcome = facts.suggest(tree, answers);
            zips.borrow_mut().seen(&outcome.questions);
            outcome
        },
        |nodes, until| {
            show(SeekStep::CheckingUse {
                items: nodes.len() as u64,
            });
            facts.answers_in_use(tree, nodes, until)
        },
        |question, until| {
            show(if matches!(question, Question::ZipSaving { .. }) {
                let (number, of) = zips.borrow_mut().begin();
                SeekStep::EstimatingZip {
                    number: number as u64,
                    of: of as u64,
                }
            } else {
                SeekStep::AskingGit
            });
            facts.answer(tree, question, until, &Progress::default())
        },
        Instant::now,
        stopped,
    )
}
