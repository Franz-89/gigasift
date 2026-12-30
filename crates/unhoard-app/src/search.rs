//! A flat view of matches in a fixed tree.

use std::cmp::Ordering;

use unhoard_core::tree::{NodeId, Tree};

use crate::display::display_name;
use crate::host::Host;
use crate::rows::{Page, RowKey, SortOrder, Viewport, format_row, sort_value};
use crate::session::{RowMove, SearchState};
use crate::text::Locale;

pub(crate) const BATCH: u32 = 4096;
// Keep the first results in the chosen order, including matches from later batches.
const MAX_RESULTS: usize = 10_000;

#[cfg(test)]
#[test]
fn restarting_a_blank_query_leaves_it_stopped() {
    use unhoard_core::record::{Flags, Link, Record};
    use unhoard_core::tree::TreeBuilder;

    let mut builder = TreeBuilder::new(1, b"root");
    builder.add(&Record {
        file_id: 2,
        links: &[Link {
            parent_id: 1,
            name: b"file",
        }],
        flags: Flags::default(),
        logical: 1,
        allocated: 1,
        modified: 0,
    });
    let mut search = Search::new(1, " \u{2003} ".into());
    search.restart(2);
    let state = search.advance(&builder.finish(), BATCH);
    assert_eq!(state.found, 0);
    assert!(!state.running);
}

pub(crate) struct Search {
    generation: u64,
    pub sort: SortOrder,
    query: String,
    ascii_query: bool,
    next: usize,
    matches: Vec<NodeId>,
    batch: Vec<NodeId>,
    merged: Vec<NodeId>,
    changed_from: usize,
    current: Option<RowKey>,
    state: SearchState,
}

impl Search {
    pub(crate) fn new(generation: u64, query: String) -> Self {
        let query = query.trim().to_lowercase();
        Self {
            generation,
            sort: SortOrder::default(),
            ascii_query: query.is_ascii(),
            next: 0,
            matches: Vec::new(),
            batch: Vec::new(),
            merged: Vec::new(),
            changed_from: 0,
            current: None,
            state: initial_state(&query),
            query,
        }
    }

    pub(crate) fn restart(&mut self, generation: u64) {
        self.generation = generation;
        self.next = 0;
        self.matches.clear();
        self.current = None;
        self.state = initial_state(&self.query);
    }

    pub(crate) fn state(&self) -> SearchState {
        self.state
    }

    pub(crate) fn len(&self) -> usize {
        self.matches.len()
    }

    pub(crate) fn advance(&mut self, tree: &Tree, budget: u32) -> SearchState {
        if !self.state.running {
            return self.state;
        }
        let end = self
            .next
            .saturating_add(budget as usize)
            .min(tree.id_limit());
        self.changed_from = self.matches.len();
        for slot in self.next..end {
            let node = NodeId(slot as u32);
            if node != tree.root() && tree.contains(node) && self.matches_name(tree.name(node)) {
                self.state.found += 1;
                self.batch.push(node);
            }
        }
        if !self.batch.is_empty() {
            self.merge_batch(tree);
            self.batch.clear();
        }
        self.next = end;
        self.state.running = end < tree.id_limit();
        self.state.limited = self.state.found > MAX_RESULTS as u64;
        if !self.state.running && self.current.is_some_and(|row| self.node(row).is_none()) {
            self.current = None;
        }
        self.state
    }

    fn merge_batch(&mut self, tree: &Tree) {
        let sort = self.sort;
        let compare = |a, b| compare_nodes(tree, sort, a, b);
        self.batch.sort_unstable_by(|&a, &b| compare(a, b));
        let first = self.batch[0];
        let prefix = self
            .matches
            .partition_point(|&node| compare(node, first).is_lt());
        self.changed_from = prefix;
        if prefix == self.matches.len() {
            let added = self.batch.len().min(MAX_RESULTS - prefix);
            self.matches.extend_from_slice(&self.batch[..added]);
            return;
        }

        self.merged.extend_from_slice(&self.matches[..prefix]);
        let mut kept = self.matches[prefix..].iter().copied().peekable();
        let mut new = self.batch.iter().copied().peekable();
        while self.merged.len() < MAX_RESULTS {
            let next = match (kept.peek(), new.peek()) {
                (Some(&a), Some(&b)) if compare(b, a).is_lt() => new.next(),
                (Some(_), _) => kept.next(),
                (None, _) => new.next(),
            };
            let Some(node) = next else { break };
            self.merged.push(node);
        }
        std::mem::swap(&mut self.matches, &mut self.merged);
        self.merged.clear();
        if self.state.found > MAX_RESULTS as u64
            && let Some(current) = self.current
            && compare(NodeId(current.slot), *self.matches.last().unwrap()).is_gt()
        {
            self.current = None;
        }
    }

    pub(crate) fn visible_changed(&self, viewport: Viewport) -> bool {
        let count = viewport.count(self.matches.len() as u64);
        count != 0 && (self.changed_from as u64) < viewport.first + count as u64
    }

    fn matches_name(&self, name: &[u8]) -> bool {
        if name.iter().all(|&byte| matches!(byte, b' '..=b'~')) {
            return self.ascii_query
                && name
                    .windows(self.query.len())
                    .any(|part| part.eq_ignore_ascii_case(self.query.as_bytes()));
        }
        display_name(name).to_lowercase().contains(&self.query)
    }

    pub(crate) fn set_sort(&mut self, tree: &Tree, sort: SortOrder) {
        if self.sort == sort {
            return;
        }
        self.sort = sort;
        if self.state.limited {
            let current = self.current;
            self.restart(self.generation);
            self.current = current;
        } else {
            self.matches
                .sort_unstable_by(|&a, &b| compare_nodes(tree, sort, a, b));
        }
    }

    pub(crate) fn current(&mut self) -> Option<RowKey> {
        if self.current.is_none() {
            self.current = self.matches.first().map(|node| RowKey {
                generation: self.generation,
                slot: node.0,
            });
        }
        self.current
    }

    pub(crate) fn node(&self, row: RowKey) -> Option<NodeId> {
        let node = NodeId(row.slot);
        (row.generation == self.generation && self.matches.contains(&node)).then_some(node)
    }

    pub(crate) fn navigate(&mut self, movement: RowMove, viewport: &mut Viewport) {
        let Some(current) = self.current() else {
            return;
        };
        let total = self.matches.len() as u64;
        let rank = self
            .matches
            .iter()
            .position(|node| node.0 == current.slot)
            .unwrap_or(0);
        if total != 0
            && let Some(rank) = movement.rank(rank as u64, total, viewport.limit)
        {
            self.current = Some(RowKey {
                generation: self.generation,
                slot: self.matches[rank as usize].0,
            });
            viewport.reveal(rank, total);
        }
    }

    pub(crate) fn set_current(&mut self, row: RowKey) -> bool {
        if row.generation != self.generation
            || self.current == Some(row)
            || !self.matches.contains(&NodeId(row.slot))
        {
            return false;
        }
        self.current = Some(row);
        true
    }

    pub(crate) fn page(
        &mut self,
        tree: &Tree,
        request: Viewport,
        revision: u64,
        host: &dyn Host,
        locale: Locale,
    ) -> (Page, Option<RowKey>) {
        let current = self.current();
        let key = |node: NodeId| RowKey {
            generation: self.generation,
            slot: node.0,
        };
        let total = self.matches.len() as u64;
        let first = request.first.min(total) as usize;
        let count = request.count(total);
        let rows = self.matches[first..first + count]
            .iter()
            .map(|&node| {
                let parent = tree.parent(node).expect("search excludes the root");
                let parts: Vec<_> = tree.path(parent).into_iter().map(<[u8]>::to_vec).collect();
                let path = host.display_path(&parts);
                format_row(tree, key(node), 0, false, Some(path), host, locale)
            })
            .collect();
        (
            Page {
                generation: self.generation,
                revision,
                sort: self.sort,
                first: request.first,
                total,
                rows,
            },
            current,
        )
    }
}

fn initial_state(query: &str) -> SearchState {
    SearchState {
        found: 0,
        running: !query.is_empty(),
        limited: false,
    }
}

fn compare_nodes(tree: &Tree, sort: SortOrder, a: NodeId, b: NodeId) -> Ordering {
    let value = |node| {
        sort_value(tree, node, sort.column, || {
            tree.totals(tree.parent(node).expect("search excludes the root"))
                .allocated
        })
    };
    let primary = value(a).cmp(&value(b));
    let primary = if sort.descending {
        primary.reverse()
    } else {
        primary
    };
    primary.then_with(|| (tree.name(a), a.0).cmp(&(tree.name(b), b.0)))
}
