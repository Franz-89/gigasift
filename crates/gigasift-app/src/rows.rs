//! Rows of the folder tree in the current order.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

use crate::display::display_name;
use crate::host::Host;
use crate::programs::ProgramId;
use crate::selection::CheckState;
use crate::session::RowMove;
use crate::text::{Locale, format_date, format_share, format_size, grouped};

#[cfg(test)]
mod tests;

/// A row identity valid for one tree generation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RowKey {
    pub(crate) generation: u64,
    pub(crate) slot: u32,
}

impl RowKey {
    pub(crate) fn new(generation: u64, slot: u32) -> Self {
        Self { generation, slot }
    }

    pub fn parts(self) -> (u64, u32) {
        (self.generation, self.slot)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Viewport {
    pub first: u64,
    pub limit: u16,
}

impl Viewport {
    pub(crate) fn count(self, total: u64) -> usize {
        u64::from(self.limit.min(256)).min(total.saturating_sub(self.first)) as usize
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Page {
    pub generation: u64,
    pub revision: u64,
    pub sort: SortOrder,
    pub first: u64,
    pub total: u64,
    pub rows: Vec<Row>,
}

impl Page {
    pub fn suspend_checks(&mut self) {
        for row in &mut self.rows {
            row.check = CheckState::Unavailable;
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub key: RowKey,
    pub check: CheckState,
    /// Children of the implicit root have depth zero.
    pub depth: u32,
    pub is_directory: bool,
    pub expandable: bool,
    pub open: bool,
    /// The containing folder, for a search result's tooltip.
    pub folder_path: Option<String>,
    /// The program of which this is the folder, once the programs are known.
    pub program: Option<ProgramId>,
    pub allocated: u64,
    /// The part of the whole scan, in hundredths of a percent.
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
pub fn share_of(part: u64, total: u64) -> Option<u16> {
    let share = (u128::from(part) * 10_000).checked_div(u128::from(total))?;
    Some(share.min(u128::from(u16::MAX)) as u16)
}

impl RowMove {
    pub(crate) fn rank(self, rank: u64, total: u64, page: u16) -> Option<u64> {
        let step = u64::from(page.max(1));
        Some(
            match self {
                Self::Up => rank.saturating_sub(1),
                Self::Down => rank + 1,
                Self::PageUp => rank.saturating_sub(step),
                Self::PageDown => rank + step,
                Self::Home => 0,
                Self::End => total.saturating_sub(1),
                Self::Left | Self::Right => return None,
            }
            .min(total.saturating_sub(1)),
        )
    }
}

impl Viewport {
    pub(crate) fn reveal(&mut self, rank: u64, total: u64) {
        let limit = u64::from(self.limit.clamp(1, 256));
        self.first = self
            .first
            .clamp(rank.saturating_sub(limit - 1), rank)
            .min(total.saturating_sub(limit));
    }
}

pub(crate) fn sort_value(tree: &Tree, node: NodeId, column: SortColumn) -> (i128, &[u8]) {
    let value = match column {
        SortColumn::Name => return (0, tree.name(node)),
        // Every share is of the whole scan, so both columns have the same order.
        SortColumn::Allocated | SortColumn::Share => i128::from(tree.totals(node).allocated),
        SortColumn::Files => i128::from(tree.totals(node).files),
        SortColumn::Modified => i128::from(tree.totals(node).newest),
    };
    (value, &[])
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
    current: Option<NodeId>,
    folders: RefCell<HashMap<NodeId, Folder>>,
    #[cfg(test)]
    restored_listings: usize,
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
            current: None,
            folders: RefCell::default(),
            #[cfg(test)]
            restored_listings: 0,
            #[cfg(test)]
            visits: std::cell::Cell::new(0),
            #[cfg(test)]
            formatted: std::cell::Cell::new(0),
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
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
        if !is_visible(tree, folders, node) {
            return false;
        }

        let folder = folders
            .entry(node)
            .or_insert_with(|| Folder::new(tree, node));
        if open {
            folder.install_order(tree, self.sort);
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
            folder.install_order(tree, self.sort);
            folder.change_weight(child, change);
            child = id;
            ancestor = tree.parent(id);
        }
        if !open
            && let Some(current) = self.current
            && std::iter::successors(tree.parent(current), |&id| tree.parent(id))
                .any(|id| id == node)
        {
            self.current = Some(node);
        }
        self.revision += 1;
        true
    }

    pub(crate) fn set_sort(&mut self, sort: SortOrder) {
        if self.sort == sort {
            return;
        }
        self.sort = sort;
        self.revision += 1;
    }

    pub(crate) fn set_current(&mut self, tree: &Tree, row: RowKey) -> bool {
        let node = NodeId(row.slot);
        if row.generation != self.generation
            || node == tree.root()
            || !tree.contains(node)
            || self.current == Some(node)
            || !is_visible(tree, self.folders.get_mut(), node)
        {
            return false;
        }
        self.current = Some(node);
        true
    }

    /// Makes the node current, with every folder above it open.
    pub(crate) fn show(&mut self, tree: &Tree, node: NodeId) {
        let mut above: Vec<_> = std::iter::successors(tree.parent(node), |&id| tree.parent(id))
            .filter(|&id| id != tree.root())
            .collect();
        while let Some(folder) = above.pop() {
            self.set_open(tree, RowKey::new(self.generation, folder.0), true);
        }
        self.set_current(tree, RowKey::new(self.generation, node.0));
    }

    /// Brings the current row into view.
    pub(crate) fn reveal_current(&mut self, tree: &Tree, viewport: &mut Viewport) {
        if let Some(row) = self.current(tree) {
            self.reveal(tree, row, viewport);
        }
    }

    pub(crate) fn current(&mut self, tree: &Tree) -> Option<RowKey> {
        let node = self.current.or_else(|| {
            let root = tree.root();
            let folder = self
                .folders
                .get_mut()
                .entry(root)
                .or_insert_with(|| Folder::new(tree, root));
            if folder.slots.is_empty() {
                return None;
            }
            folder.install_order(tree, self.sort);
            folder.ordered_children().first().copied()
        })?;
        self.current = Some(node);
        Some(RowKey::new(self.generation, node.0))
    }

    pub(crate) fn node(&self, tree: &Tree, row: RowKey) -> Option<NodeId> {
        let node = NodeId(row.slot);
        (row.generation == self.generation
            && node != tree.root()
            && tree.contains(node)
            && is_visible(tree, &self.folders.borrow(), node))
        .then_some(node)
    }

    fn rank(&self, tree: &Tree, mut node: NodeId) -> u64 {
        let mut rank = 0;
        let mut folders = self.folders.borrow_mut();
        while let Some(parent) = tree.parent(node) {
            let folder = folders.get_mut(&parent).expect("visible row's parent");
            folder.install_order(tree, self.sort);
            let order = &folder.orders[&self.sort.column];
            let position = order.position(&folder.slots, node, self.sort.descending);
            let extras = &folder.layout.as_ref().unwrap().extras;
            rank += position as u64 + u64::from(extras.before(position));
            rank += u64::from(parent != tree.root());
            node = parent;
        }
        rank
    }

    fn reveal(&self, tree: &Tree, row: RowKey, viewport: &mut Viewport) {
        let rank = self.rank(tree, NodeId(row.slot));
        let total = self.folders.borrow()[&tree.root()].descendants;
        viewport.reveal(rank, u64::from(total));
    }

    pub(crate) fn open_branch(
        &mut self,
        tree: &Tree,
        row: Option<RowKey>,
        toggle: bool,
        viewport: &mut Viewport,
    ) {
        let Some(row) = row.or_else(|| self.current(tree)) else {
            return;
        };
        let Some(node) = self.node(tree, row) else {
            return;
        };
        if !tree.flags(node).contains(Flags::DIRECTORY) {
            return;
        }
        let open = self.is_open(tree, node);
        self.set_current(tree, row);
        self.set_open(tree, row, !toggle || !open);
        self.reveal(tree, row, viewport);
    }

    fn is_open(&self, tree: &Tree, node: NodeId) -> bool {
        tree.parent(node).is_some_and(|parent| {
            self.folders
                .borrow()
                .get(&parent)
                .is_some_and(|folder| folder.expanded.contains_key(&node.0))
        })
    }

    pub(crate) fn navigate(&mut self, tree: &Tree, movement: RowMove, viewport: &mut Viewport) {
        let Some(row) = self.current(tree) else {
            return;
        };
        let node = NodeId(row.slot);
        let open = self.is_open(tree, node);
        let total = u64::from(self.folders.borrow()[&tree.root()].descendants);
        let target = match movement {
            RowMove::Left if open => {
                self.set_open(tree, row, false);
                Some(node)
            }
            RowMove::Left => tree.parent(node).filter(|&parent| parent != tree.root()),
            RowMove::Right if !open => self.set_open(tree, row, true).then_some(node),
            RowMove::Right => {
                let folder = self.folders.get_mut().get_mut(&node).expect("open branch");
                folder.install_order(tree, self.sort);
                folder.ordered_children().first().copied()
            }
            movement => {
                let rank = self.rank(tree, node);
                let next = movement.rank(rank, total, viewport.limit).unwrap();
                let mut folders = self.folders.borrow_mut();
                let path = self.seek(tree, &mut folders, next as u32);
                let (parent, position) = path[path.len() - 1];
                Some(folders[&parent].ordered_children()[position])
            }
        };
        if let Some(node) = target {
            let row = RowKey::new(self.generation, node.0);
            self.set_current(tree, row);
            self.reveal(tree, row, viewport);
        }
    }

    pub(crate) fn remember(&self, tree: &Tree) -> FolderMemory {
        let mut memory = FolderMemory {
            root: tree.name(tree.root()).to_vec(),
            paths: vec![SavedPath::default()],
        };
        for &slot in self
            .folders
            .borrow()
            .values()
            .flat_map(|folder| folder.expanded.keys())
        {
            memory.insert(&tree.path(NodeId(slot)), false);
        }
        if let Some(node) = self.current {
            memory.insert(&tree.path(node), true);
        }
        memory
    }

    pub(crate) fn restore(&mut self, tree: &Tree, memory: FolderMemory) {
        let folders = self.folders.get_mut();
        folders.clear();
        self.current = None;
        if memory.root != tree.name(tree.root()) {
            return;
        }

        let mut matched = vec![(tree.root(), 0, None)];
        let mut index = 0;
        while let Some(&(node, saved, _)) = matched.get(index) {
            let path = &memory.paths[saved];
            if path.current && node != tree.root() {
                self.current = Some(node);
            }
            if path.open || !path.children.is_empty() {
                let folder = Folder::new(tree, node);
                #[cfg(test)]
                {
                    self.restored_listings += 1;
                }
                for &child in &folder.slots {
                    if let Some(&next) = path.children.get(tree.name(child)) {
                        matched.push((child, next, Some(node)));
                    }
                }
                folders.insert(node, folder);
            }
            index += 1;
        }

        // Fill counts from the leaves up, including open branches under closed ones.
        for (node, saved, parent) in matched.into_iter().rev() {
            if memory.paths[saved].open
                && let Some(parent) = parent
                && let Some(folder) = folders.get(&node)
                && folder.descendants > 0
            {
                let rows = folder.descendants;
                let parent = folders.get_mut(&parent).expect("matched parent");
                parent.expanded.insert(node.0, rows);
                parent.descendants += rows;
            }
        }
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
        let count = request.count(total);
        let mut page = Page {
            generation: self.generation,
            revision: self.revision,
            sort: self.sort,
            first: request.first,
            total,
            rows: Vec::with_capacity(count),
        };
        if count == 0 {
            return page;
        }

        let mut path = self.seek(tree, &mut folders, request.first as u32);

        while page.rows.len() < count {
            let depth = path.len() as u32 - 1;
            let (id, position) = path.last_mut().expect("rank within the view");
            let folder = folders.get_mut(id).expect("open folder");
            folder.install_order(tree, self.sort);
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

    fn seek(
        &self,
        tree: &Tree,
        folders: &mut HashMap<NodeId, Folder>,
        mut rank: u32,
    ) -> Vec<(NodeId, usize)> {
        let mut path = Vec::new();
        let mut id = tree.root();
        loop {
            let folder = folders.get_mut(&id).expect("open folder");
            folder.install_order(tree, self.sort);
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

        path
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
        format_row(
            tree,
            RowKey::new(self.generation, node.0),
            depth,
            open,
            None,
            host,
            locale,
        )
    }
}

pub(crate) fn format_row(
    tree: &Tree,
    key: RowKey,
    depth: u32,
    open: bool,
    folder_path: Option<String>,
    host: &dyn Host,
    locale: Locale,
) -> Row {
    let node = NodeId(key.slot);
    let totals = tree.totals(node);
    let share = share_of(totals.allocated, tree.totals(tree.root()).allocated);
    let modified = (totals.newest != i64::MIN).then_some(totals.newest);
    Row {
        key,
        check: CheckState::Unavailable,
        depth,
        is_directory: tree.flags(node).contains(Flags::DIRECTORY),
        expandable: folder_path.is_none() && tree.children(node).next().is_some(),
        open,
        folder_path,
        program: None,
        allocated: totals.allocated,
        share,
        files: totals.files,
        modified,
        cells: RowCells {
            name: display_name(tree.name(node)),
            allocated: format_size(locale, totals.allocated),
            share: format_share(locale, share, totals.allocated),
            files: grouped(locale, totals.files),
            modified: format_date(locale, modified.and_then(|time| host.local_date(time))),
        },
    }
}

fn is_visible(tree: &Tree, folders: &HashMap<NodeId, Folder>, mut node: NodeId) -> bool {
    while let Some(parent) = tree.parent(node) {
        let Some(grandparent) = tree.parent(parent) else {
            break;
        };
        if !folders
            .get(&grandparent)
            .is_some_and(|folder| folder.expanded.contains_key(&parent.0))
        {
            return false;
        }
        node = parent;
    }
    true
}

pub(crate) struct FolderMemory {
    root: Vec<u8>,
    paths: Vec<SavedPath>,
}

#[derive(Default)]
struct SavedPath {
    children: HashMap<Vec<u8>, usize>,
    open: bool,
    current: bool,
}

impl FolderMemory {
    fn insert(&mut self, path: &[&[u8]], current: bool) {
        let mut index = 0;
        for name in &path[1..] {
            index = if let Some(&child) = self.paths[index].children.get(*name) {
                child
            } else {
                let child = self.paths.len();
                self.paths[index].children.insert(name.to_vec(), child);
                self.paths.push(SavedPath::default());
                child
            };
            self.paths[index].current |= current;
        }
        self.paths[index].open |= !current;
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

    fn install_order(&mut self, tree: &Tree, sort: SortOrder) {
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
            ChildOrder::new(tree, &self.slots, sort.column)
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
    fn new(tree: &Tree, slots: &[NodeId], column: SortColumn) -> Self {
        let primary = |slot: u32| sort_value(tree, slots[slot as usize], column);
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

    fn before(&self, mut end: usize) -> u32 {
        let mut sum = 0;
        while end != 0 {
            sum += self.sums.get(&end).copied().unwrap_or(0);
            end -= end.isolate_lowest_one();
        }
        sum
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
