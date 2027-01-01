//! What is already proposed, so that no node is in two suggestions.

use std::collections::BTreeMap;
use std::ops::Range;

/// Disjoint subtrees, as spans of the walk: start, then end.
#[derive(Default)]
pub(crate) struct Claims(BTreeMap<u32, u32>);

impl Claims {
    /// Whether the subtree is inside a taken one or is one.
    pub(crate) fn covers(&self, span: &Range<u32>) -> bool {
        let before = self.0.range(..=span.start).next_back();
        before.is_some_and(|(_, &end)| end > span.start)
    }

    /// Whether the subtree starting there is taken.
    pub(crate) fn starts_at(&self, start: u32) -> bool {
        self.0.contains_key(&start)
    }

    /// Whether the subtree is inside a taken one, is one or holds one.
    pub(crate) fn overlaps(&self, span: &Range<u32>) -> bool {
        self.covers(span) || self.0.range(span.clone()).next().is_some()
    }

    /// Takes a subtree that overlaps no other.
    pub(crate) fn take(&mut self, span: Range<u32>) {
        self.0.insert(span.start, span.end);
    }
}
