//! The search for suggestions, and what the window shows of it.

use std::cell::RefCell;
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Instant;

use gigasift_actions::{InPlaceItem, InPlacePlan};
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_rules::{Action, Answer, Evidence, Level, Outcome, Question, RuleId};

use super::shrinks::{SHRINKS, ShrinkSums, Shrinks, ToCompress};
use super::{Settled, ZipCount, largest_first, settle, sum};
use crate::Viewport;
use crate::display::display_name;
use crate::host::{Host, HostError, OpenedScan};
use crate::programs::known::LittleUsed;
use crate::selection::{CheckState, Selection};
use crate::session::Problem;
use crate::settings::{Limits, Settings};
use crate::shrink::Shrinker;
use crate::shrink::advice::{self, Step, Within};
use crate::text::Locale;

/// Goes to the thread that looks for suggestions, away from the [`Host`].
pub trait Suggester: Send {
    /// What is known of the scan, for rules that keep to `limits`. Cancelling `stop` also ends
    /// an answer that takes long.
    fn facts(
        &self,
        scan: &OpenedScan,
        limits: Limits,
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
        _: Limits,
        _: Arc<Progress>,
    ) -> Result<Box<dyn SuggestionFacts>, HostError> {
        Err(HostError::Unsupported("no suggestions".into()))
    }
}

/// One search. Unique in this process.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SuggestId(pub(crate) u64);

impl SuggestId {
    pub fn serial(self) -> u64 {
        self.0
    }
}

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
    /// The items that the end of the search put in the selection.
    pub preselected: u64,
    /// The folders that could have been zipped and were not estimated in time.
    pub not_estimated: u64,
    /// A cloud service shown as a disk gets no suggestions.
    pub cloud_drive: bool,
    /// If not, a project may be versioned from above the folder, out of sight.
    pub whole_volume: bool,
    /// Something in what was scanned was left out because the user ignores it.
    pub ignored: bool,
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
    /// The little-used programs in what was scanned. They are in no sum, and are removed elsewhere.
    Programs {
        count: u32,
        bytes: u64,
    },
    /// What holds the folders worth compressing where they are. They are in no sum either.
    Shrinks(ShrinkSums),
    Shrink(ToCompress),
    Item {
        /// The [`Suggested::index`] it belongs to.
        suggestion: u32,
        item: u32,
        check: CheckState,
        name: String,
        path: String,
        bytes: u64,
        directory: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Suggested {
    pub index: u32,
    /// [`CheckState::Unavailable`] for what is only explained and for a zip, which has a review
    /// of its own.
    pub check: CheckState,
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
    /// The number each of them is known by outside, which stays when another is left out.
    numbers: Vec<Vec<u32>>,
    /// The suggestions of which nothing is left.
    gone: Vec<bool>,
    open: Vec<bool>,
    programs: LittleUsed,
    pub shrinks: Shrinks,
    rows: Vec<Place>,
}

#[derive(Clone, Copy)]
enum Place {
    Level(Level),
    Suggestion(usize),
    Item(usize, usize),
    Programs,
    /// One of the folders worth compressing, or what holds them.
    Shrink(Option<u32>),
}

impl Found {
    fn new(tree: &Tree, settled: Settled, facts: &dyn SuggestionFacts, ignored: bool) -> Self {
        let suggestions = &settled.outcome.suggestions;
        let nodes: Vec<_> = suggestions
            .iter()
            .map(|suggestion| largest_first(tree, &suggestion.nodes))
            .collect();
        let mut found = Self {
            summary: SuggestionSummary {
                safe: sum(suggestions, Level::Safe),
                review: sum(suggestions, Level::Review),
                info: sum(suggestions, Level::Info),
                preselected: 0,
                not_estimated: settled.not_estimated as u64,
                cloud_drive: facts.cloud_drive(),
                whole_volume: facts.whole_volume(),
                ignored,
            },
            numbers: nodes
                .iter()
                .map(|nodes| (0..nodes.len() as u32).collect())
                .collect(),
            nodes,
            gone: vec![false; suggestions.len()],
            open: vec![false; suggestions.len()],
            programs: LittleUsed::default(),
            shrinks: Shrinks::default(),
            rows: Vec::new(),
            settled,
        };
        found.place_rows();
        found
    }

    pub fn place_rows(&mut self) {
        self.rows.clear();
        for level in [Level::Safe, Level::Review, Level::Info] {
            let suggestions = self.settled.outcome.suggestions.iter().enumerate();
            let mut of_level = suggestions
                .filter(|&(index, suggestion)| suggestion.level == level && !self.gone[index])
                .peekable();
            let programs = level == Level::Review && self.programs.count > 0;
            let shrinks = self.shrinks.rows().filter(|_| level == Level::Review);
            let mut shrinks = shrinks.map(Place::Shrink).peekable();
            if of_level.peek().is_some() || programs || shrinks.peek().is_some() {
                self.rows.push(Place::Level(level));
            }
            for (index, _) in of_level {
                self.rows.push(Place::Suggestion(index));
                if self.open[index] {
                    let items = 0..self.nodes[index].len();
                    self.rows.extend(items.map(|item| Place::Item(index, item)));
                }
            }
            if programs {
                self.rows.push(Place::Programs);
            }
            self.rows.extend(shrinks);
        }
    }

    /// Whether folders worth compressing may be looked for.
    pub fn can_shrink(&self) -> bool {
        !self.summary.cloud_drive
    }

    pub fn set_programs(&mut self, programs: LittleUsed) {
        if std::mem::replace(&mut self.programs, programs) != programs {
            self.place_rows();
        }
    }

    pub fn set_open(&mut self, index: u32, open: bool) -> bool {
        if index == SHRINKS {
            let changed = self.shrinks.set_open(open);
            self.place_rows();
            return changed;
        }
        let Some(is_open) = self.open.get_mut(index as usize) else {
            return false;
        };
        let changed = std::mem::replace(is_open, open) != open;
        if changed {
            self.place_rows();
        }
        changed
    }

    /// Whether the selection may take what is suggested.
    fn checkable(&self, index: usize) -> bool {
        let suggestion = &self.settled.outcome.suggestions[index];
        suggestion.level != Level::Info
            && matches!(suggestion.action, Action::Delete | Action::Choose)
    }

    pub fn preselect(&mut self, tree: &Tree, selection: &mut Selection) {
        for (index, suggestion) in self.settled.outcome.suggestions.iter().enumerate() {
            if suggestion.level == Level::Safe && self.checkable(index) {
                self.summary.preselected += selection.add_all(tree, &self.nodes[index]);
            }
        }
    }

    /// Takes back what [`Self::preselect`] does.
    pub fn unselect(&self, tree: &Tree, selection: &mut Selection) {
        for (index, suggestion) in self.settled.outcome.suggestions.iter().enumerate() {
            if suggestion.level == Level::Safe && self.checkable(index) {
                // A folder around one that the user checked by hand stays.
                let _ = selection.remove_all(tree, &self.nodes[index]);
            }
        }
    }

    /// The node of an item that is shown.
    pub fn item(&self, index: u32, item: u32) -> Option<NodeId> {
        if index == SHRINKS {
            return self.shrinks.node(item);
        }
        let at = self
            .numbers
            .get(index as usize)?
            .binary_search(&item)
            .ok()?;
        Some(self.nodes[index as usize][at])
    }

    /// Drops what is, holds or lies in `ignored`, as the rules do, also from the selection.
    pub fn leave_out(&mut self, tree: &Tree, selection: &mut Selection, ignored: NodeId) {
        let lies_in = |node, folder| {
            std::iter::successors(Some(node), |&node| tree.parent(node)).any(|node| node == folder)
        };
        let touched = |node: &NodeId| lies_in(*node, ignored) || lies_in(ignored, *node);
        self.summary.ignored = true;
        self.shrinks.leave_out(tree, ignored);
        for (index, suggestion) in self.settled.outcome.suggestions.iter_mut().enumerate() {
            let nodes = &mut self.nodes[index];
            // What a zip saves is known of all of it together.
            let whole = suggestion.action == Action::Zip
                && nodes.iter().chain(&suggestion.after).any(touched);
            let (out, left): (Vec<_>, Vec<_>) = std::iter::zip(&*nodes, &self.numbers[index])
                .map(|(&node, &number)| (node, number))
                .partition(|(node, _)| whole || touched(node));
            if out.is_empty() {
                continue;
            }
            let out: Vec<_> = out.into_iter().map(|(node, _)| node).collect();
            if matches!(suggestion.action, Action::Delete | Action::Choose) {
                let _ = selection.remove_all(tree, &out);
            }
            let bytes = out.iter().map(|&node| tree.totals(node).allocated).sum();
            suggestion.bytes = suggestion.bytes.saturating_sub(bytes);
            (*nodes, self.numbers[index]) = left.into_iter().unzip();
            if nodes.is_empty() {
                suggestion.bytes = 0;
                self.gone[index] = true;
            }
        }
        let suggestions = &self.settled.outcome.suggestions;
        self.summary.safe = sum(suggestions, Level::Safe);
        self.summary.review = sum(suggestions, Level::Review);
        self.summary.info = sum(suggestions, Level::Info);
        self.place_rows();
    }

    /// Of a whole suggestion or of one item. Fails with the checked folder around it.
    pub fn toggle(
        &self,
        tree: &Tree,
        selection: &mut Selection,
        index: u32,
        item: Option<u32>,
    ) -> Result<(), NodeId> {
        let index = index as usize;
        let Some(nodes) = self.nodes.get(index).filter(|_| self.checkable(index)) else {
            return Ok(());
        };
        match item {
            Some(item) => match self.item(index as u32, item) {
                Some(node) => selection.toggle(tree, node),
                None => Ok(()),
            },
            None if selection.check_all(tree, nodes) == CheckState::Checked => {
                selection.remove_all(tree, nodes)
            }
            None => {
                selection.add_all(tree, nodes);
                Ok(())
            }
        }
    }

    /// The folders of a zip that has nothing to wait for.
    pub fn zip(&self, index: u32) -> &[NodeId] {
        let index = index as usize;
        match self.settled.outcome.suggestions.get(index) {
            Some(suggestion) if suggestion.action == Action::Zip && suggestion.after.is_empty() => {
                &self.nodes[index]
            }
            _ => &[],
        }
    }

    pub fn page(&self, id: SuggestId, shown_in: &Shown<'_>, viewport: Viewport) -> SuggestionPage {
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
                .filter_map(|&place| self.row(shown_in, place))
                .collect(),
        }
    }

    /// Every place has one: they are laid anew whenever something is left out.
    fn row(&self, shown: &Shown<'_>, place: Place) -> Option<SuggestionRow> {
        let &Shown {
            tree,
            selection,
            locale,
            ..
        } = shown;
        let suggestions = &self.settled.outcome.suggestions;
        Some(match place {
            Place::Shrink(number) => return self.shrinks.row(shown, number),
            Place::Programs => SuggestionRow::Programs {
                count: self.programs.count,
                bytes: self.programs.bytes,
            },
            Place::Level(level) => SuggestionRow::Level {
                level,
                bytes: match level {
                    Level::Safe => self.summary.safe,
                    Level::Review => self.summary.review,
                    Level::Info => self.summary.info,
                },
                suggestions: suggestions
                    .iter()
                    .zip(&self.gone)
                    .filter(|(suggestion, gone)| suggestion.level == level && !**gone)
                    .count() as u64,
            },
            Place::Suggestion(index) => {
                let suggestion = &suggestions[index];
                SuggestionRow::Suggestion(Suggested {
                    index: index as u32,
                    check: match selection {
                        Some(selection) if self.checkable(index) => {
                            selection.check_all(tree, &self.nodes[index])
                        }
                        _ => CheckState::Unavailable,
                    },
                    rule: suggestion.rule,
                    level: suggestion.level,
                    action: suggestion.action,
                    bytes: suggestion.bytes,
                    items: self.nodes[index].len() as u64,
                    waits_for: suggestion.after.len() as u64,
                    evidence: suggestion.evidence,
                    synced: suggestion.synced,
                    open: self.open[index],
                })
            }
            Place::Item(index, item) => {
                let node = self.nodes[index][item];
                SuggestionRow::Item {
                    suggestion: index as u32,
                    item: self.numbers[index][item],
                    check: match selection {
                        Some(selection) if self.checkable(index) => {
                            selection.check_node(tree, node, locale)
                        }
                        _ => CheckState::Unavailable,
                    },
                    name: display_name(tree.name(node)),
                    path: shown.path(node),
                    bytes: tree.totals(node).allocated,
                    directory: tree
                        .flags(node)
                        .contains(gigasift_core::record::Flags::DIRECTORY),
                }
            }
        })
    }
}

/// What the rows are written from.
pub(crate) struct Shown<'a> {
    pub tree: &'a Tree,
    pub host: &'a dyn Host,
    pub selection: Option<&'a Selection>,
    pub locale: Locale,
    /// The folders of the programs that were not used for long, once they are known.
    pub little_used: Option<&'a HashSet<NodeId>>,
}

impl Shown<'_> {
    pub fn path(&self, node: NodeId) -> String {
        let path = self.tree.path(node).into_iter();
        let path: Vec<_> = path.map(<[u8]>::to_vec).collect();
        self.host.display_path(&path)
    }

    pub fn is_little_used(&self, node: NodeId) -> bool {
        self.little_used.is_some_and(|used| used.contains(&node))
    }
}

/// Where to look for folders worth compressing.
pub(crate) struct Looking {
    pub shrinker: Box<dyn Shrinker>,
    /// The folders of the programs that are known.
    pub programs: Vec<NodeId>,
    pub settings: Arc<Settings>,
}

/// Runs on a thread of its own, as [`run`]. Returns how many were not estimated: without the
/// places that are protected nothing is proposed, nor missed.
pub(crate) fn advise(
    looking: &Looking,
    scan: Arc<OpenedScan>,
    stop: &Progress,
    tell: impl Fn(Step),
) -> u64 {
    let Looking {
        shrinker,
        programs,
        settings,
    } = looking;
    let found = catch_unwind(AssertUnwindSafe(|| {
        let tree = &scan.outcome.as_ref()?.tree;
        let places = shrinker.places(&scan).ok()?;
        let within = Within {
            places: &places,
            program_folders: &shrinker.program_folders(),
            programs,
            ignored: &settings.ignored_in(tree),
        };
        let expected = |plan: &InPlacePlan<'_>, item: &InPlaceItem| {
            let expected = shrinker.expected(plan, item, stop);
            expected.filter(|_| !stop.is_cancelled())
        };
        let least = settings.least_shrunk();
        advice::advise(tree, &within, least, expected, tell, Instant::now).ok()
    }));
    drop(scan);
    found.ok().flatten().unwrap_or(0)
}

pub(crate) enum Seen {
    Step(SeekStep),
    /// `None` if stopped.
    End(Result<Option<Box<Found>>, HostError>),
}

/// Runs on a thread of its own. The scan is let go before the end is told.
pub(crate) fn run(
    suggester: Box<dyn Suggester>,
    scan: Arc<OpenedScan>,
    settings: &Settings,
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
        let limits = settings.limits(tree);
        let ignored = !limits.ignored.is_empty();
        let facts = suggester.facts(&scan, limits, Arc::clone(&stop))?;
        let settled = seek(
            tree,
            facts.as_ref(),
            || stop.is_cancelled(),
            |step| tell(Seen::Step(step)),
        );
        Ok(settled.map(|settled| Box::new(Found::new(tree, settled, facts.as_ref(), ignored))))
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
