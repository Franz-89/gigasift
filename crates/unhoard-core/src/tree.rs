//! Compact file tree: one vector of nodes and one block of name bytes.
//!
//! Depth comes from the disk and is unbounded, so nothing here recurses over it.

use std::iter;

use crate::record::{Flags, Record};

const NONE: u32 = u32::MAX;
const ROOT: u32 = 0;
const ORPHANS_FILE_ID: u64 = u64::MAX;
/// `<` cannot appear in a Windows name, so no real entry is mistaken for this one.
const ORPHANS_NAME: &[u8] = b"<orphans>";

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct NodeId(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Totals {
    pub logical: u64,
    pub allocated: u64,
    /// Entries that are not directories, each file counted under one of its names.
    pub files: u64,
    pub dirs: u64,
    /// Latest modification time, in Unix seconds.
    pub newest: i64,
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
    name_start: u32,
    name_len: u32,
    flags: Flags,
}

/// Collects records in any order and links them into a [`Tree`].
pub struct TreeBuilder {
    nodes: Vec<Node>,
    names: Vec<u8>,
    /// Parent file id of each node, until `finish` turns it into an index.
    parent_ids: Vec<u64>,
}

impl TreeBuilder {
    pub fn new(root_file_id: u64, root_name: &[u8]) -> Self {
        let mut builder = Self {
            nodes: Vec::new(),
            names: Vec::new(),
            parent_ids: Vec::new(),
        };
        let root = Node {
            file_id: root_file_id,
            logical: 0,
            allocated: 0,
            newest: 0,
            files: 0,
            dirs: 1,
            parent: NONE,
            first_child: NONE,
            next_sibling: NONE,
            name_start: 0,
            name_len: 0,
            flags: Flags::DIRECTORY,
        };
        builder.push(root, root_name, root_file_id);
        builder
    }

    /// Adds every name of a record. A file id may come more than once.
    ///
    /// Names that do not fit the 32-bit indices are skipped.
    pub fn add(&mut self, record: &Record<'_>) {
        let flags = Flags(record.flags.0 & !(Flags::EXTRA_NAME.0 | Flags::SYNTHETIC.0));
        if record.file_id == self.nodes[ROOT as usize].file_id {
            let root = &mut self.nodes[ROOT as usize];
            root.logical = record.logical;
            root.allocated = record.allocated;
            root.newest = record.modified;
            root.flags = flags | Flags::DIRECTORY;
            return;
        }
        let is_directory = flags.contains(Flags::DIRECTORY);
        for link in record.links {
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
            self.push(node, link.name, link.parent_id);
        }
    }

    pub fn finish(mut self) -> Tree {
        let by_file_id = self.index_by_file_id();
        self.mark_extra_names(&by_file_id);
        let orphaned = self.resolve_parents(&by_file_id);
        let orphaned_cycles = self.cycle_members();

        let mut tree = Tree {
            nodes: self.nodes,
            names: self.names,
            by_file_id,
            orphans: None,
        };
        if !orphaned.is_empty() || !orphaned_cycles.is_empty() {
            tree.adopt(orphaned.into_iter().chain(orphaned_cycles));
        }
        tree.link_children();
        tree.sum_totals();
        tree.nodes.shrink_to_fit();
        tree.names.shrink_to_fit();
        tree
    }

    fn push(&mut self, mut node: Node, name: &[u8], parent_id: u64) {
        // `NONE` is reserved, and one more slot is kept for the orphans node.
        if self.nodes.len() >= NONE as usize - 1 {
            return;
        }
        let end = self.names.len() + name.len();
        if end > u32::MAX as usize - ORPHANS_NAME.len() {
            return;
        }
        node.name_start = self.names.len() as u32;
        node.name_len = name.len() as u32;
        self.names.extend_from_slice(name);
        self.nodes.push(node);
        self.parent_ids.push(parent_id);
    }

    /// Node indices sorted by file id, then by arrival.
    fn index_by_file_id(&self) -> Vec<u32> {
        let mut index: Vec<u32> = (0..self.nodes.len() as u32).collect();
        index.sort_unstable_by_key(|&i| (self.nodes[i as usize].file_id, i));
        index
    }

    /// The first name of each file keeps the sizes; the others weigh nothing.
    fn mark_extra_names(&mut self, by_file_id: &[u32]) {
        for pair in by_file_id.windows(2) {
            let file_id = self.nodes[pair[0] as usize].file_id;
            let node = &mut self.nodes[pair[1] as usize];
            if node.file_id == file_id {
                node.flags = node.flags | Flags::EXTRA_NAME;
                node.logical = 0;
                node.allocated = 0;
                node.files = 0;
                node.dirs = 0;
            }
        }
    }

    /// Sets the parent of every node and returns those whose parent is not a
    /// known directory.
    fn resolve_parents(&mut self, by_file_id: &[u32]) -> Vec<u32> {
        let mut orphaned = Vec::new();
        for (i, &parent_id) in self.parent_ids.iter().enumerate().skip(1) {
            let first = by_file_id.partition_point(|&n| self.nodes[n as usize].file_id < parent_id);
            let parent = by_file_id.get(first).copied().filter(|&n| {
                let node = &self.nodes[n as usize];
                node.file_id == parent_id && node.flags.contains(Flags::DIRECTORY)
            });
            match parent {
                Some(parent) => self.nodes[i].parent = parent,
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
    orphans: Option<NodeId>,
}

impl Tree {
    pub fn root(&self) -> NodeId {
        NodeId(ROOT)
    }

    /// Number of nodes, the root and the synthetic ones included.
    #[allow(clippy::len_without_is_empty)] // The root is always there.
    pub fn len(&self) -> usize {
        self.nodes.len()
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

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        some_node(self.node(id).parent)
    }

    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        iter::successors(some_node(self.node(id).first_child), |&child| {
            some_node(self.node(child).next_sibling)
        })
    }

    /// Name of every component, the root first.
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

    /// Memory reserved by the tree on the heap.
    pub fn heap_bytes(&self) -> usize {
        self.nodes.capacity() * size_of::<Node>()
            + self.names.capacity()
            + self.by_file_id.capacity() * size_of::<u32>()
    }

    fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.0 as usize]
    }

    fn adopt(&mut self, children: impl Iterator<Item = u32>) {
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
            name_start: self.names.len() as u32,
            name_len: ORPHANS_NAME.len() as u32,
            flags: Flags::DIRECTORY | Flags::SYNTHETIC,
        });
        self.names.extend_from_slice(ORPHANS_NAME);
        for child in children {
            self.nodes[child as usize].parent = orphans;
        }
        self.orphans = Some(NodeId(orphans));
    }

    fn link_children(&mut self) {
        // Backwards, so that prepending leaves the children in arrival order.
        for i in (1..self.nodes.len()).rev() {
            let parent = self.nodes[i].parent as usize;
            self.nodes[i].next_sibling = self.nodes[parent].first_child;
            self.nodes[parent].first_child = i as u32;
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
            let child = &self.nodes[i as usize];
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
}

fn some_node(index: u32) -> Option<NodeId> {
    (index != NONE).then_some(NodeId(index))
}
