//! The parts of a tree that a saved scan keeps: how to list them and how to
//! build a tree from them again. Totals, child links and name positions are
//! left out, so that a saved scan cannot disagree with itself about them.

use super::{NONE, Node, NodeId, ORPHANS_FILE_ID, Own, ROOT, Tree};
use crate::record::Flags;

/// Stands for "no node", as the parent of the root and as a missing orphans node.
pub(crate) const NO_NODE: u32 = NONE;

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
        let mut order = Vec::with_capacity(self.nodes.len());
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

/// Builds a tree from stored parts, which are not trusted.
pub(crate) struct Rebuilder {
    nodes: Vec<Node>,
    orphans: u32,
    names_len: u64,
}

impl Rebuilder {
    pub fn new(orphans: u32) -> Self {
        Self {
            nodes: Vec::new(),
            orphans,
            names_len: 0,
        }
    }

    /// Takes the next node, or refuses one that cannot be where it says.
    /// A parent must come first, which rules out cycles.
    #[must_use]
    pub fn push(&mut self, node: StoredNode) -> bool {
        let StoredNode {
            file_id,
            own,
            parent,
            name_len,
            flags,
        } = node;
        if self.nodes.len() >= NONE as usize {
            return false;
        }
        let index = self.nodes.len() as u32;
        let is_directory = flags.contains(Flags::DIRECTORY);
        let is_extra = flags.contains(Flags::EXTRA_NAME);
        let is_synthetic = flags.contains(Flags::SYNTHETIC);

        let placed = if index == ROOT {
            parent == NONE && is_directory && !is_extra && !is_synthetic
        } else {
            // `get` refuses both a later node and `NONE`.
            self.nodes.get(parent as usize).is_some_and(|above| {
                above.flags.contains(Flags::DIRECTORY)
                    && (parent == ROOT || !above.flags.contains(Flags::LINK))
            })
        };
        let synthetic_as_expected = if index == self.orphans {
            index != ROOT
                && parent == ROOT
                && flags == Flags::DIRECTORY | Flags::SYNTHETIC
                && file_id == ORPHANS_FILE_ID
                && (own.logical, own.allocated, own.modified) == (0, 0, i64::MIN)
        } else {
            !is_synthetic
        };
        let weighs_right = !is_extra || (own.logical, own.allocated) == (0, 0);
        if !(placed && synthetic_as_expected && weighs_right) {
            return false;
        }

        let counted = !is_extra && !is_synthetic;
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
        // Under 2^32 lengths under 2^32 each: the sum cannot overflow.
        self.names_len += u64::from(name_len);
        true
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Name bytes that the nodes taken so far call for.
    pub fn names_len(&self) -> u64 {
        self.names_len
    }

    pub fn finish(
        self,
        names: Vec<u8>,
        by_file_id: Vec<u32>,
        adopted: Vec<(u32, u64)>,
        skipped: u64,
    ) -> Option<Tree> {
        let orphans = (self.orphans != NONE).then_some(NodeId(self.orphans));
        if self.nodes.is_empty()
            || orphans.is_some_and(|id| id.0 as usize >= self.nodes.len())
            || names.len() as u64 != self.names_len
            || !self.is_file_id_order(&by_file_id)
            || !self.are_adopted(&adopted)
        {
            return None;
        }
        let mut tree = Tree {
            nodes: self.nodes,
            names,
            by_file_id,
            directories: Vec::new(),
            adopted,
            orphans,
            skipped,
        };
        tree.link_children();
        // Before the sums, while every node still holds its own values.
        tree.keep_directory_values();
        tree.sum_totals();
        tree.nodes.shrink_to_fit();
        tree.names.shrink_to_fit();
        tree.by_file_id.shrink_to_fit();
        tree.adopted.shrink_to_fit();
        Some(tree)
    }

    /// Whether this lists every real node once, sorted by file id and then by
    /// index, with no file counted under two names.
    fn is_file_id_order(&self, by_file_id: &[u32]) -> bool {
        let listed = self.nodes.len() - usize::from(self.orphans != NONE);
        if by_file_id.len() != listed {
            return false;
        }
        // Strictly increasing keys make the entries distinct, so with the
        // right count none is missing.
        let mut previous = None;
        let mut counted = false;
        for &index in by_file_id {
            let Some(node) = self.nodes.get(index as usize) else {
                return false;
            };
            let key = (node.file_id, index);
            if index == self.orphans || previous.is_some_and(|previous| previous >= key) {
                return false;
            }
            if previous.is_none_or(|(file_id, _)| file_id != node.file_id) {
                counted = false;
            }
            if !node.flags.contains(Flags::EXTRA_NAME) {
                if counted {
                    return false;
                }
                counted = true;
            }
            previous = Some(key);
        }
        true
    }

    /// Whether these are children of the orphans node, sorted and distinct.
    fn are_adopted(&self, adopted: &[(u32, u64)]) -> bool {
        adopted.is_sorted_by(|a, b| a.0 < b.0)
            && adopted.iter().all(|&(index, _)| {
                self.orphans != NONE
                    && self
                        .nodes
                        .get(index as usize)
                        .is_some_and(|node| node.parent == self.orphans)
            })
    }
}

#[cfg(test)]
mod tests {
    use crate::record::{Flags, Link, Record};
    use crate::snapshot::{SnapshotMeta, load, save};
    use crate::tree::TreeBuilder;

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

        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.names, b"rootkept");
        assert_eq!(loaded.totals(loaded.root()).logical, 12);
        assert_eq!(loaded.totals(loaded.root()).files, 1);
        assert!(loaded.nodes_of(10).is_empty() && loaded.nodes_of(11).is_empty());
        assert_eq!(loaded.nodes_of(12).len(), 1);
    }
}
