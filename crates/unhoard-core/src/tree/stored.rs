//! The parts of a tree that a saved scan keeps: how to list them and how to
//! build a tree from them again. Totals, child links and name positions are
//! left out, so that a saved scan cannot disagree with itself about them.

use super::apply::spare;
use super::{NONE, Node, NodeId, ORPHANS_FILE_ID, ORPHANS_NAME, Own, ROOT, Tree};
use crate::record::Flags;
use crate::snapshot::SnapshotError;

const GROWTH: usize = 4;
const FIRST_STEP: usize = 1 << 14;
/// Every flag there is, `SYNTHETIC` being the highest.
const DEFINED_FLAGS: u16 = (Flags::SYNTHETIC.0 << 1) - 1;

/// Stands for "no node", as the parent of the root and as a missing orphans node.
pub(crate) const NO_NODE: u32 = NONE;

/// Most nodes a saved tree can have: indices are 32-bit, `NONE` is reserved,
/// and without an orphans node a later change may need a slot for one.
pub(crate) fn node_limit(orphans: u32) -> u32 {
    NONE - u32::from(orphans == NONE)
}

/// Whether a name below the root can be in a tree: one component, on any system.
/// `\` is left in, being a legal name on macOS.
pub(crate) fn is_component(name: &[u8]) -> bool {
    // No early exit: the loop then works on many bytes at a time.
    let separates = name
        .iter()
        .fold(false, |found, &b| found | (b == 0) | (b == b'/'));
    !matches!(name, b"" | b"." | b"..") && !separates
}

/// Room for `additional` more entries, or an error where a plain push would
/// abort the process.
pub(crate) fn grow<T>(vec: &mut Vec<T>, additional: usize) -> Result<(), SnapshotError> {
    vec.try_reserve(additional)
        .map_err(|_| SnapshotError::Io(std::io::ErrorKind::OutOfMemory.into()))
}

/// [`grow`] towards a `total` that the input claims and has not yet proved:
/// room is taken in large steps, which saves most of the copying, but never for
/// more than a fixed multiple of what has arrived, nor beyond the claim.
fn grow_towards<T>(vec: &mut Vec<T>, additional: usize, total: u64) -> Result<(), SnapshotError> {
    if vec.capacity() - vec.len() >= additional {
        return Ok(());
    }
    let needed = vec.len() + additional;
    let step = vec.len().saturating_mul(GROWTH).max(FIRST_STEP);
    let room = step
        .min(usize::try_from(total).unwrap_or(usize::MAX))
        .max(needed);
    vec.try_reserve_exact(room - vec.len())
        .map_err(|_| SnapshotError::Io(std::io::ErrorKind::OutOfMemory.into()))
}

fn with_spare(length: usize) -> usize {
    length.saturating_add(spare(length))
}

/// One node with its own values and no totals.
pub(crate) struct StoredNode {
    pub file_id: u64,
    pub own: Own,
    pub parent: u32,
    pub name_len: u32,
    pub flags: Flags,
}

/// The nodes reachable from the root, renumbered so that every parent comes
/// before its children and siblings keep their order. Unused slots drop out.
pub(crate) struct Compacted<'a> {
    tree: &'a Tree,
    /// Old index of each new one.
    order: Vec<u32>,
    /// New index of each old one, `NONE` for an unused slot.
    renumbered: Vec<u32>,
}

impl Tree {
    pub(crate) fn compacted(&self) -> Compacted<'_> {
        let mut order = Vec::with_capacity(self.len());
        let mut renumbered = vec![NONE; self.nodes.len()];
        order.push(ROOT);
        renumbered[ROOT as usize] = 0;
        let mut next = 0;
        while let Some(&old) = order.get(next) {
            for NodeId(child) in self.children(NodeId(old)) {
                renumbered[child as usize] = order.len() as u32;
                order.push(child);
            }
            next += 1;
        }
        Compacted {
            tree: self,
            order,
            renumbered,
        }
    }
}

impl<'a> Compacted<'a> {
    pub fn len(&self) -> u32 {
        self.order.len() as u32
    }

    pub fn orphans(&self) -> u32 {
        self.tree
            .orphans
            .map_or(NONE, |id| self.renumbered[id.0 as usize])
    }

    pub fn nodes(&self) -> impl Iterator<Item = StoredNode> + '_ {
        self.order.iter().map(|&old| {
            let node = &self.tree.nodes[old as usize];
            StoredNode {
                file_id: node.file_id,
                own: self.tree.own(NodeId(old)),
                parent: match node.parent {
                    NONE => NONE,
                    parent => self.renumbered[parent as usize],
                },
                name_len: node.name_len,
                flags: node.flags,
            }
        })
    }

    /// Whether every name below the root can be saved. Goes through the nodes
    /// as they are stored, which is much faster than in the saved order.
    pub fn names_are_components(&self) -> bool {
        (self.renumbered.iter().enumerate().skip(1))
            .filter(|&(_, &new)| new != NONE)
            .all(|(old, _)| is_component(self.tree.name(NodeId(old as u32))))
    }

    /// Names in node order.
    pub fn names(&self) -> impl Iterator<Item = &'a [u8]> + '_ {
        let tree = self.tree;
        self.order.iter().map(move |&old| tree.name(NodeId(old)))
    }

    /// New node indices sorted by file id, then by index.
    pub fn by_file_id(&self) -> Vec<u32> {
        let mut index = Vec::with_capacity(self.order.len());
        // Start of the run of names of the current file.
        let mut run = 0;
        let mut previous = None;
        for &old in &self.tree.by_file_id {
            let new = self.renumbered[old as usize];
            if new == NONE {
                continue;
            }
            let file_id = self.tree.nodes[old as usize].file_id;
            if previous != Some(file_id) {
                // Renumbering may have reordered the names of one file.
                index[run..].sort_unstable();
                run = index.len();
                previous = Some(file_id);
            }
            index.push(new);
        }
        index[run..].sort_unstable();
        index
    }

    /// New index and named parent id of each adopted node, sorted by index.
    pub fn adopted(&self) -> Vec<(u32, u64)> {
        let mut adopted: Vec<(u32, u64)> = self
            .tree
            .adopted
            .iter()
            .map(|&(old, parent_id)| (self.renumbered[old as usize], parent_id))
            .filter(|&(new, _)| new != NONE)
            .collect();
        adopted.sort_unstable();
        adopted
    }
}

/// Builds a tree from stored parts, which are not trusted. Each part is checked
/// as it is taken: the nodes, then the file id order, the adopted nodes and the
/// names.
pub(crate) struct Rebuilder {
    nodes: Vec<Node>,
    names: Vec<u8>,
    by_file_id: Vec<u32>,
    adopted: Vec<(u32, u64)>,
    orphans: u32,
    /// Nodes the header claims.
    node_count: u32,
    /// Direct children of the orphans node taken so far.
    orphaned: u32,
    names_len: u64,
    /// File id and index of the last entry of `by_file_id`.
    previous: Option<(u64, u32)>,
    /// Whether the file whose names end `by_file_id` has its primary one.
    primary: bool,
}

impl Rebuilder {
    pub fn new(orphans: u32, node_count: u32) -> Self {
        Self {
            nodes: Vec::new(),
            names: Vec::new(),
            by_file_id: Vec::new(),
            adopted: Vec::new(),
            orphans,
            node_count,
            orphaned: 0,
            names_len: 0,
            previous: None,
            primary: false,
        }
    }

    /// Takes at once the room for every node claimed and its entry by file id,
    /// for a claim already known to be in proportion to the input. A little
    /// more is left for the changes to come: making room for them later would
    /// copy the whole tree.
    pub fn reserve_nodes(&mut self) -> Result<(), SnapshotError> {
        let count = self.node_count as usize;
        let ids = count.saturating_sub(usize::from(self.orphans != NONE));
        self.nodes
            .try_reserve_exact(with_spare(count))
            .and_then(|()| self.by_file_id.try_reserve_exact(with_spare(ids)))
            .map_err(|_| SnapshotError::Io(std::io::ErrorKind::OutOfMemory.into()))
    }

    /// Name bytes of all the nodes taken.
    pub fn names_len(&self) -> u64 {
        self.names_len
    }

    /// Like [`reserve_nodes`](Self::reserve_nodes), for the names.
    pub fn reserve_names(&mut self) -> Result<(), SnapshotError> {
        let length = usize::try_from(self.names_len).unwrap_or(usize::MAX);
        self.names
            .try_reserve_exact(with_spare(length))
            .map_err(|_| SnapshotError::Io(std::io::ErrorKind::OutOfMemory.into()))
    }

    /// Takes the next node, or refuses one that cannot be where it says.
    /// A parent must come first, which rules out cycles.
    pub fn push(&mut self, node: StoredNode) -> Result<(), SnapshotError> {
        let StoredNode {
            file_id,
            own,
            parent,
            name_len,
            flags,
        } = node;
        if self.nodes.len() >= node_limit(self.orphans) as usize {
            return Err(SnapshotError::Corrupt);
        }
        let index = self.nodes.len() as u32;
        let is_directory = flags.contains(Flags::DIRECTORY);
        let is_extra = flags.contains(Flags::EXTRA_NAME);
        let is_synthetic = flags.contains(Flags::SYNTHETIC);

        let placed = if index == ROOT {
            parent == NONE
                && is_directory
                && !is_extra
                && !is_synthetic
                && !flags.contains(Flags::LINK)
        } else {
            // `get` refuses both a later node and `NONE`. A further name of a
            // directory holds nothing: entries go under the primary one.
            self.nodes.get(parent as usize).is_some_and(|above| {
                above.flags.contains(Flags::DIRECTORY)
                    && !above.flags.contains(Flags::LINK)
                    && !above.flags.contains(Flags::EXTRA_NAME)
            })
        };
        let synthetic_as_expected = if index == self.orphans {
            index != ROOT
                && parent == ROOT
                && flags == Flags::DIRECTORY | Flags::SYNTHETIC
                && file_id == ORPHANS_FILE_ID
                // Checked here, before any name byte is read.
                && name_len as usize == ORPHANS_NAME.len()
                && (own.logical, own.allocated, own.modified) == (0, 0, i64::MIN)
        } else {
            !is_synthetic
        };
        let weighs_right = !is_extra || (own.logical, own.allocated) == (0, 0);
        // The root is updated by its file id alone, so no other node may have it.
        let own_id = self
            .nodes
            .first()
            .is_none_or(|root| root.file_id != file_id);
        let defined = flags.0 & !DEFINED_FLAGS == 0;
        if !(placed && synthetic_as_expected && weighs_right && own_id && defined) {
            return Err(SnapshotError::Corrupt);
        }

        let counted = !is_extra && !is_synthetic;
        grow_towards(&mut self.nodes, 1, self.node_count.into())?;
        self.nodes.push(Node {
            file_id,
            logical: own.logical,
            allocated: own.allocated,
            newest: own.modified,
            files: u32::from(counted && !is_directory),
            dirs: u32::from(counted && is_directory),
            parent,
            first_child: NONE,
            next_sibling: NONE,
            name_start: self.names_len,
            name_len,
            flags,
        });
        self.orphaned += u32::from(self.orphans != NONE && parent == self.orphans);
        // Under 2^32 lengths under 2^32 each: the sum cannot overflow.
        self.names_len += u64::from(name_len);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Direct children of the orphans node among the nodes taken.
    pub fn orphaned(&self) -> u32 {
        self.orphaned
    }

    /// Every real node is listed once.
    pub fn file_ids(&self) -> usize {
        self.nodes.len() - usize::from(self.orphans != NONE)
    }

    /// Takes the next node in file id order: strictly increasing by file id and
    /// index, so that the entries are distinct, one primary name per file and
    /// all names of it a directory's or none.
    pub fn push_file_id(&mut self, index: u32) -> Result<(), SnapshotError> {
        let Some(node) = self.nodes.get(index as usize) else {
            return Err(SnapshotError::Corrupt);
        };
        let key = (node.file_id, index);
        let previous = self.previous.replace(key);
        if index == self.orphans || previous.is_some_and(|previous| previous >= key) {
            return Err(SnapshotError::Corrupt);
        }
        if previous.is_some_and(|(file_id, _)| file_id != node.file_id) {
            // The file before this one is complete.
            if !self.primary {
                return Err(SnapshotError::Corrupt);
            }
            self.primary = false;
        }
        let is_directory = |flags: Flags| flags.contains(Flags::DIRECTORY);
        if previous.is_some_and(|(file_id, other)| {
            file_id == node.file_id
                && is_directory(self.nodes[other as usize].flags) != is_directory(node.flags)
        }) {
            return Err(SnapshotError::Corrupt);
        }
        if !node.flags.contains(Flags::EXTRA_NAME) {
            if self.primary {
                return Err(SnapshotError::Corrupt);
            }
            self.primary = true;
        }
        // Every node the header claims has one entry, except the orphans node.
        let claim = self.node_count - u32::from(self.orphans != NONE);
        grow_towards(&mut self.by_file_id, 1, claim.into())?;
        self.by_file_id.push(index);
        Ok(())
    }

    /// Checks the last file once every entry is in.
    pub fn end_file_ids(&self) -> Result<(), SnapshotError> {
        if self.by_file_id.len() != self.file_ids() || !(self.primary || self.file_ids() == 0) {
            return Err(SnapshotError::Corrupt);
        }
        Ok(())
    }

    /// Takes the parent id of the next child of the orphans node.
    pub fn push_adopted(&mut self, index: u32, parent_id: u64) -> Result<(), SnapshotError> {
        let after_previous = self.adopted.last().is_none_or(|&(last, _)| last < index);
        let is_child = self.orphans != NONE
            && self
                .nodes
                .get(index as usize)
                .is_some_and(|node| node.parent == self.orphans);
        if !(after_previous && is_child) {
            return Err(SnapshotError::Corrupt);
        }
        grow(&mut self.adopted, 1)?;
        self.adopted.push((index, parent_id));
        Ok(())
    }

    /// Name bytes of one node.
    pub fn name_len(&self, index: usize) -> u32 {
        self.nodes[index].name_len
    }

    /// Takes the name of the next node, whole or in pieces, then checks it.
    pub fn push_name(&mut self, piece: &[u8]) -> Result<(), SnapshotError> {
        grow_towards(&mut self.names, piece.len(), self.names_len)?;
        self.names.extend_from_slice(piece);
        Ok(())
    }

    /// Checks the name just taken for the node at `index`.
    pub fn check_name(&self, index: usize) -> Result<(), SnapshotError> {
        let name = &self.names[self.nodes[index].name_start as usize..];
        let fits = if index == ROOT as usize {
            true
        } else if index == self.orphans as usize {
            name == ORPHANS_NAME
        } else {
            is_component(name)
        };
        if fits {
            Ok(())
        } else {
            Err(SnapshotError::Corrupt)
        }
    }

    pub fn finish(self, skipped: u64) -> Result<Tree, SnapshotError> {
        // Each adopted entry is a distinct child, so equal counts mean that
        // every child has one.
        if self.nodes.is_empty()
            || self.names.len() as u64 != self.names_len
            || self.adopted.len() != self.orphaned as usize
            || (self.orphans != NONE && self.orphaned == 0)
        {
            return Err(SnapshotError::Corrupt);
        }
        self.end_file_ids()?;
        let mut tree = Tree {
            nodes: self.nodes,
            names: self.names,
            by_file_id: self.by_file_id,
            directories: Vec::new(),
            adopted: self.adopted,
            orphans: (self.orphans != NONE).then_some(NodeId(self.orphans)),
            skipped,
            // Only live nodes and names are saved.
            free: Vec::new(),
            dead_name_bytes: 0,
            number: super::next_number(),
            updates: 0,
            taken_again: Default::default(),
        };
        tree.link_children();
        let directories = tree
            .nodes
            .iter()
            .filter(|node| node.flags.contains(Flags::DIRECTORY))
            .count();
        // Reserved here so that the builder's own reservation cannot abort.
        grow(&mut tree.directories, directories)?;
        // Before the sums, while every node still holds its own values.
        tree.keep_directory_values();
        // Parents come first, so backwards every child is complete when added.
        for i in (1..tree.nodes.len()).rev() {
            tree.add_to_parent(i);
        }
        tree.nodes.shrink_to(with_spare(tree.nodes.len()));
        tree.names.shrink_to(with_spare(tree.names.len()));
        tree.by_file_id.shrink_to(with_spare(tree.by_file_id.len()));
        tree.adopted.shrink_to_fit();
        Ok(tree)
    }
}

#[cfg(test)]
mod tests {
    use super::{NONE, Own, Rebuilder};
    use crate::record::{Flags, Link, Record};
    use crate::snapshot::{SnapshotError, SnapshotMeta, load, save};
    use crate::tree::TreeBuilder;

    #[test]
    fn a_reservation_that_cannot_be_made_is_an_error() {
        let error = super::grow(&mut Vec::<u64>::new(), usize::MAX).unwrap_err();
        match error {
            SnapshotError::Io(error) => assert_eq!(error.kind(), std::io::ErrorKind::OutOfMemory),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn room_follows_what_arrived_and_stops_at_the_claim() {
        for claim in [1_000_000, u64::MAX] {
            let mut list = Vec::<u32>::new();
            let mut moves = 0;
            for n in 0..1_000_000 {
                let before = list.capacity();
                super::grow_towards(&mut list, 1, claim).unwrap();
                moves += usize::from(list.capacity() != before);
                list.push(n);
                assert!(list.capacity() <= (4 * list.len()).max(1 << 14), "{n}");
                assert!(list.capacity() as u64 <= claim);
            }
            assert!(moves <= 5, "{moves} reallocations");
            assert!(claim == u64::MAX || list.capacity() == 1_000_000);
        }
        // A claim that understates what arrives does not stop it.
        let mut list = vec![0u8; 3];
        super::grow_towards(&mut list, 100_000, 1).unwrap();
        assert!(list.capacity() >= 100_003);
    }

    #[test]
    fn room_reserved_for_a_claim_leaves_a_little_for_changes() {
        let mut tree = Rebuilder::new(NONE, 100_000);
        tree.reserve_nodes().unwrap();
        assert_eq!(tree.nodes.capacity(), 101_562);
        assert_eq!(tree.by_file_id.capacity(), 101_562);
        tree.names_len = 300_000;
        tree.reserve_names().unwrap();
        assert_eq!(tree.names.capacity(), 304_687);

        // The folder without an id of its own takes no room among the ids.
        let mut tree = Rebuilder::new(1, 100_033);
        tree.reserve_nodes().unwrap();
        assert_eq!(tree.nodes.capacity(), 101_596);
        assert_eq!(tree.by_file_id.capacity(), 101_595);
    }

    #[test]
    fn the_id_list_takes_room_for_the_file_ids_only() {
        let node = |file_id, parent, flags| super::StoredNode {
            file_id,
            own: Own {
                logical: 0,
                allocated: 0,
                modified: i64::MIN,
            },
            parent,
            name_len: super::ORPHANS_NAME.len() as u32,
            flags,
        };
        let mut tree = Rebuilder::new(1, 3);
        tree.push(node(5, NONE, Flags::DIRECTORY)).unwrap();
        let orphans = Flags::DIRECTORY | Flags::SYNTHETIC;
        tree.push(node(u64::MAX, 0, orphans)).unwrap();
        tree.push(node(10, 1, Flags::default())).unwrap();
        tree.push_file_id(0).unwrap();
        tree.push_file_id(2).unwrap();
        assert_eq!(tree.by_file_id.capacity(), 2);
    }

    #[test]
    fn a_name_that_is_not_one_component_is_not_saved() {
        for name in [&b""[..], b".", b"..", b"a\0b", b"a/b"] {
            let mut builder = TreeBuilder::new(5, b"/");
            builder.add(&Record {
                file_id: 10,
                links: &[Link {
                    parent_id: 5,
                    name: b"fine",
                }],
                logical: 1,
                allocated: 1,
                modified: 0,
                flags: Flags::default(),
            });
            let mut tree = builder.finish();
            tree.nodes[1].name_start = tree.names.len() as u64;
            tree.nodes[1].name_len = name.len() as u32;
            tree.names.extend_from_slice(name);

            let meta = SnapshotMeta {
                volume_id: 1,
                taken_at: 2,
                cursor: Vec::new(),
            };
            let mut bytes = Vec::new();
            let error = save(&tree, &meta, &mut bytes).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{name:?}");
            assert!(bytes.is_empty(), "{name:?}");
        }
    }

    #[test]
    fn unused_slots_and_name_bytes_are_not_saved() {
        let mut builder = TreeBuilder::new(5, b"root");
        for (file_id, name, flags) in [
            (10, &b"gone"[..], Flags::DIRECTORY),
            (11, b"gone too", Flags::default()),
            (12, b"kept", Flags::default()),
        ] {
            builder.add(&Record {
                file_id,
                links: &[Link {
                    parent_id: if file_id == 11 { 10 } else { 5 },
                    name,
                }],
                logical: file_id,
                allocated: file_id,
                modified: 0,
                flags,
            });
        }
        let mut tree = builder.finish();
        tree.skipped = 7;
        // Unlinks the first child of the root, leaving its slots behind.
        tree.nodes[0].first_child = tree.nodes[1].next_sibling;

        let meta = SnapshotMeta {
            volume_id: 1,
            taken_at: 2,
            cursor: Vec::new(),
        };
        let mut bytes = Vec::new();
        save(&tree, &meta, &mut bytes).unwrap();
        let (loaded, _) = load(&mut &bytes[..]).unwrap();

        assert_eq!(loaded.skipped(), 7);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.names, b"rootkept");
        assert_eq!(loaded.totals(loaded.root()).logical, 12);
        assert_eq!(loaded.totals(loaded.root()).files, 1);
        assert!(loaded.nodes_of(10).is_empty() && loaded.nodes_of(11).is_empty());
        assert_eq!(loaded.nodes_of(12).len(), 1);
    }
}
