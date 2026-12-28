//! Brings a tree up to date in place, leaving it as a fresh scan would have built it.

use std::collections::{BTreeMap, HashMap};

use super::stored::is_component;
use super::{
    Directory, NAME_LIMIT, NONE, Node, ORPHANS_FILE_ID, ORPHANS_NAME, Own, ROOT, Tree, own_of,
};
use crate::change::{Change, OwnedLink, OwnedRecord};
use crate::record::Flags;

/// What one file had and what it has to have.
struct Edit<'a> {
    /// `None` if the file is gone.
    record: Option<&'a OwnedRecord>,
    links: Vec<&'a OwnedLink>,
    /// The name that carries the size first.
    old: Vec<u32>,
}

#[derive(Default)]
struct Update {
    /// Nodes to place, each with the file id of the parent it names.
    pending: BTreeMap<u32, u64>,
    /// Nodes whose totals, or whose ancestors' totals, may have changed.
    touched: Vec<u32>,
    directories: BTreeMap<u32, Option<Own>>,
    adopted: BTreeMap<u32, Option<u64>>,
    freed: Vec<u32>,
    allocated: Vec<u32>,
}

impl Tree {
    /// Applies what changed on disk since the tree was built.
    ///
    /// The order of `changes` does not matter, except that the last one about a
    /// file wins. Nodes of files that stay keep their ids; the ids of removed
    /// nodes are given to later ones. The order of children is not kept.
    pub fn apply(&mut self, changes: &[Change]) {
        // Indices are 32-bit and `NONE` is reserved.
        self.apply_within(changes, NONE as usize, NAME_LIMIT);
    }

    /// Bytes of names no node uses any more. They stay until the tree is rebuilt.
    pub fn dead_name_bytes(&self) -> u64 {
        self.dead_name_bytes
    }

    fn apply_within(&mut self, changes: &[Change], node_limit: usize, name_limit: usize) {
        if changes.is_empty() {
            return;
        }
        self.updates += 1;
        let mut update = Update::default();
        let edits = self.edits(changes, name_limit, &mut update);
        self.remove_names(&edits, &mut update);
        self.write_names(&edits, node_limit, &mut update);
        self.reindex(&update);
        self.place(&mut update);
        self.break_cycles(&mut update);
        self.settle_orphans(&mut update);
        self.merge_side_tables(&mut update);
        self.recompute(update.touched);
    }

    /// One edit per file, in the order of the changes that count. The root is
    /// updated here, as it has no names to change.
    fn edits<'a>(
        &mut self,
        changes: &'a [Change],
        name_limit: usize,
        update: &mut Update,
    ) -> Vec<Edit<'a>> {
        let id_of = |change: &Change| match change {
            Change::Set(record) => record.file_id,
            Change::Remove { file_id } => *file_id,
        };
        let last: HashMap<u64, usize> = changes
            .iter()
            .enumerate()
            .map(|(i, change)| (id_of(change), i))
            .collect();
        let mut edits = Vec::with_capacity(last.len());
        for (i, change) in changes.iter().enumerate() {
            let file_id = id_of(change);
            if last[&file_id] != i {
                continue;
            }
            let record = match change {
                Change::Set(record) => Some(record),
                Change::Remove { .. } => None,
            };
            if file_id == self.nodes[ROOT as usize].file_id {
                if let Some(record) = record {
                    self.set_root(record, update);
                }
                continue;
            }
            if record.is_some_and(|record| record.links.is_empty()) {
                self.add_skipped(1);
            }
            let mut links = Vec::new();
            for link in record.iter().flat_map(|record| &record.links) {
                if link.name.len() <= name_limit && is_component(&link.name) {
                    links.push(link);
                } else {
                    self.add_skipped(1);
                }
            }
            let mut old: Vec<u32> = self.nodes_of(file_id).iter().map(|id| id.0).collect();
            old.sort_by_key(|&n| self.nodes[n as usize].flags.contains(Flags::EXTRA_NAME));
            edits.push(Edit { record, links, old });
        }
        edits
    }

    fn set_root(&mut self, record: &OwnedRecord, update: &mut Update) {
        // The root is what the user chose to scan, so it is never a link.
        let flags = Flags(clean(record.flags).0 & !Flags::LINK.0) | Flags::DIRECTORY;
        self.nodes[ROOT as usize].flags = flags;
        let own = Own {
            logical: record.logical,
            allocated: record.allocated,
            modified: record.modified,
        };
        update.directories.insert(ROOT, Some(own));
        update.touched.push(ROOT);
    }

    /// Frees the names files no longer have, and unhooks what hung from
    /// directories that stop holding entries.
    fn remove_names(&mut self, edits: &[Edit<'_>], update: &mut Update) {
        let mut edited = vec![false; self.nodes.len()];
        for edit in edits {
            for &n in &edit.old {
                edited[n as usize] = true;
            }
        }
        for edit in edits {
            let Some(&primary) = edit.old.first() else {
                continue;
            };
            let stays = !edit.links.is_empty()
                && edit
                    .record
                    .is_some_and(|record| holds_entries(record.flags));
            if !stays {
                let file_id = self.nodes[primary as usize].file_id;
                for child in self.child_indices(primary) {
                    if !edited[child as usize] {
                        update.pending.insert(child, file_id);
                    }
                }
            }
        }

        for edit in edits {
            update
                .freed
                .extend(edit.old.iter().skip(edit.links.len()).copied());
        }
        // Cut loose first: their slots may be taken again by other directories.
        for &n in &update.freed {
            for child in self.child_indices(n) {
                self.nodes[child as usize].parent = NONE;
                self.nodes[child as usize].next_sibling = NONE;
            }
            self.nodes[n as usize].first_child = NONE;
        }
        self.detach(&update.freed, &mut update.touched);
        for i in 0..update.freed.len() {
            self.free_slot(update.freed[i], update);
        }
    }

    /// Writes the names and values files have now. Where they hang comes later.
    fn write_names(&mut self, edits: &[Edit<'_>], node_limit: usize, update: &mut Update) {
        let new = edits
            .iter()
            .map(|edit| edit.links.len().saturating_sub(edit.old.len()))
            .sum::<usize>();
        grow(&mut self.nodes, new.saturating_sub(self.free.len()));
        let mut name_bytes = 0;
        for edit in edits {
            for (i, link) in edit.links.iter().enumerate() {
                let old = edit.old.get(i);
                if old.is_none_or(|&n| self.name(super::NodeId(n)) != link.name) {
                    name_bytes += link.name.len();
                }
            }
        }
        grow(&mut self.names, name_bytes);

        for edit in edits {
            let Some(record) = edit.record else {
                continue;
            };
            let flags = clean(record.flags);
            let is_directory = flags.contains(Flags::DIRECTORY);
            for (i, link) in edit.links.iter().enumerate() {
                let n = match edit.old.get(i) {
                    Some(&n) => n,
                    None => {
                        // One slot is kept for the orphans node.
                        let room = self.free.len() + node_limit.saturating_sub(self.nodes.len());
                        if room <= usize::from(self.orphans.is_none()) {
                            self.add_skipped(1);
                            continue;
                        }
                        let n = self.take_slot(blank(record.file_id));
                        update.allocated.push(n);
                        n
                    }
                };
                self.rename(n, &link.name);
                let extra = i > 0;
                let node = &mut self.nodes[n as usize];
                let was_directory = node.flags.contains(Flags::DIRECTORY);
                node.flags = if extra {
                    flags | Flags::EXTRA_NAME
                } else {
                    flags
                };
                node.logical = if extra { 0 } else { record.logical };
                node.allocated = if extra { 0 } else { record.allocated };
                node.newest = record.modified;
                node.files = u32::from(!is_directory && !extra);
                node.dirs = u32::from(is_directory && !extra);
                if is_directory {
                    update.directories.insert(n, Some(own_of(node)));
                } else if was_directory {
                    update.directories.insert(n, None);
                }
                update.pending.insert(n, link.parent_id);
                update.touched.push(n);
            }
        }
    }

    fn reindex(&mut self, update: &Update) {
        if update.freed.is_empty() && update.allocated.is_empty() {
            return;
        }
        let mut stale = vec![false; self.nodes.len()];
        for &n in update.freed.iter().chain(&update.allocated) {
            stale[n as usize] = true;
        }
        let nodes = &self.nodes;
        let key = |&n: &u32| (nodes[n as usize].file_id, n);
        let mut fresh = update.allocated.clone();
        fresh.sort_unstable_by_key(key);
        let list = &mut self.by_file_id;
        list.retain(|&n| !stale[n as usize]);
        grow(list, fresh.len());
        // The places are searched for, as a merge would look at the id of every node, all over
        // the memory. From the end, so that every entry moves once.
        let mut end = list.len();
        list.resize(end + fresh.len(), NONE);
        for (before, new) in fresh.iter().enumerate().rev() {
            let at = list[..end].partition_point(|n| key(n) < key(new));
            list.copy_within(at..end, at + before + 1);
            list[at + before] = *new;
            end = at;
        }
    }

    /// Hangs every pending node from the parent it names, or from the orphans.
    fn place(&mut self, update: &mut Update) {
        // What waited for a parent may have it now.
        let mut stale = vec![false; self.nodes.len()];
        for &n in update.freed.iter().chain(&update.allocated) {
            stale[n as usize] = true;
        }
        for &(n, parent_id) in &self.adopted {
            if !stale[n as usize] && self.resolve(parent_id).is_some() {
                update.pending.entry(n).or_insert(parent_id);
            }
        }

        let mut moves = Vec::new();
        for (&n, &parent_id) in &update.pending {
            let parent = match self.resolve(parent_id) {
                Some(parent) => parent,
                None => self.orphans_slot(&mut update.directories),
            };
            if self.nodes[n as usize].parent != parent {
                moves.push((n, parent));
            }
        }
        self.move_nodes(&moves, &mut update.touched);
    }

    /// Moves the nodes that became their own ancestor under the orphans node.
    fn break_cycles(&mut self, update: &mut Update) {
        #[derive(Clone, Copy, PartialEq)]
        enum State {
            New,
            OnPath,
            Done,
        }

        // There was no cycle before, so any new one goes through a pending node.
        let mut states = vec![State::New; self.nodes.len()];
        let mut path = Vec::new();
        let mut members = Vec::new();
        for &start in update.pending.keys() {
            let mut at = start;
            while at != NONE && states[at as usize] == State::New {
                states[at as usize] = State::OnPath;
                path.push(at);
                at = self.nodes[at as usize].parent;
            }
            if at != NONE && states[at as usize] == State::OnPath {
                members.extend(path.iter().copied().skip_while(|&n| n != at));
            }
            for n in path.drain(..) {
                states[n as usize] = State::Done;
            }
        }
        if members.is_empty() {
            return;
        }
        let orphans = self.orphans_slot(&mut update.directories);
        for &n in &members {
            let parent = self.nodes[n as usize].parent;
            update
                .pending
                .entry(n)
                .or_insert(self.nodes[parent as usize].file_id);
        }
        let moves: Vec<(u32, u32)> = members.into_iter().map(|n| (n, orphans)).collect();
        self.move_nodes(&moves, &mut update.touched);
    }

    /// Records what each placed node named, and drops an empty orphans node.
    fn settle_orphans(&mut self, update: &mut Update) {
        let orphans = self.orphans.map(|id| id.0);
        for (&n, &parent_id) in &update.pending {
            let adopted = Some(self.nodes[n as usize].parent) == orphans;
            update.adopted.insert(n, adopted.then_some(parent_id));
        }
        if let Some(orphans) = orphans
            && self.nodes[orphans as usize].first_child == NONE
        {
            self.detach(&[orphans], &mut update.touched);
            self.free_slot(orphans, update);
            self.orphans = None;
        }
    }

    fn merge_side_tables(&mut self, update: &mut Update) {
        let directories = std::mem::take(&mut update.directories)
            .into_iter()
            .map(|(node, own)| (node, own.map(|own| Directory { node, own })));
        replace(&mut self.directories, directories.collect(), |d| d.node);
        let adopted = std::mem::take(&mut update.adopted)
            .into_iter()
            .map(|(node, parent_id)| (node, parent_id.map(|id| (node, id))));
        replace(&mut self.adopted, adopted.collect(), |&(node, _)| node);
    }

    /// Sums again, once each and the deepest first, the directories at and above
    /// the touched nodes. Totals saturate, so nothing can be subtracted from them.
    fn recompute(&mut self, touched: Vec<u32>) {
        let mut depths = vec![NONE; self.nodes.len()];
        depths[ROOT as usize] = 0;
        let mut affected = vec![(0, ROOT)];
        let mut path = Vec::new();
        for start in touched {
            let mut at = start;
            // A node without a parent, other than the root, is a free slot.
            while at != NONE && depths[at as usize] == NONE {
                path.push(at);
                at = self.nodes[at as usize].parent;
            }
            if at == NONE {
                path.clear();
                continue;
            }
            let mut depth = depths[at as usize];
            while let Some(n) = path.pop() {
                depth += 1;
                depths[n as usize] = depth;
                affected.push((depth, n));
            }
        }
        affected.sort_unstable_by(|a, b| b.cmp(a));

        for (_, n) in affected {
            if !self.nodes[n as usize].flags.contains(Flags::DIRECTORY) {
                continue;
            }
            let flags = self.nodes[n as usize].flags;
            let counted = !flags.contains(Flags::EXTRA_NAME) && !flags.contains(Flags::SYNTHETIC);
            let own = self.own(super::NodeId(n));
            let (mut logical, mut allocated, mut newest) =
                (own.logical, own.allocated, own.modified);
            let (mut files, mut dirs) = (0u32, u32::from(counted));
            let mut child = self.nodes[n as usize].first_child;
            while child != NONE {
                let node = &self.nodes[child as usize];
                logical = logical.saturating_add(node.logical);
                allocated = allocated.saturating_add(node.allocated);
                files = files.saturating_add(node.files);
                dirs = dirs.saturating_add(node.dirs);
                newest = newest.max(node.newest);
                child = node.next_sibling;
            }
            let node = &mut self.nodes[n as usize];
            node.logical = logical;
            node.allocated = allocated;
            node.newest = newest;
            node.files = files;
            node.dirs = dirs;
        }
    }

    /// The directory an entry naming this parent goes into, if there is one.
    fn resolve(&self, parent_id: u64) -> Option<u32> {
        let id_of = |n: u32| self.nodes[n as usize].file_id;
        let first = self.by_file_id.partition_point(|&n| id_of(n) < parent_id);
        let primary = self.by_file_id[first..]
            .iter()
            .copied()
            .take_while(|&n| id_of(n) == parent_id)
            .find(|&n| !self.nodes[n as usize].flags.contains(Flags::EXTRA_NAME))?;
        let flags = self.nodes[primary as usize].flags;
        (primary == ROOT || holds_entries(flags)).then_some(primary)
    }

    fn child_indices(&self, parent: u32) -> Vec<u32> {
        self.children(super::NodeId(parent))
            .map(|id| id.0)
            .collect()
    }

    /// Takes the nodes out of their parents' lists. Each list is walked once,
    /// however many of its entries leave.
    fn detach(&mut self, leaving: &[u32], touched: &mut Vec<u32>) {
        if leaving.is_empty() {
            return;
        }
        let mut marked = vec![false; self.nodes.len()];
        let mut parents = Vec::new();
        for &n in leaving {
            let parent = self.nodes[n as usize].parent;
            if parent != NONE {
                marked[n as usize] = true;
                parents.push(parent);
            }
        }
        parents.sort_unstable();
        parents.dedup();
        for &parent in &parents {
            let mut previous = NONE;
            let mut at = self.nodes[parent as usize].first_child;
            while at != NONE {
                let next = self.nodes[at as usize].next_sibling;
                if !marked[at as usize] {
                    previous = at;
                } else {
                    if previous == NONE {
                        self.nodes[parent as usize].first_child = next;
                    } else {
                        self.nodes[previous as usize].next_sibling = next;
                    }
                    self.nodes[at as usize].parent = NONE;
                    self.nodes[at as usize].next_sibling = NONE;
                }
                at = next;
            }
        }
        touched.append(&mut parents);
    }

    fn move_nodes(&mut self, moves: &[(u32, u32)], touched: &mut Vec<u32>) {
        let leaving: Vec<u32> = moves.iter().map(|&(n, _)| n).collect();
        self.detach(&leaving, touched);
        for &(n, parent) in moves {
            self.nodes[n as usize].parent = parent;
            self.nodes[n as usize].next_sibling = self.nodes[parent as usize].first_child;
            self.nodes[parent as usize].first_child = n;
            touched.push(n);
        }
    }

    fn take_slot(&mut self, node: Node) -> u32 {
        match self.free.pop() {
            Some(n) => {
                self.taken_again.insert(n, self.updates);
                self.nodes[n as usize] = node;
                n
            }
            None => {
                self.nodes.push(node);
                (self.nodes.len() - 1) as u32
            }
        }
    }

    /// The node must be out of every list.
    fn free_slot(&mut self, n: u32, update: &mut Update) {
        let node = &self.nodes[n as usize];
        self.dead_name_bytes += u64::from(node.name_len);
        if node.flags.contains(Flags::DIRECTORY) {
            update.directories.insert(n, None);
        }
        update.adopted.insert(n, None);
        self.nodes[n as usize] = blank(0);
        self.free.push(n);
    }

    /// Room for the name must have been made.
    fn rename(&mut self, n: u32, name: &[u8]) {
        if self.name(super::NodeId(n)) == name {
            return;
        }
        self.dead_name_bytes += u64::from(self.nodes[n as usize].name_len);
        let node = &mut self.nodes[n as usize];
        node.name_start = self.names.len() as u64;
        node.name_len = name.len() as u32;
        self.names.extend_from_slice(name);
    }

    /// The orphans node, created if it is not there.
    fn orphans_slot(&mut self, directories: &mut BTreeMap<u32, Option<Own>>) -> u32 {
        if let Some(orphans) = self.orphans {
            return orphans.0;
        }
        if self.free.is_empty() {
            grow(&mut self.nodes, 1);
        }
        grow(&mut self.names, ORPHANS_NAME.len());
        let n = self.take_slot(Node {
            parent: ROOT,
            next_sibling: self.nodes[ROOT as usize].first_child,
            flags: Flags::DIRECTORY | Flags::SYNTHETIC,
            ..blank(ORPHANS_FILE_ID)
        });
        self.nodes[ROOT as usize].first_child = n;
        self.rename(n, ORPHANS_NAME);
        directories.insert(n, Some(own_of(&self.nodes[n as usize])));
        self.orphans = Some(super::NodeId(n));
        n
    }
}

/// A node that hangs nowhere and weighs nothing: also what a free slot holds.
fn blank(file_id: u64) -> Node {
    Node {
        file_id,
        logical: 0,
        allocated: 0,
        newest: i64::MIN,
        files: 0,
        dirs: 0,
        parent: NONE,
        first_child: NONE,
        next_sibling: NONE,
        name_start: 0,
        name_len: 0,
        flags: Flags::default(),
    }
}

/// Flags a record may bring; the others are the tree's to set.
fn clean(flags: Flags) -> Flags {
    Flags(flags.0 & !(Flags::EXTRA_NAME.0 | Flags::SYNTHETIC.0))
}

fn holds_entries(flags: Flags) -> bool {
    flags.contains(Flags::DIRECTORY) && !flags.contains(Flags::LINK)
}

/// Room for later entries in a list of this length.
pub(super) fn spare(length: usize) -> usize {
    length / 64
}

/// Makes room without the doubling of `Vec`, which the memory budget cannot take.
fn grow<T>(list: &mut Vec<T>, extra: usize) {
    if list.capacity() - list.len() < extra {
        list.reserve_exact(extra + spare(list.len()));
    }
}

/// Replaces, adds and drops entries of a list sorted by node index.
fn replace<T>(list: &mut Vec<T>, updates: BTreeMap<u32, Option<T>>, node: impl Fn(&T) -> u32) {
    if updates.is_empty() {
        return;
    }
    list.retain(|entry| !updates.contains_key(&node(entry)));
    let fresh: Vec<T> = updates.into_values().flatten().collect();
    grow(list, fresh.len());
    list.extend(fresh);
    list.sort_by_key(node);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{SnapshotMeta, load_sized, save};
    use crate::tree::TreeBuilder;

    fn lost_file(file_id: u64) -> Change {
        Change::Set(OwnedRecord {
            file_id,
            links: vec![OwnedLink {
                parent_id: 999,
                name: b"f".to_vec(),
            }],
            logical: 1,
            allocated: 1,
            modified: 0,
            flags: Flags::default(),
        })
    }

    #[test]
    fn entries_over_the_node_limit_are_counted_and_the_orphans_still_fit() {
        let mut tree = TreeBuilder::new(5, b"root").finish();
        tree.apply_within(&[lost_file(10), lost_file(11)], 3, NAME_LIMIT);
        assert_eq!((tree.len(), tree.skipped()), (3, 1));
        assert_eq!(tree.totals(tree.root()).files, 1);

        // A removal in the same batch makes room for a new entry.
        let remove = Change::Remove { file_id: 10 };
        tree.apply_within(&[lost_file(12), remove], 3, NAME_LIMIT);
        assert_eq!((tree.len(), tree.skipped()), (3, 1));
        assert_eq!(tree.nodes_of(12).len(), 1);
    }

    #[test]
    fn what_a_change_adds_to_skipped_never_wraps() {
        let nameless = Change::Set(OwnedRecord {
            file_id: 11,
            links: Vec::new(),
            logical: 1,
            allocated: 1,
            modified: 0,
            flags: Flags::default(),
        });
        // A record without names, a name over the limit, no room for a node.
        for (change, node_limit, name_limit) in [
            (nameless, NONE as usize, NAME_LIMIT),
            (lost_file(10), NONE as usize, 0),
            (lost_file(10), 1, NAME_LIMIT),
        ] {
            let mut tree = TreeBuilder::new(5, b"root").finish();
            // As a saved scan may say.
            tree.add_skipped(u64::MAX);
            tree.apply_within(&[change], node_limit, name_limit);
            assert_eq!(tree.skipped(), u64::MAX);
        }
    }

    fn named(file_id: u64, name: String) -> OwnedRecord {
        OwnedRecord {
            file_id,
            links: vec![OwnedLink {
                parent_id: 5,
                name: name.into_bytes(),
            }],
            logical: 1,
            allocated: 1,
            modified: 0,
            flags: Flags::default(),
        }
    }

    #[test]
    fn a_few_changes_do_not_move_a_loaded_tree_in_memory() {
        let mut builder = TreeBuilder::new(5, b"root");
        for file_id in 10..6_410 {
            named(file_id, format!("{file_id}")).with_record(|record| builder.add(record));
        }
        let meta = SnapshotMeta {
            volume_id: 1,
            taken_at: 2,
            cursor: Vec::new(),
        };
        let mut bytes = Vec::new();
        save(&builder.finish(), &meta, &mut bytes).unwrap();
        let (mut tree, _) = load_sized(&mut &bytes[..], bytes.len() as u64).unwrap();
        let places = |tree: &Tree| {
            let (nodes, names) = (tree.nodes.as_ptr().addr(), tree.names.as_ptr().addr());
            (nodes, names, tree.by_file_id.as_ptr().addr())
        };
        let (before, reserved) = (places(&tree), tree.heap_bytes());

        // One in 64 of the entries.
        let changes: Vec<Change> = (0..100)
            .map(|n| Change::Set(named(10_000 + n, format!("{n}"))))
            .collect();
        tree.apply(&changes);
        assert_eq!(tree.len(), 6_501);
        assert_eq!((places(&tree), tree.heap_bytes()), (before, reserved));
    }

    #[test]
    fn the_order_by_file_id_holds_wherever_files_come_and_go() {
        let ids = |of: &[u64]| -> Vec<Change> {
            let records = of.iter().map(|&id| named(id, format!("{id}")));
            records.map(Change::Set).collect()
        };
        let gone = |file_id| Change::Remove { file_id };
        let mut tree = TreeBuilder::new(5, b"root").finish();
        for (mut changes, removed, expected) in [
            (ids(&[30, 10, 20]), &[][..], &[5, 10, 20, 30][..]),
            // At both ends, next to each other and in between.
            (
                ids(&[1, 40, 41, 15, 25, 16]),
                &[],
                &[1, 5, 10, 15, 16, 20, 25, 30, 40, 41],
            ),
            // Into the places of those that go.
            (
                ids(&[2, 17, 50]),
                &[1, 16, 41],
                &[2, 5, 10, 15, 17, 20, 25, 30, 40, 50],
            ),
            (ids(&[]), &[2, 50, 20], &[5, 10, 15, 17, 25, 30, 40]),
        ] {
            changes.extend(removed.iter().copied().map(gone));
            tree.apply(&changes);
            let order: Vec<u64> = (tree.by_file_id.iter())
                .map(|&n| tree.nodes[n as usize].file_id)
                .collect();
            assert_eq!(order, expected);
        }

        // Names of one file go by the place of their nodes.
        let mut twice = named(17, "a".to_string());
        twice.links.push(OwnedLink {
            parent_id: 5,
            name: b"b".to_vec(),
        });
        tree.apply(&[Change::Set(twice)]);
        let sorted = |list: &[u32]| list.is_sorted_by_key(|&n| (tree.nodes[n as usize].file_id, n));
        assert!(sorted(&tree.by_file_id));
        assert_eq!(tree.nodes_of(17).len(), 2);
    }

    #[test]
    fn an_id_given_again_is_told_by_the_update_that_gave_it() {
        let set = |file_id: u64| Change::Set(named(file_id, format!("{file_id}")));
        let gone = |file_id| Change::Remove { file_id };
        let mut tree = TreeBuilder::new(5, b"root").finish();
        tree.apply(&[set(10), set(11)]);
        let of = |tree: &Tree, file_id| tree.nodes_of(file_id)[0];
        let (first, stays) = (of(&tree, 10), of(&tree, 11));
        let before = tree.updates();
        assert_eq!(before, 1);
        // Neither a new slot nor a freed one has been taken again.
        assert!(!tree.taken_again_since(first, 0));

        tree.apply(&[gone(10)]);
        assert!(!tree.contains(first) && !tree.taken_again_since(first, before));
        tree.apply(&[set(12)]);

        assert_eq!(of(&tree, 12), first);
        assert_eq!(tree.updates(), 3);
        assert!(tree.taken_again_since(first, before));
        assert!(tree.taken_again_since(first, 2));
        assert!(!tree.taken_again_since(first, 3));
        assert!(!tree.taken_again_since(stays, 0));
        assert!(!tree.taken_again_since(tree.root(), 0));

        // In one update too.
        tree.apply(&[gone(11), set(13)]);
        assert_eq!(of(&tree, 13), stays);
        assert!(tree.taken_again_since(stays, 3));
        // Nothing to apply is no update.
        tree.apply(&[]);
        assert_eq!(tree.updates(), 4);
    }

    #[test]
    fn a_name_too_long_to_store_is_skipped() {
        let mut tree = TreeBuilder::new(5, b"root").finish();
        tree.apply_within(&[lost_file(10)], NONE as usize, 0);
        assert_eq!((tree.len(), tree.skipped()), (1, 1));
    }
}
