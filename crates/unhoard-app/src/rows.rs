//! Rows of the folder tree in the current order.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};

use crate::display::{display_name, size};
use crate::host::Host;
use crate::text::{Locale, format_date, format_share};

#[cfg(test)]
mod tests;

/// A row identity valid for one tree generation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RowKey {
    pub(crate) generation: u64,
    pub(crate) slot: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Viewport {
    pub first: u64,
    pub limit: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Page {
    pub generation: u64,
    pub revision: u64,
    pub first: u64,
    pub total: u64,
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub key: RowKey,
    /// Children of the implicit root have depth zero.
    pub depth: u32,
    pub is_directory: bool,
    pub expandable: bool,
    pub open: bool,
    pub allocated: u64,
    pub share: Option<u16>,
    pub files: u64,
    pub modified: Option<i64>,
    pub cells: RowCells,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowCells {
    pub name: String,
    pub allocated: String,
    pub share: String,
    pub files: String,
    pub modified: String,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SortColumn {
    Name,
    Allocated,
    Share,
    Files,
    Modified,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SortOrder {
    pub column: SortColumn,
    pub descending: bool,
}

impl Default for SortOrder {
    fn default() -> Self {
        Self {
            column: SortColumn::Allocated,
            descending: true,
        }
    }
}

/// Hundredths of a percent, rounded down and capped at `u16::MAX`.
pub fn parent_share(allocated: u64, parent: u64) -> Option<u16> {
    let share = (u128::from(allocated) * 10_000).checked_div(u128::from(parent))?;
    Some(share.min(u128::from(u16::MAX)) as u16)
}

/// A preorder view with the root always open. Each child takes one row plus
/// its visible descendants. A sparse Fenwick tree indexes those extra rows
/// by sibling position, so a seek can skip whole groups of siblings.
///
/// Creation is O(1). For a folder with k children, its first order for a
/// column costs O(k log k) comparisons and stores both directions and their
/// inverse positions in O(k) space. Changing sort is O(1). Pages and toggles
/// install the current order only in the folders they use.
/// Installing a cached order costs O(1 + e log(k + 1)) for e expanded children.
/// Closing drops that folder's rank index and keeps its orders and open children.
///
/// With orders installed, seeking or toggling costs O(log(k + 1)) per folder
/// on the path (expected for the sparse index). Opening also installs the
/// opened folder's order. An empty page skips order installation and collects
/// the root's child slots on first use. After seeking, a page walks
/// O(depth + rows) positions, with O(log(e + 1)) to check expansion per row,
/// plus any order installation and formatting. Each rank index uses at most
/// O(min(k, e log(k + 1))) space. The tree is fixed for the generation.
pub(crate) struct FolderRows {
    generation: u64,
    revision: u64,
    sort: SortOrder,
    folders: RefCell<HashMap<NodeId, Folder>>,
    #[cfg(test)]
    visits: std::cell::Cell<usize>,
    #[cfg(test)]
    formatted: std::cell::Cell<usize>,
}

impl FolderRows {
    pub(crate) fn new(generation: u64, sort: SortOrder) -> Self {
        Self {
            generation,
            revision: 0,
            sort,
            folders: RefCell::default(),
            #[cfg(test)]
            visits: std::cell::Cell::new(0),
            #[cfg(test)]
            formatted: std::cell::Cell::new(0),
        }
    }

    pub(crate) fn set_open(&mut self, tree: &Tree, row: RowKey, open: bool) -> bool {
        let node = NodeId(row.slot);
        if row.generation != self.generation || !tree.contains(node) {
            return false;
        }
        let Some(parent) = tree.parent(node) else {
            return false;
        };
        let folders = self.folders.get_mut();
        let is_open = |parent, child: NodeId| {
            folders
                .get(&parent)
                .is_some_and(|f| f.expanded.contains_key(&child.0))
        };
        if is_open(parent, node) == open || tree.children(node).next().is_none() {
            return false;
        }
        let mut branch = parent;
        while let Some(ancestor) = tree.parent(branch) {
            if !is_open(ancestor, branch) {
                return false;
            }
            branch = ancestor;
        }

        let folder = folders
            .entry(node)
            .or_insert_with(|| Folder::new(tree, node));
        if open {
            folder.install_order(tree, node, self.sort);
        } else {
            folder.layout = None;
        }
        let change = Change {
            rows: folder.descendants,
            add: open,
        };
        let mut child = node;
        let mut ancestor = Some(parent);
        while let Some(id) = ancestor {
            let folder = folders.entry(id).or_insert_with(|| Folder::new(tree, id));
            folder.install_order(tree, id, self.sort);
            folder.change_weight(child, change);
            child = id;
            ancestor = tree.parent(id);
        }
        self.revision += 1;
        true
    }

    pub(crate) fn set_sort(&mut self, _tree: &Tree, sort: SortOrder) {
        if self.sort == sort {
            return;
        }
        self.sort = sort;
        self.revision += 1;
    }

    pub(crate) fn page(
        &self,
        tree: &Tree,
        request: Viewport,
        host: &dyn Host,
        locale: Locale,
    ) -> Page {
        let root = tree.root();
        let mut folders = self.folders.borrow_mut();
        let root_folder = folders
            .entry(root)
            .or_insert_with(|| Folder::new(tree, root));
        let total = u64::from(root_folder.descendants);
        let count = u64::from(request.limit.min(256)).min(total.saturating_sub(request.first));
        let mut page = Page {
            generation: self.generation,
            revision: self.revision,
            first: request.first,
            total,
            rows: Vec::with_capacity(count as usize),
        };
        if count == 0 {
            return page;
        }

        let mut path = Vec::new();
        let mut id = root;
        let mut rank = request.first as u32;
        loop {
            let folder = folders.get_mut(&id).expect("open folder");
            folder.install_order(tree, id, self.sort);
            let (position, offset) = folder.layout.as_ref().unwrap().extras.locate(
                folder.slots.len(),
                rank,
                #[cfg(test)]
                &self.visits,
            );
            path.push((id, position + usize::from(offset != 0)));
            if offset == 0 {
                break;
            }
            id = folder.ordered_children()[position];
            rank = offset - 1;
        }

        while page.rows.len() < count as usize {
            let depth = path.len() as u32 - 1;
            let (id, position) = path.last_mut().expect("rank within the view");
            let folder = folders.get_mut(id).expect("open folder");
            folder.install_order(tree, *id, self.sort);
            #[cfg(test)]
            self.visits.set(self.visits.get() + 1);
            let Some(&node) = folder.ordered_children().get(*position) else {
                path.pop();
                continue;
            };
            *position += 1;
            let open = folder.expanded.contains_key(&node.0);
            page.rows
                .push(self.format_row(tree, node, depth, open, host, locale));
            if open {
                path.push((node, 0));
            }
        }
        page
    }

    fn format_row(
        &self,
        tree: &Tree,
        node: NodeId,
        depth: u32,
        open: bool,
        host: &dyn Host,
        locale: Locale,
    ) -> Row {
        #[cfg(test)]
        self.formatted.set(self.formatted.get() + 1);
        let totals = tree.totals(node);
        let parent = tree.parent(node).expect("the root is implicit");
        let share = parent_share(totals.allocated, tree.totals(parent).allocated);
        let modified = (totals.newest != i64::MIN).then_some(totals.newest);
        Row {
            key: RowKey {
                generation: self.generation,
                slot: node.0,
            },
            depth,
            is_directory: tree.flags(node).contains(Flags::DIRECTORY),
            expandable: tree.children(node).next().is_some(),
            open,
            allocated: totals.allocated,
            share,
            files: totals.files,
            modified,
            cells: RowCells {
                name: display_name(tree.name(node)),
                allocated: size(totals.allocated),
                share: format_share(locale, share),
                files: totals.files.to_string(),
                modified: format_date(locale, modified.and_then(|time| host.local_date(time))),
            },
        }
    }
}

struct Folder {
    slots: Vec<NodeId>,
    orders: HashMap<SortColumn, ChildOrder>,
    layout: Option<Layout>,
    expanded: BTreeMap<u32, u32>,
    descendants: u32,
    #[cfg(test)]
    sorts: usize,
}

impl Folder {
    fn new(tree: &Tree, node: NodeId) -> Self {
        let mut slots: Vec<_> = tree.children(node).collect();
        slots.sort_unstable_by_key(|node| node.0);
        Self {
            descendants: slots.len() as u32,
            slots,
            orders: HashMap::new(),
            layout: None,
            expanded: BTreeMap::new(),
            #[cfg(test)]
            sorts: 0,
        }
    }

    fn install_order(&mut self, tree: &Tree, parent: NodeId, sort: SortOrder) {
        if self
            .layout
            .as_ref()
            .is_some_and(|layout| layout.sort == sort)
        {
            return;
        }
        let order = self.orders.entry(sort.column).or_insert_with(|| {
            #[cfg(test)]
            {
                self.sorts += 1;
            }
            ChildOrder::new(tree, parent, &self.slots, sort.column)
        });
        let mut extras = Fenwick::default();
        for (&slot, &rows) in &self.expanded {
            let position = order.position(&self.slots, NodeId(slot), sort.descending);
            extras.update(self.slots.len(), position, Change { rows, add: true });
        }
        self.layout = Some(Layout { sort, extras });
    }

    fn ordered_children(&self) -> &[NodeId] {
        let sort = self.layout.as_ref().unwrap().sort;
        &self.orders[&sort.column].children[usize::from(sort.descending)]
    }

    fn change_weight(&mut self, child: NodeId, change: Change) {
        let rows = self.expanded.entry(child.0).or_default();
        *rows = change.apply(*rows);
        if *rows == 0 {
            self.expanded.remove(&child.0);
        }
        self.descendants = change.apply(self.descendants);
        let layout = self.layout.as_mut().unwrap();
        let sort = layout.sort;
        let position = self.orders[&sort.column].position(&self.slots, child, sort.descending);
        layout.extras.update(self.slots.len(), position, change);
    }
}

struct ChildOrder {
    children: [Vec<NodeId>; 2],
    positions: Vec<[u32; 2]>,
}

impl ChildOrder {
    fn new(tree: &Tree, parent: NodeId, slots: &[NodeId], column: SortColumn) -> Self {
        let parent_size = tree.totals(parent).allocated;
        let primary = |slot: u32| {
            let node = slots[slot as usize];
            let value = match column {
                SortColumn::Name => return (0, tree.name(node)),
                SortColumn::Allocated => i128::from(tree.totals(node).allocated),
                SortColumn::Share => {
                    parent_share(tree.totals(node).allocated, parent_size).map_or(-1, i128::from)
                }
                SortColumn::Files => i128::from(tree.totals(node).files),
                SortColumn::Modified => i128::from(tree.totals(node).newest),
            };
            (value, &[][..])
        };
        let mut ascending: Vec<_> = (0..slots.len() as u32).collect();
        ascending
            .sort_unstable_by_key(|&slot| (primary(slot), tree.name(slots[slot as usize]), slot));
        // Reverse groups of equal values, keeping the name and slot ties.
        let descending = ascending
            .chunk_by(|&a, &b| primary(a) == primary(b))
            .rev()
            .flatten()
            .copied();
        let mut positions = vec![[0; 2]; slots.len()];
        let mut children = [
            Vec::with_capacity(slots.len()),
            Vec::with_capacity(slots.len()),
        ];
        let ascending = ascending.iter().copied().map(|slot| (0, slot));
        let descending = descending.map(|slot| (1, slot));
        for (direction, slot) in ascending.chain(descending) {
            let ordered = &mut children[direction];
            positions[slot as usize][direction] = ordered.len() as u32;
            ordered.push(slots[slot as usize]);
        }
        Self {
            children,
            positions,
        }
    }

    fn position(&self, slots: &[NodeId], node: NodeId, descending: bool) -> usize {
        let slot = slots
            .binary_search_by_key(&node.0, |id| id.0)
            .expect("known child");
        self.positions[slot][usize::from(descending)] as usize
    }
}

struct Layout {
    sort: SortOrder,
    extras: Fenwick,
}

#[derive(Clone, Copy)]
struct Change {
    rows: u32,
    add: bool,
}

impl Change {
    fn apply(self, total: u32) -> u32 {
        if self.add {
            total + self.rows
        } else {
            total - self.rows
        }
    }
}

#[derive(Default)]
struct Fenwick {
    sums: HashMap<usize, u32>,
    #[cfg(test)]
    updates: usize,
}

impl Fenwick {
    fn update(&mut self, len: usize, position: usize, change: Change) {
        let mut index = position + 1;
        while index <= len {
            #[cfg(test)]
            {
                self.updates += 1;
            }
            let sum = self.sums.entry(index).or_default();
            *sum = change.apply(*sum);
            if *sum == 0 {
                self.sums.remove(&index);
            }
            index += index.isolate_lowest_one();
        }
    }

    fn locate(
        &self,
        len: usize,
        mut rank: u32,
        #[cfg(test)] visits: &std::cell::Cell<usize>,
    ) -> (usize, u32) {
        if self.sums.is_empty() {
            return (rank as usize, 0);
        }
        let mut position = 0;
        let mut width = 1 << len.ilog2();
        while width != 0 {
            #[cfg(test)]
            visits.set(visits.get() + 1);
            let end = position + width;
            if end <= len {
                // This block has one row per child plus its indexed extras.
                let rows = width as u32 + self.sums.get(&end).copied().unwrap_or(0);
                if rows <= rank {
                    position = end;
                    rank -= rows;
                }
            }
            width >>= 1;
        }
        (position, rank)
    }
}
