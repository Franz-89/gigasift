//! The folders worth compressing, among the suggestions: they come after the others, one by one.

use gigasift_core::tree::{NodeId, Tree};

use super::seek::{Shown, SuggestionRow};
use crate::display::display_name;
use crate::shrink::advice::{Advised, Step, overlap};
use crate::shrink::{Chosen, Offer, Offered};

/// Stands for all of them where the others have their [`Suggested::index`](super::Suggested).
pub const SHRINKS: u32 = u32::MAX;

/// What the row that holds them tells.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ShrinkSums {
    pub folders: u64,
    /// What compressing all of them would save. It is in no other sum.
    pub saving: u64,
    /// Which one is estimated now, and out of how many.
    pub estimating: Option<(u64, u64)>,
    /// How many were not estimated, as it took too long or was stopped.
    pub not_estimated: u64,
    pub open: bool,
}

/// One of them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToCompress {
    /// What it is known by, also when another is left out.
    pub number: u32,
    /// From the first that is shown.
    pub place: u32,
    pub name: String,
    pub path: String,
    /// What its files take now, and what they would take.
    pub before: u64,
    pub expected: u64,
    /// The program was not used for long, so that it may be better to uninstall it.
    pub little_used: bool,
}

#[derive(Default)]
pub(crate) struct Shrinks {
    /// As they were found, the largest folders first. `None` once left out.
    found: Vec<Option<Advised>>,
    /// What was left out, for those that are still to be found.
    out: Vec<NodeId>,
    estimating: Option<(u64, u64)>,
    not_estimated: u64,
    open: bool,
}

impl Shrinks {
    pub fn begin(&mut self) {
        self.estimating = Some((0, 0));
    }

    pub fn follow(&mut self, tree: &Tree, step: Step) {
        match step {
            Step::Estimating { number, of } => self.estimating = Some((number, of)),
            Step::Found(advised) => {
                let mut out = self.out.iter();
                let is_out = out.any(|&node| overlap(tree, advised.node, node));
                self.found.push((!is_out).then_some(advised));
            }
        }
    }

    pub fn end(&mut self, not_estimated: u64) {
        self.estimating = None;
        self.not_estimated = not_estimated;
    }

    pub fn is_shown(&self) -> bool {
        self.estimating.is_some_and(|(_, of)| of > 0)
            || self.not_estimated > 0
            || self.left().next().is_some()
    }

    /// The rows it takes among the others.
    pub fn rows(&self) -> impl Iterator<Item = Option<u32>> {
        let inside = self.left().filter(|_| self.open);
        let head = self.is_shown().then_some(None);
        head.into_iter()
            .chain(inside.map(|(number, _)| Some(number)))
    }

    fn left(&self) -> impl Iterator<Item = (u32, &Advised)> {
        let numbered = (0..).zip(&self.found);
        numbered.filter_map(|(number, advised)| Some((number, advised.as_ref()?)))
    }

    /// Returns whether it was not so already.
    pub fn set_open(&mut self, open: bool) -> bool {
        std::mem::replace(&mut self.open, open) != open
    }

    pub fn node(&self, number: u32) -> Option<NodeId> {
        let advised = self.found.get(number as usize)?.as_ref()?;
        Some(advised.node)
    }

    /// Drops what is, holds or lies in `node`.
    pub fn leave_out(&mut self, tree: &Tree, node: NodeId) {
        self.out.push(node);
        for advised in &mut self.found {
            advised.take_if(|advised| overlap(tree, advised.node, node));
        }
    }

    /// The question about one of them, or about all.
    pub fn offer(&self, number: Option<u32>, path: impl Fn(NodeId) -> String) -> (Chosen, Offer) {
        let asked = self.left();
        let asked = asked.filter(|(each, _)| number.is_none_or(|number| number == *each));
        let mut chosen = Vec::new();
        let mut offer = Offer::default();
        for (_, advised) in asked {
            let path = path(advised.node);
            chosen.push((advised.node, path.clone()));
            offer.folders.push(Offered {
                path,
                files: advised.files,
                before: advised.before,
                expected: advised.expected,
                left: advised.left.clone(),
            });
        }
        (chosen.into(), offer)
    }

    pub fn row(&self, shown: &Shown<'_>, number: Option<u32>) -> Option<SuggestionRow> {
        let Some(number) = number else {
            let saving = self.left().map(|(_, advised)| advised.saving());
            return Some(SuggestionRow::Shrinks(ShrinkSums {
                folders: self.left().count() as u64,
                saving: saving.fold(0, u64::saturating_add),
                estimating: self.estimating,
                not_estimated: self.not_estimated,
                open: self.open,
            }));
        };
        let place = self.left().position(|(each, _)| each == number)?;
        let advised = self.found[number as usize].as_ref()?;
        Some(SuggestionRow::Shrink(ToCompress {
            number,
            place: place as u32,
            name: display_name(shown.tree.name(advised.node)),
            path: shown.path(advised.node),
            before: advised.before,
            expected: advised.expected,
            little_used: shown.is_little_used(advised.node),
        }))
    }
}
