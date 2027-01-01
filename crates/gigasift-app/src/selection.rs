use std::collections::{HashMap, HashSet};
use std::iter::successors;

use gigasift_actions::{Choice, Request};
use gigasift_core::tree::{NodeId, Tree};

use crate::display::display_name;
use crate::rows::{RowKey, share_of};
use crate::text::{Locale, covered_selection};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CheckState {
    #[default]
    Unavailable,
    Empty,
    Checked,
    Mixed,
    Covered(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectionSummary {
    pub count: u64,
    pub allocated: u64,
    pub share: Option<u16>,
}

pub(crate) struct Selection {
    generation: u64,
    roots: HashSet<NodeId>,
    below: HashMap<NodeId, HashSet<NodeId>>,
    allocated: u128,
}

impl Selection {
    pub(crate) fn new(generation: u64) -> Self {
        Self {
            generation,
            roots: HashSet::new(),
            below: HashMap::new(),
            allocated: 0,
        }
    }

    pub(crate) fn clear(&mut self, generation: u64) -> bool {
        if self.generation != generation || self.roots.is_empty() {
            return false;
        }
        *self = Self::new(generation);
        true
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub(crate) fn requests(&self, generation: u64, choice: Choice) -> Vec<Request> {
        if self.generation != generation {
            return Vec::new();
        }
        let mut requests: Vec<_> = self
            .roots
            .iter()
            .map(|&node| Request { node, choice })
            .collect();
        requests.sort_unstable_by_key(|request| request.node.0);
        requests
    }

    pub(crate) fn toggle(&mut self, tree: &Tree, node: NodeId) -> Result<(), NodeId> {
        if let Some(folder) = self.covering(tree, node) {
            return Err(folder);
        }
        if self.roots.contains(&node) {
            self.remove(tree, node);
        } else {
            // The index contains only selected roots, even for very wide folders.
            if let Some(absorbed) = self.below.remove(&node) {
                for child in absorbed {
                    self.remove(tree, child);
                }
            }
            self.roots.insert(node);
            self.allocated += u128::from(tree.totals(node).allocated);
            for parent in ancestors(tree, node) {
                self.below.entry(parent).or_default().insert(node);
            }
        }
        Ok(())
    }

    fn remove(&mut self, tree: &Tree, node: NodeId) {
        self.roots.remove(&node);
        self.allocated -= u128::from(tree.totals(node).allocated);
        for parent in ancestors(tree, node) {
            if let Some(roots) = self.below.get_mut(&parent) {
                roots.remove(&node);
                if roots.is_empty() {
                    self.below.remove(&parent);
                }
            }
        }
    }

    fn covering(&self, tree: &Tree, node: NodeId) -> Option<NodeId> {
        ancestors(tree, node).find(|parent| self.roots.contains(parent))
    }

    /// Whether an action on the selection takes `node`.
    pub(crate) fn holds(&self, tree: &Tree, node: NodeId) -> bool {
        self.roots.contains(&node) || self.covering(tree, node).is_some()
    }

    /// The state of them all together.
    pub(crate) fn check_all(&self, tree: &Tree, nodes: &[NodeId]) -> CheckState {
        let held = nodes.iter().filter(|&&node| self.holds(tree, node)).count();
        if held == nodes.len() {
            CheckState::Checked
        } else if held > 0 || nodes.iter().any(|node| self.below.contains_key(node)) {
            CheckState::Mixed
        } else {
            CheckState::Empty
        }
    }

    /// Checks those that are not yet. Returns how many.
    pub(crate) fn add_all(&mut self, tree: &Tree, nodes: &[NodeId]) -> u64 {
        let mut added = 0;
        for &node in nodes {
            if !self.holds(tree, node) {
                added += u64::from(self.toggle(tree, node).is_ok());
            }
        }
        added
    }

    /// Leaves none of them checked, or returns the checked folder around one that stays.
    pub(crate) fn remove_all(&mut self, tree: &Tree, nodes: &[NodeId]) -> Result<(), NodeId> {
        let mut around = None;
        for &node in nodes {
            if self.roots.contains(&node) {
                self.remove(tree, node);
            } else {
                around = around.or(self.covering(tree, node));
            }
        }
        around.map_or(Ok(()), Err)
    }

    pub(crate) fn check(&self, tree: &Tree, row: RowKey, locale: Locale) -> CheckState {
        self.check_node(tree, NodeId(row.parts().1), locale)
    }

    pub(crate) fn check_node(&self, tree: &Tree, node: NodeId, locale: Locale) -> CheckState {
        if self.roots.contains(&node) {
            CheckState::Checked
        } else if self.below.contains_key(&node) {
            CheckState::Mixed
        } else if !self.roots.is_empty()
            && let Some(folder) = self.covering(tree, node)
        {
            CheckState::Covered(covered_selection(locale, &display_name(tree.name(folder))))
        } else {
            CheckState::Empty
        }
    }

    pub(crate) fn summary(&self, total: u64) -> SelectionSummary {
        if self.roots.is_empty() {
            return SelectionSummary::default();
        }
        let allocated = self.allocated.min(u128::from(u64::MAX)) as u64;
        SelectionSummary {
            count: self.roots.len() as u64,
            allocated,
            share: share_of(allocated, total),
        }
    }
}

fn ancestors(tree: &Tree, node: NodeId) -> impl Iterator<Item = NodeId> {
    successors(tree.parent(node), |&parent| tree.parent(parent))
        .take_while(|&parent| parent != tree.root())
}
