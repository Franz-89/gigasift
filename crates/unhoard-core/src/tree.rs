//! Compact file tree: one vector of nodes and one block of name bytes.
//!
//! Depth comes from the disk and is unbounded, so nothing here recurses over it.

mod apply;

use std::collections::HashMap;
use std::convert::Infallible;
use std::iter;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::record::{Flags, Record};

pub(crate) mod stored;

const NONE: u32 = u32::MAX;
const ROOT: u32 = 0;
/// Longest name a node's 32-bit length can describe.
const NAME_LIMIT: usize = u32::MAX as usize;
const ORPHANS_FILE_ID: u64 = u64::MAX;
/// A real entry can have this name too: [`Tree::is_unplaced`] tells them apart.
const ORPHANS_NAME: &[u8] = b"<orphans>";

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct NodeId(pub u32);

/// Sums stop at `u64::MAX` (`u32::MAX` entries for the counts): a value at the
/// limit means "at least this much". An update must therefore recompute the
/// ancestors from their children and never subtract from them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Totals {
    pub logical: u64,
    pub allocated: u64,
    /// Entries that are not directories, each file counted under one of its names.
    pub files: u64,
    pub dirs: u64,
    /// Latest modification time, in Unix seconds; `i64::MIN` if none is known.
    pub newest: i64,
}

/// The values of one entry, without anything below it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Own {
    pub logical: u64,
    pub allocated: u64,
    /// Unix seconds; `i64::MIN` if unknown.
    pub modified: i64,
}

/// The sizes, counts and time of a node include everything below it.
struct Node {
    file_id: u64,
    logical: u64,
    allocated: u64,
    newest: i64,
    files: u32,
    dirs: u32,
    parent: u32,
    first_child: u32,
    next_sibling: u32,
    name_start: u64,
    name_len: u32,
    flags: Flags,
}

/// A directory's own values, which its node loses to the totals.
struct Directory {
    node: u32,
    own: Own,
}

/// Collects records in any order and links them into a [`Tree`].
pub struct TreeBuilder {
    nodes: Vec<Node>,
    names: Vec<u8>,
    /// Parent file id of each node, until `finish` turns it into an index.
    parent_ids: Vec<u64>,
    /// Nodes that are not the first name of their record, in ascending order.
    further_links: Vec<u32>,
    /// Both limits are lowered only by tests.
    node_limit: usize,
    name_limit: usize,
    skipped: u64,
    /// The root is there from the start, its own values only with its record.
    has_root_record: bool,
}

impl TreeBuilder {
    /// The root is the folder the user chose to scan: it always takes children
    /// and never carries [`Flags::LINK`], even if it is one.
    pub fn new(root_file_id: u64, root_name: &[u8]) -> Self {
        Self::with_name_limit(root_file_id, root_name, NAME_LIMIT)
    }

    fn with_name_limit(root_file_id: u64, root_name: &[u8], name_limit: usize) -> Self {
        let mut builder = Self {
            nodes: Vec::new(),
            names: Vec::new(),
            parent_ids: Vec::new(),
            further_links: Vec::new(),
            // Indices are 32-bit and `NONE` is reserved.
            node_limit: NONE as usize,
            name_limit,
            skipped: 0,
            has_root_record: false,
        };
        let root = Node {
            file_id: root_file_id,
            logical: 0,
            allocated: 0,
            newest: i64::MIN,
            files: 0,
            dirs: 1,
            parent: NONE,
            first_child: NONE,
            next_sibling: NONE,
            name_start: 0,
            name_len: 0,
            flags: Flags::DIRECTORY,
        };
        // The root cannot be left out, so a name too long for it is cut.
        let kept = &root_name[..root_name.len().min(name_limit)];
        builder.skipped = u64::from(kept.len() < root_name.len());
        builder.push(root, kept, root_file_id);
        builder
    }

    /// The file id of each entry added so far. The root comes first, once its record has been
    /// added.
    pub fn file_ids(&self) -> impl Iterator<Item = u64> + '_ {
        let nodes = self.nodes.iter().skip(usize::from(!self.has_root_record));
        nodes.map(|node| node.file_id)
    }

    /// Adds every name of a record. A file id may come more than once.
    ///
    /// What the tree cannot hold is counted in [`Tree::skipped`].
    pub fn add(&mut self, record: &Record<'_>) {
        let flags = Flags(record.flags.0 & !(Flags::EXTRA_NAME.0 | Flags::SYNTHETIC.0));
        if record.file_id == self.nodes[ROOT as usize].file_id {
            self.has_root_record = true;
            let root = &mut self.nodes[ROOT as usize];
            root.logical = record.logical;
            root.allocated = record.allocated;
            root.newest = record.modified;
            root.flags = Flags(flags.0 & !Flags::LINK.0) | Flags::DIRECTORY;
            return;
        }
        if record.links.is_empty() {
            self.skipped += 1;
        }
        let is_directory = flags.contains(Flags::DIRECTORY);
        let mut first = true;
        for link in record.links {
            if !stored::is_component(link.name) {
                self.skipped += 1;
                continue;
            }
            let node = Node {
                file_id: record.file_id,
                logical: record.logical,
                allocated: record.allocated,
                newest: record.modified,
                files: u32::from(!is_directory),
                dirs: u32::from(is_directory),
                parent: NONE,
                first_child: NONE,
                next_sibling: NONE,
                name_start: 0,
                name_len: 0,
                flags,
            };
            // One more slot is kept for the orphans node.
            if self.nodes.len() + 1 < self.node_limit && link.name.len() <= self.name_limit {
                if !first {
                    self.further_links.push(self.nodes.len() as u32);
                }
                first = false;
                self.push(node, link.name, link.parent_id);
            } else {
                self.skipped += 1;
            }
        }
    }

    /// Links the records into a tree. Of the names of a file only one carries
    /// its sizes: the first link if a single record holds them all, or else the
    /// name with the smallest path, so that the order of arrival does not count.
    /// A directory that comes twice keeps its first.
    pub fn finish(self) -> Tree {
        let Ok(tree) = self.try_finish(|| Ok::<_, Infallible>(()));
        tree
    }

    /// Like [`finish`](Self::finish), which can take seconds for millions of
    /// entries, but asks `go_on` between the steps and stops at its error.
    pub fn try_finish<E>(self, go_on: impl Fn() -> Result<(), E>) -> Result<Tree, E> {
        self.try_finish_settling(go_on, |_, _| None)
    }

    /// Like [`try_finish`](Self::try_finish), for records that can be out of date.
    ///
    /// `settle` is called once for every file, never a folder, whose several
    /// records report different values, with each name and what was reported
    /// for it, in the order of their paths, so that the first carries the sizes.
    /// What it returns replaces that name's values, and the time of the others.
    /// The tree it is given is not summed up yet: only [`Tree::path`],
    /// [`Tree::parent`], [`Tree::file_id`] and [`Tree::is_unplaced`] answer.
    pub fn try_finish_settling<E>(
        mut self,
        go_on: impl Fn() -> Result<(), E>,
        mut settle: impl FnMut(&Tree, &[(NodeId, Own)]) -> Option<Own>,
    ) -> Result<Tree, E> {
        go_on()?;
        let by_file_id = self.index_by_file_id();
        go_on()?;
        let orphaned = self.resolve_parents(&by_file_id);
        go_on()?;
        let by_file_id = by_file_id.into_iter().map(|(_, n)| n).collect();
        let orphaned_cycles = self.cycle_members();
        go_on()?;

        let mut tree = Tree {
            nodes: self.nodes,
            names: self.names,
            by_file_id,
            directories: Vec::new(),
            adopted: Vec::new(),
            orphans: None,
            skipped: self.skipped,
            free: Vec::new(),
            dead_name_bytes: 0,
            number: next_number(),
            updates: 0,
            taken_again: Default::default(),
        };
        if !orphaned.is_empty() || !orphaned_cycles.is_empty() {
            let mut adopted: Vec<(u32, u64)> = orphaned
                .into_iter()
                .chain(orphaned_cycles)
                .map(|n| (n, self.parent_ids[n as usize]))
                .collect();
            adopted.sort_unstable();
            tree.adopt(adopted);
        }
        // Not needed any more, and the steps to come need memory of their own.
        drop(self.parent_ids);
        // Once every node has the parent it will keep, as paths decide.
        let (names, ends) = tree.mark_extra_names(&self.further_links);
        drop(self.further_links);
        let mut start = 0;
        for end in ends {
            let names = &names[start..end];
            start = end;
            if let Some(own) = settle(&tree, names) {
                for &(NodeId(n), _) in names {
                    tree.nodes[n as usize].newest = own.modified;
                }
                let node = &mut tree.nodes[names[0].0.0 as usize];
                node.logical = own.logical;
                node.allocated = own.allocated;
            }
        }
        drop(names);
        go_on()?;
        tree.link_children();
        // Before the sums, while every node still holds its own values.
        tree.keep_directory_values();
        go_on()?;
        tree.sum_totals();
        tree.nodes.shrink_to_fit();
        tree.names.shrink_to_fit();
        Ok(tree)
    }

    fn push(&mut self, mut node: Node, name: &[u8], parent_id: u64) {
        node.name_start = self.names.len() as u64;
        node.name_len = name.len() as u32;
        self.names.extend_from_slice(name);
        self.nodes.push(node);
        self.parent_ids.push(parent_id);
    }

    /// File ids with their node indices, sorted by file id, then by arrival.
    ///
    /// The ids are there because looking each up in its node, all over the
    /// memory, takes most of the time of sorting and searching.
    fn index_by_file_id(&self) -> Vec<(u64, u32)> {
        let ids = self.nodes.iter().map(|node| node.file_id);
        let mut index: Vec<_> = ids.zip(0..).collect();
        index.sort_unstable();
        index
    }

    /// Sets the parent of every node and returns those whose parent is not a
    /// known directory. Links are never followed, so they hold nothing.
    fn resolve_parents(&mut self, by_file_id: &[(u64, u32)]) -> Vec<u32> {
        let mut orphaned = Vec::new();
        for (i, &parent_id) in self.parent_ids.iter().enumerate().skip(1) {
            let first = by_file_id.partition_point(|&(id, _)| id < parent_id);
            // The id first: the node is elsewhere in memory.
            let parent = by_file_id.get(first).filter(|&&(id, n)| {
                id == parent_id && {
                    let flags = self.nodes[n as usize].flags;
                    flags.contains(Flags::DIRECTORY) && !flags.contains(Flags::LINK)
                }
            });
            match parent {
                Some(&(_, parent)) => self.nodes[i].parent = parent,
                None => orphaned.push(i as u32),
            }
        }
        orphaned
    }

    /// Returns the nodes that are their own ancestor.
    fn cycle_members(&self) -> Vec<u32> {
        #[derive(Clone, Copy, PartialEq)]
        enum State {
            New,
            OnPath,
            Done,
        }

        let mut states = vec![State::New; self.nodes.len()];
        let mut path = Vec::new();
        let mut members = Vec::new();
        for start in 0..self.nodes.len() as u32 {
            let mut at = start;
            while at != NONE && states[at as usize] == State::New {
                states[at as usize] = State::OnPath;
                path.push(at);
                at = self.nodes[at as usize].parent;
            }
            // Coming back to the current path closes a cycle that starts there.
            if at != NONE && states[at as usize] == State::OnPath {
                members.extend(path.iter().copied().skip_while(|&n| n != at));
            }
            for n in path.drain(..) {
                states[n as usize] = State::Done;
            }
        }
        members
    }
}

pub struct Tree {
    nodes: Vec<Node>,
    names: Vec<u8>,
    /// Node indices sorted by file id; the synthetic node is left out.
    by_file_id: Vec<u32>,
    /// Every directory, sorted by node index.
    directories: Vec<Directory>,
    /// Nodes moved under the orphans node and the parent id each one named,
    /// sorted by node index.
    adopted: Vec<(u32, u64)>,
    orphans: Option<NodeId>,
    skipped: u64,
    /// Slots left by removed nodes, waiting to be used again.
    free: Vec<u32>,
    dead_name_bytes: u64,
    number: u64,
    /// How many times changes were applied.
    updates: u64,
    /// The slots that were given to a node again, and at which of the updates
    /// last.
    taken_again: HashMap<u32, u64>,
}

/// A number no tree of the process has had yet.
fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Tree {
    /// Tells this tree from every other one of the process, also one of the same
    /// entries: each tree built or loaded has its own. [`apply`](Self::apply)
    /// keeps it, and it is not saved.
    pub fn number(&self) -> u64 {
        self.number
    }

    /// How many times [`apply`](Self::apply) was given changes. It is not saved.
    pub fn updates(&self) -> u64 {
        self.updates
    }

    /// Whether the id was given again, to a node that is not the one it named
    /// before, in an update after the first `updates`: see
    /// [`updates`](Self::updates). What held the id from then is about another
    /// node.
    pub fn taken_again_since(&self, id: NodeId, updates: u64) -> bool {
        self.taken_again.get(&id.0).is_some_and(|&at| at > updates)
    }

    pub fn root(&self) -> NodeId {
        NodeId(ROOT)
    }

    /// Number of nodes, the root and the synthetic ones included. After
    /// [`apply`](Self::apply) ids are not necessarily below it: see
    /// [`id_limit`](Self::id_limit).
    #[allow(clippy::len_without_is_empty)] // The root is always there.
    pub fn len(&self) -> usize {
        self.nodes.len() - self.free.len()
    }

    /// Every node id is below this, to size a table indexed by node. After
    /// [`apply`](Self::apply) some of the ids below it may name no node.
    pub fn id_limit(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the id names a node. The other methods must not be given one that
    /// does not.
    pub fn contains(&self, id: NodeId) -> bool {
        // What a removed node leaves behind hangs nowhere, like the root.
        id.0 == ROOT
            || self
                .nodes
                .get(id.0 as usize)
                .is_some_and(|node| node.parent != NONE)
    }

    pub fn name(&self, id: NodeId) -> &[u8] {
        let node = self.node(id);
        &self.names[node.name_start as usize..][..node.name_len as usize]
    }

    pub fn flags(&self, id: NodeId) -> Flags {
        self.node(id).flags
    }

    pub fn file_id(&self, id: NodeId) -> u64 {
        self.node(id).file_id
    }

    /// Totals of the node and everything below it.
    pub fn totals(&self, id: NodeId) -> Totals {
        let node = self.node(id);
        Totals {
            logical: node.logical,
            allocated: node.allocated,
            files: u64::from(node.files),
            dirs: u64::from(node.dirs),
            newest: node.newest,
        }
    }

    /// Values of the node alone. A further name of a file weighs nothing.
    pub fn own(&self, id: NodeId) -> Own {
        match self.directories.binary_search_by_key(&id.0, |d| d.node) {
            Ok(found) => self.directories[found].own,
            // Anything else is a leaf, so its totals are its own values.
            Err(_) => own_of(self.node(id)),
        }
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        some_node(self.node(id).parent)
    }

    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        iter::successors(some_node(self.node(id).first_child), |&child| {
            some_node(self.node(child).next_sibling)
        })
    }

    /// Name of every component, the root first.
    ///
    /// The names are bytes from the disk or from a saved scan. Before acting on
    /// a path, platform code must refuse a component below the root that its
    /// system would read as more than one name, such as one with `\` on
    /// Windows: a saved scan keeps it, because it is a legal name elsewhere.
    pub fn path(&self, id: NodeId) -> Vec<&[u8]> {
        let mut path: Vec<&[u8]> = iter::successors(Some(id), |&n| self.parent(n))
            .map(|n| self.name(n))
            .collect();
        path.reverse();
        path
    }

    /// Every name of a file.
    pub fn nodes_of(&self, file_id: u64) -> Vec<NodeId> {
        let id_of = |n: u32| self.nodes[n as usize].file_id;
        let first = self.by_file_id.partition_point(|&n| id_of(n) < file_id);
        self.by_file_id[first..]
            .iter()
            .take_while(|&&n| id_of(n) == file_id)
            .map(|&n| NodeId(n))
            .collect()
    }

    /// Synthetic child of the root that holds what has no reachable parent.
    pub fn orphans(&self) -> Option<NodeId> {
        self.orphans
    }

    /// Whether the node is the synthetic one or below it. The [`path`](Self::path)
    /// of such a node does not exist on the disk and must not be used on it.
    pub fn is_unplaced(&self, id: NodeId) -> bool {
        iter::successors(Some(id), |&n| self.parent(n)).any(|n| Some(n) == self.orphans)
    }

    /// Parent file id named by a node that was moved under the orphans node.
    pub fn adopted_parent_id(&self, id: NodeId) -> Option<u64> {
        let found = self.adopted.binary_search_by_key(&id.0, |&(n, _)| n).ok()?;
        Some(self.adopted[found].1)
    }

    /// Names that did not fit the tree (a root name is kept, cut short) or are
    /// not one path component (empty, `.`, `..`, or with NUL or `/`), records
    /// that came without any, and what a scanner reported with
    /// [`add_skipped`](Self::add_skipped), such as entries it could not read.
    /// The totals miss what was left out.
    ///
    /// The counter only grows: it tells that something was left out, not how
    /// many files are missing now.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Counts in [`skipped`](Self::skipped) what a scanner could not give the tree, so that
    /// a saved scan still tells of it.
    pub fn add_skipped(&mut self, count: u64) {
        self.skipped = self.skipped.saturating_add(count);
    }

    /// Memory reserved by the tree on the heap.
    pub fn heap_bytes(&self) -> usize {
        self.nodes.capacity() * size_of::<Node>()
            + self.names.capacity()
            + self.by_file_id.capacity() * size_of::<u32>()
            + self.directories.capacity() * size_of::<Directory>()
            + self.adopted.capacity() * size_of::<(u32, u64)>()
            + self.free.capacity() * size_of::<u32>()
            + self.taken_again.capacity() * size_of::<(u32, u64)>()
    }

    fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.0 as usize]
    }

    fn adopt(&mut self, adopted: Vec<(u32, u64)>) {
        let orphans = self.nodes.len() as u32;
        self.nodes.reserve_exact(1);
        self.nodes.push(Node {
            file_id: ORPHANS_FILE_ID,
            logical: 0,
            allocated: 0,
            newest: i64::MIN,
            files: 0,
            dirs: 0,
            parent: ROOT,
            first_child: NONE,
            next_sibling: NONE,
            name_start: self.names.len() as u64,
            name_len: ORPHANS_NAME.len() as u32,
            flags: Flags::DIRECTORY | Flags::SYNTHETIC,
        });
        self.names.extend_from_slice(ORPHANS_NAME);
        for &(child, _) in &adopted {
            self.nodes[child as usize].parent = orphans;
        }
        self.adopted = adopted;
        self.adopted.shrink_to_fit();
        self.orphans = Some(NodeId(orphans));
    }

    /// One name of each file keeps the sizes; the others weigh nothing.
    ///
    /// Returns the names of every file whose records differ, in the order of
    /// their paths, so that the one that keeps the sizes is first, each with
    /// what it had. The names of all such files are in one list, with the place
    /// where those of each file end.
    fn mark_extra_names(&mut self, further_links: &[u32]) -> (Vec<(NodeId, Own)>, Vec<usize>) {
        let by_file_id = std::mem::take(&mut self.by_file_id);
        let same_file =
            |&a: &u32, &b: &u32| self.nodes[a as usize].file_id == self.nodes[b as usize].file_id;
        let shared: Vec<&[u32]> = by_file_id
            .chunk_by(same_file)
            .filter(|names| names.len() > 1)
            .collect();
        let from_several_records = |names: &[u32]| {
            let records = names
                .iter()
                .filter(|n| further_links.binary_search(n).is_err());
            records.count() > 1
        };
        // A directory has one name; one listed twice was moved during the scan,
        // and what it holds is already under the first.
        let is_file = |n: u32| !self.nodes[n as usize].flags.contains(Flags::DIRECTORY);
        let contested: Vec<u32> = shared
            .iter()
            .filter(|names| is_file(names[0]) && from_several_records(names))
            .flat_map(|names| names.iter().copied())
            .collect();
        let ranks = self.path_ranks(&contested);
        let rank = |n: u32| {
            let found = ranks.binary_search_by_key(&n, |&(node, _)| node);
            found.map_or(u32::MAX, |at| ranks[at].1)
        };

        let mut extra = Vec::new();
        let mut differing = Vec::new();
        let mut ends = Vec::new();
        for names in shared {
            // Names that were not ranked tie, and the first of equals is taken.
            let Some(kept) = names.iter().copied().min_by_key(|&n| rank(n)) else {
                continue;
            };
            let others = names.iter().copied().filter(|&n| n != kept);
            let own = |n: u32| own_of(&self.nodes[n as usize]);
            if is_file(kept) && others.clone().any(|n| own(n) != own(kept)) {
                let start = differing.len();
                differing.extend(names.iter().map(|&n| (NodeId(n), own(n))));
                // Stable, so that the name that keeps the sizes stays first.
                differing[start..].sort_by_key(|&(NodeId(n), _)| (n != kept, rank(n)));
                ends.push(differing.len());
            }
            extra.extend(others);
        }
        for n in extra {
            let node = &mut self.nodes[n as usize];
            node.flags = node.flags | Flags::EXTRA_NAME;
            node.logical = 0;
            node.allocated = 0;
            node.files = 0;
            node.dirs = 0;
        }
        self.by_file_id = by_file_id;
        (differing, ends)
    }

    /// The place of each given node, and of its ancestors, among their paths
    /// compared component by component. Sorted by node index.
    fn path_ranks(&self, nodes: &[u32]) -> Vec<(u32, u32)> {
        if nodes.is_empty() {
            return Vec::new();
        }
        // Each ancestor once: comparing whole paths would cost their depth for
        // every name, and depth is not bounded.
        let mut taken = vec![false; self.nodes.len()];
        let mut branch = Vec::new();
        for &start in nodes {
            let mut at = start;
            while at != ROOT && !taken[at as usize] {
                taken[at as usize] = true;
                branch.push(at);
                at = self.nodes[at as usize].parent;
            }
        }
        drop(taken);
        let parent = |n: u32| self.nodes[n as usize].parent;
        let key = |n: u32| (parent(n), self.name(NodeId(n)), n);
        branch.sort_unstable_by(|&a, &b| key(a).cmp(&key(b)));
        let children = |of: u32| {
            let first = branch.partition_point(|&n| parent(n) < of);
            let end = branch.partition_point(|&n| parent(n) <= of);
            branch[first..end].iter().rev().copied()
        };

        // A walk that visits a folder before its entries, and those by name.
        let mut ranks = Vec::with_capacity(branch.len());
        let mut to_visit: Vec<u32> = children(ROOT).collect();
        while let Some(n) = to_visit.pop() {
            ranks.push((n, ranks.len() as u32));
            // Most of a branch is the files at its ends, which hold nothing.
            if self.nodes[n as usize].flags.contains(Flags::DIRECTORY) {
                to_visit.extend(children(n));
            }
        }
        ranks.sort_unstable();
        ranks
    }

    fn link_children(&mut self) {
        // Backwards, so that prepending leaves the children in arrival order.
        for i in (1..self.nodes.len()).rev() {
            let parent = self.nodes[i].parent as usize;
            self.nodes[i].next_sibling = self.nodes[parent].first_child;
            self.nodes[parent].first_child = i as u32;
        }
    }

    fn keep_directory_values(&mut self) {
        let is_directory = |node: &Node| node.flags.contains(Flags::DIRECTORY);
        let count = self.nodes.iter().filter(|n| is_directory(n)).count();
        self.directories.reserve_exact(count);
        for (i, node) in self.nodes.iter().enumerate() {
            if is_directory(node) {
                self.directories.push(Directory {
                    node: i as u32,
                    own: own_of(node),
                });
            }
        }
    }

    /// Adds every node into its parent, the deepest first.
    fn sum_totals(&mut self) {
        let mut order = Vec::with_capacity(self.nodes.len());
        order.push(self.root());
        let mut next = 0;
        while let Some(&id) = order.get(next) {
            order.extend(self.children(id));
            next += 1;
        }
        for &NodeId(i) in order.iter().skip(1).rev() {
            self.add_to_parent(i as usize);
        }
    }

    fn add_to_parent(&mut self, i: usize) {
        let child = &self.nodes[i];
        let (logical, allocated, newest) = (child.logical, child.allocated, child.newest);
        let (files, dirs) = (child.files, child.dirs);
        let parent = child.parent as usize;
        let parent = &mut self.nodes[parent];
        // Sizes come from the disk and are not trusted to add up.
        parent.logical = parent.logical.saturating_add(logical);
        parent.allocated = parent.allocated.saturating_add(allocated);
        parent.files = parent.files.saturating_add(files);
        parent.dirs = parent.dirs.saturating_add(dirs);
        parent.newest = parent.newest.max(newest);
    }
}

fn own_of(node: &Node) -> Own {
    Own {
        logical: node.logical,
        allocated: node.allocated,
        modified: node.newest,
    }
}

fn some_node(index: u32) -> Option<NodeId> {
    (index != NONE).then_some(NodeId(index))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Link;

    #[test]
    fn records_that_differ_are_settled_once_for_the_name_with_the_sizes() {
        let mut builder = TreeBuilder::new(1, b"root");
        for (file_id, name, logical) in [
            (7, "c", 100),
            (8, "same", 5),
            (7, "a", 200),
            (8, "as", 5),
            (7, "b", 100),
        ] {
            builder.add(&Record {
                file_id,
                links: &[Link {
                    parent_id: 1,
                    name: name.as_bytes(),
                }],
                logical,
                allocated: logical,
                modified: 0,
                flags: Flags::default(),
            });
        }
        let mut asked = Vec::new();

        let Ok(tree) = builder.try_finish_settling(
            || Ok::<_, Infallible>(()),
            |tree, names| {
                let listed: Vec<_> = names
                    .iter()
                    .map(|&(n, own)| (tree.path(n)[1].to_vec(), own.logical))
                    .collect();
                asked.push(listed);
                Some(Own {
                    logical: 300,
                    allocated: 400,
                    modified: 9,
                })
            },
        );

        assert_eq!(
            asked,
            [vec![
                (b"a".to_vec(), 200),
                (b"b".to_vec(), 100),
                (b"c".to_vec(), 100)
            ]]
        );
        let totals = tree.totals(tree.root());
        assert_eq!((totals.logical, totals.allocated), (305, 405));
        assert_eq!((totals.files, totals.newest), (2, 9));
        // Every name is as new as the file, only one has its size.
        let others: Vec<_> = tree.nodes_of(7).iter().map(|&n| tree.own(n)).collect();
        assert!(others.iter().all(|own| own.modified == 9));
        assert_eq!(others.iter().map(|own| own.logical).sum::<u64>(), 300);
    }

    #[test]
    fn a_folder_met_twice_is_not_settled() {
        let mut builder = TreeBuilder::new(1, b"root");
        for (name, modified) in [("a", 1), ("b", 2)] {
            builder.add(&Record {
                file_id: 7,
                links: &[Link {
                    parent_id: 1,
                    name: name.as_bytes(),
                }],
                logical: 0,
                allocated: 0,
                modified,
                flags: Flags::DIRECTORY,
            });
        }

        let Ok(_) = builder.try_finish_settling(
            || Ok::<_, Infallible>(()),
            |_, _| panic!("a folder was settled"),
        );
    }

    fn add_lost_file(builder: &mut TreeBuilder, file_id: u64) {
        builder.add(&Record {
            file_id,
            links: &[Link {
                parent_id: 999,
                name: b"f",
            }],
            logical: 1,
            allocated: 1,
            modified: 0,
            flags: Flags::default(),
        });
    }

    #[test]
    fn entries_over_the_node_limit_are_counted() {
        let mut builder = TreeBuilder::new(5, b"root");
        builder.node_limit = 3;
        for file_id in 10..13 {
            add_lost_file(&mut builder, file_id);
        }
        let tree = builder.finish();
        // The limit leaves room for the orphans node.
        assert_eq!((tree.len(), tree.skipped()), (3, 2));
        assert_eq!(tree.totals(tree.root()).files, 1);
    }

    #[test]
    fn what_a_scanner_skipped_is_added_and_never_wraps() {
        let mut tree = TreeBuilder::with_name_limit(5, b"root", 2).finish();
        tree.add_skipped(3);
        assert_eq!(tree.skipped(), 4);
        tree.add_skipped(u64::MAX);
        assert_eq!(tree.skipped(), u64::MAX);
    }

    #[test]
    fn a_name_too_long_to_store_is_skipped_and_never_wrapped() {
        let mut builder = TreeBuilder::with_name_limit(5, b"ro", 2);
        for (file_id, name) in [(10, &b"ab"[..]), (11, b"abc")] {
            builder.add(&Record {
                file_id,
                links: &[Link { parent_id: 5, name }],
                logical: 1,
                allocated: 1,
                modified: 0,
                flags: Flags::default(),
            });
        }
        let tree = builder.finish();
        assert_eq!((tree.len(), tree.skipped()), (2, 1));
        assert_eq!(tree.name(NodeId(1)), b"ab");
    }

    #[test]
    fn a_root_name_too_long_to_store_is_truncated_and_counted() {
        let tree = TreeBuilder::with_name_limit(5, b"root", 2).finish();
        assert_eq!(tree.name(tree.root()), b"ro");
        assert_eq!(tree.skipped(), 1);
    }

    #[test]
    fn the_root_is_created_whatever_the_limit() {
        let mut builder = TreeBuilder::new(5, b"root");
        builder.node_limit = 0;
        add_lost_file(&mut builder, 10);
        let tree = builder.finish();
        assert_eq!((tree.len(), tree.skipped()), (1, 1));
        assert_eq!(tree.name(tree.root()), b"root");
    }
}
