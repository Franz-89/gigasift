//! Which nodes of the tree take part in the search. Nothing is read from disk.

use std::iter;

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

use crate::Options;
use crate::bits::Bits;

/// An entry with any of these is left out, with everything below it. A cloud
/// file is left out too, but not a cloud folder: every folder of a synced drive
/// can be marked so while its files are on the disk.
const LEFT_OUT: u16 =
    Flags::LINK.0 | Flags::SYSTEM.0 | Flags::HIDDEN.0 | Flags::EXTRA_NAME.0 | Flags::SYNTHETIC.0;

pub(crate) struct Selection {
    /// Where the walk began, if anywhere.
    top: Option<NodeId>,
    eligible: Bits,
    /// Folders with something left out at any depth.
    partial: Bits,
    same_size: Vec<(u64, NodeId)>,
}

impl Selection {
    pub(crate) fn new(tree: &Tree, options: &Options<'_>) -> Self {
        let mut selection = Self {
            top: None,
            eligible: Bits::new(tree.id_limit()),
            partial: Bits::new(tree.id_limit()),
            same_size: Vec::new(),
        };
        let mut excluded = Bits::new(tree.id_limit());
        for &id in options.excluded.iter().filter(|&&id| tree.contains(id)) {
            excluded.insert(id);
        }
        let start = options.within.unwrap_or(tree.root());
        if tree.contains(start) && is_reachable(tree, &excluded, start) {
            selection.top = Some(start);
            selection.walk(tree, &excluded, start, options.min_size.max(1));
            for &folder in options.unreadable.iter().filter(|&&id| tree.contains(id)) {
                selection.mark_partial(tree, folder);
            }
            selection.same_size = shared_sizes(std::mem::take(&mut selection.same_size));
        }
        selection
    }

    /// Whether the node takes part, whatever its size.
    pub(crate) fn is_eligible(&self, id: NodeId) -> bool {
        self.eligible.contains(id)
    }

    /// Whether something below an eligible folder does not take part.
    pub(crate) fn holds_ineligible(&self, id: NodeId) -> bool {
        self.partial.contains(id)
    }

    /// The eligible folders, each before those it holds.
    pub(crate) fn folders(&self, tree: &Tree) -> Vec<NodeId> {
        let is_one =
            |id: &NodeId| self.is_eligible(*id) && tree.flags(*id).contains(Flags::DIRECTORY);
        let mut folders: Vec<NodeId> = self.top.into_iter().filter(is_one).collect();
        let mut next = 0;
        while let Some(&folder) = folders.get(next) {
            folders.extend(tree.children(folder).filter(is_one));
            next += 1;
        }
        folders
    }

    /// Size and node of the files large enough that share their size with
    /// another, sorted by size and then by node.
    pub(crate) fn same_size(&self) -> &[(u64, NodeId)] {
        &self.same_size
    }

    fn walk(&mut self, tree: &Tree, excluded: &Bits, start: NodeId, min_size: u64) {
        let mut stack = vec![start];
        while let Some(id) = stack.pop() {
            self.eligible.insert(id);
            if !tree.flags(id).contains(Flags::DIRECTORY) {
                let size = tree.totals(id).logical;
                if size >= min_size {
                    self.same_size.push((size, id));
                }
                continue;
            }
            // Some of its content may be elsewhere.
            if tree.flags(id).contains(Flags::CLOUD) {
                self.mark_partial(tree, id);
            }
            for child in tree.children(id) {
                if admits(tree, excluded, child) {
                    stack.push(child);
                } else {
                    self.mark_partial(tree, id);
                }
            }
        }
    }

    fn mark_partial(&mut self, tree: &Tree, folder: NodeId) {
        // A marked folder already has all its ancestors marked.
        for id in iter::successors(Some(folder), |&n| tree.parent(n)) {
            if !self.partial.insert(id) {
                break;
            }
        }
    }
}

/// The root's flags do not count: a Windows volume root is hidden and system.
fn admits(tree: &Tree, excluded: &Bits, id: NodeId) -> bool {
    let flags = tree.flags(id);
    let cloud_file = flags.contains(Flags::CLOUD) && !flags.contains(Flags::DIRECTORY);
    !excluded.contains(id) && (id == tree.root() || (flags.0 & LEFT_OUT == 0 && !cloud_file))
}

fn is_reachable(tree: &Tree, excluded: &Bits, id: NodeId) -> bool {
    iter::successors(Some(id), |&n| tree.parent(n)).all(|n| admits(tree, excluded, n))
}

fn shared_sizes(mut files: Vec<(u64, NodeId)>) -> Vec<(u64, NodeId)> {
    files.sort_unstable_by_key(|&(size, id)| (size, id.0));
    files
        .chunk_by(|a, b| a.0 == b.0)
        .filter(|run| run.len() > 1)
        .flatten()
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use gigasift_core::record::Record;

    use super::*;
    use crate::testing::{BIG, Fixture, ROOT_FILE_ID, TOP};

    fn found(tree: &Tree, options: &Options<'_>) -> Vec<NodeId> {
        let selection = Selection::new(tree, options);
        selection.same_size().iter().map(|&(_, id)| id).collect()
    }

    fn all(tree: &Tree) -> Vec<NodeId> {
        found(tree, &Options::default())
    }

    #[test]
    fn default_options() {
        let options = Options::default();
        assert_eq!((options.within, options.min_size), (None, 1 << 20));
        assert_eq!(options.readers.get(), 1);
        assert!(options.excluded.is_empty() && options.transient.is_empty());
    }

    #[test]
    fn only_sizes_shared_by_two_or_more_files_are_grouped_in_order() {
        let mut fixture = Fixture::new();
        let c = fixture.file(TOP, BIG + 1, Flags::default());
        let a = fixture.file(TOP, BIG, Flags::default());
        fixture.file(TOP, BIG + 2, Flags::default());
        let d = fixture.file(TOP, BIG + 1, Flags::default());
        let b = fixture.file(TOP, BIG, Flags::default());
        let tree = fixture.finish();
        let selection = Selection::new(&tree, &Options::default());
        let expected = [(BIG, a), (BIG, b), (BIG + 1, c), (BIG + 1, d)];
        assert_eq!(selection.same_size(), expected);
    }

    #[test]
    fn files_under_the_minimum_size_are_not_candidates_but_stay_eligible() {
        let mut fixture = Fixture::new();
        let small = fixture.file(TOP, (1 << 20) - 1, Flags::default());
        fixture.file(TOP, (1 << 20) - 1, Flags::default());
        let exact = [(); 2].map(|()| fixture.file(TOP, 1 << 20, Flags::default()));
        let tree = fixture.finish();
        assert_eq!(all(&tree), exact);
        let selection = Selection::new(&tree, &Options::default());
        assert!(selection.is_eligible(small));
        assert!(!selection.holds_ineligible(tree.root()));
    }

    #[test]
    fn empty_files_are_never_candidates() {
        let mut fixture = Fixture::new();
        for size in [0, 0, 1, 1] {
            fixture.file(TOP, size, Flags::default());
        }
        let tree = fixture.finish();
        let options = Options {
            min_size: 0,
            ..Options::default()
        };
        assert_eq!(found(&tree, &options), [NodeId(3), NodeId(4)]);
    }

    #[test]
    fn flagged_files_and_links_are_left_out() {
        for flags in [Flags::HIDDEN, Flags::SYSTEM, Flags::CLOUD, Flags::LINK] {
            let mut fixture = Fixture::new();
            let kept = [(); 2].map(|()| fixture.file(TOP, BIG, Flags::default()));
            let out = fixture.file(TOP, BIG, flags);
            let tree = fixture.finish();
            assert_eq!(all(&tree), kept, "{flags:?}");
            let selection = Selection::new(&tree, &Options::default());
            assert!(!selection.is_eligible(out));
            assert!(selection.holds_ineligible(tree.root()));
        }
    }

    #[test]
    fn flagged_folders_are_left_out_with_everything_below() {
        for flags in [Flags::HIDDEN, Flags::SYSTEM, Flags::LINK] {
            let mut fixture = Fixture::new();
            let dir = fixture.dir(TOP, flags);
            let deeper = fixture.dir(dir, Flags::default());
            let below = fixture.file(deeper, BIG, Flags::default());
            fixture.file(dir, BIG, Flags::default());
            let tree = fixture.finish();
            assert!(all(&tree).is_empty(), "{flags:?}");
            let selection = Selection::new(&tree, &Options::default());
            // What a link holds is moved away by the tree, so look at the folder too.
            assert!(!selection.is_eligible(dir), "{flags:?}");
            assert!(!selection.is_eligible(deeper) && !selection.is_eligible(below));
        }
    }

    #[test]
    fn a_cloud_folder_is_searched_but_never_counts_as_complete() {
        let mut fixture = Fixture::new();
        let outer = fixture.dir(TOP, Flags::default());
        let synced = fixture.dir(outer, Flags::CLOUD);
        let deeper = fixture.dir(synced, Flags::default());
        let local = [(); 2].map(|()| fixture.file(deeper, BIG, Flags::default()));
        let placeholder = fixture.file(synced, BIG, Flags::CLOUD);
        let tree = fixture.finish();
        assert_eq!(all(&tree), local);
        let selection = Selection::new(&tree, &Options::default());
        assert!(selection.is_eligible(synced) && !selection.is_eligible(placeholder));
        for dir in [tree.root(), outer, synced] {
            assert!(selection.holds_ineligible(dir));
        }
        assert!(!selection.holds_ineligible(deeper));
        let within = Options {
            within: Some(deeper),
            ..Options::default()
        };
        assert_eq!(found(&tree, &within), local);
    }

    #[test]
    fn a_cloud_root_is_searched_but_never_counts_as_complete() {
        let mut fixture = Fixture::new();
        fixture.builder.add(&Record {
            file_id: ROOT_FILE_ID,
            links: &[],
            logical: 0,
            allocated: 0,
            modified: 0,
            flags: Flags::DIRECTORY | Flags::CLOUD,
        });
        let kept = [(); 2].map(|()| fixture.file(TOP, BIG, Flags::default()));
        let tree = fixture.finish();
        assert_eq!(all(&tree), kept);
        assert!(Selection::new(&tree, &Options::default()).holds_ineligible(tree.root()));
    }

    #[test]
    fn only_the_first_name_of_a_file_is_a_candidate() {
        let mut fixture = Fixture::new();
        let first = fixture.add(TOP, 50, BIG, Flags::default());
        let extra = fixture.add(TOP, 50, BIG, Flags::default());
        let other = fixture.file(TOP, BIG, Flags::default());
        let tree = fixture.finish();
        assert_eq!(all(&tree), [first, other]);
        assert!(!Selection::new(&tree, &Options::default()).is_eligible(extra));
    }

    #[test]
    fn synthetic_and_unplaced_nodes_are_left_out() {
        let mut fixture = Fixture::new();
        let lost = NodeId(900);
        let orphan = fixture.file(lost, BIG, Flags::default());
        fixture.file(lost, BIG, Flags::default());
        let tree = fixture.finish();
        let orphans = tree.orphans().expect("lost files have a synthetic parent");
        assert!(all(&tree).is_empty());
        let selection = Selection::new(&tree, &Options::default());
        assert!(!selection.is_eligible(orphans) && !selection.is_eligible(orphan));
        for within in [orphans, orphan] {
            let options = Options {
                within: Some(within),
                ..Options::default()
            };
            assert!(!Selection::new(&tree, &options).is_eligible(within));
        }
    }

    #[test]
    fn excluded_zones_are_left_out_with_everything_below() {
        let mut fixture = Fixture::new();
        let dir = fixture.dir(TOP, Flags::default());
        let deeper = fixture.dir(dir, Flags::default());
        let below = fixture.file(deeper, BIG, Flags::default());
        let kept = [(); 2].map(|()| fixture.file(TOP, BIG, Flags::default()));
        let single = fixture.file(TOP, BIG, Flags::default());
        let tree = fixture.finish();
        let excluded = [dir, single, NodeId(u32::MAX)];
        let options = Options {
            excluded: &excluded,
            transient: &[NodeId(u32::MAX)],
            ..Options::default()
        };
        assert_eq!(found(&tree, &options), kept);
        let selection = Selection::new(&tree, &options);
        assert!(!selection.is_eligible(below) && !selection.is_eligible(single));
    }

    #[test]
    fn the_flags_of_the_root_do_not_count() {
        let mut fixture = Fixture::new();
        fixture.builder.add(&Record {
            file_id: ROOT_FILE_ID,
            links: &[],
            logical: 0,
            allocated: 0,
            modified: 0,
            flags: Flags::DIRECTORY | Flags::HIDDEN | Flags::SYSTEM,
        });
        let kept = [(); 2].map(|()| fixture.file(TOP, BIG, Flags::default()));
        let tree = fixture.finish();
        assert_eq!(all(&tree), kept);
        let within = Options {
            within: Some(kept[0]),
            ..Options::default()
        };
        assert!(Selection::new(&tree, &within).is_eligible(kept[0]));
        let excluded = Options {
            excluded: &[TOP],
            ..Options::default()
        };
        assert!(found(&tree, &excluded).is_empty());
    }

    #[test]
    fn within_limits_the_search_to_one_folder() {
        let mut fixture = Fixture::new();
        let dir = fixture.dir(TOP, Flags::default());
        let inside = [(); 2].map(|()| fixture.file(dir, BIG, Flags::default()));
        let outside = fixture.file(TOP, BIG, Flags::default());
        let tree = fixture.finish();
        let options = Options {
            within: Some(dir),
            ..Options::default()
        };
        assert_eq!(found(&tree, &options), inside);
        assert!(!Selection::new(&tree, &options).is_eligible(outside));
    }

    #[test]
    fn within_something_left_out_finds_nothing() {
        for flags in [Flags::HIDDEN, Flags::SYSTEM, Flags::default()] {
            let mut fixture = Fixture::new();
            let outer = fixture.dir(TOP, flags);
            let inner = fixture.dir(outer, Flags::default());
            for _ in 0..2 {
                fixture.file(inner, BIG, Flags::default());
            }
            let tree = fixture.finish();
            // Without a flag, the outer folder is excluded by the caller instead.
            let excluded = [outer];
            let options = Options {
                within: Some(inner),
                excluded: if flags == Flags::default() {
                    &excluded
                } else {
                    &[]
                },
                ..Options::default()
            };
            assert!(found(&tree, &options).is_empty(), "{flags:?}");
        }
    }

    #[test]
    fn within_outside_the_tree_finds_nothing() {
        let mut fixture = Fixture::new();
        for _ in 0..2 {
            fixture.file(TOP, BIG, Flags::default());
        }
        let tree = fixture.finish();
        let options = Options {
            within: Some(NodeId(tree.id_limit() as u32)),
            ..Options::default()
        };
        assert!(found(&tree, &options).is_empty());
    }

    #[test]
    fn a_folder_knows_that_something_below_it_is_left_out() {
        let mut fixture = Fixture::new();
        let tainted = fixture.dir(TOP, Flags::default());
        let middle = fixture.dir(tainted, Flags::default());
        fixture.file(middle, BIG, Flags::HIDDEN);
        let clean = fixture.dir(TOP, Flags::default());
        fixture.file(clean, BIG, Flags::default());
        let tree = fixture.finish();
        let selection = Selection::new(&tree, &Options::default());
        for dir in [tree.root(), tainted, middle] {
            assert!(selection.holds_ineligible(dir));
        }
        assert!(!selection.holds_ineligible(clean));
    }

    #[test]
    fn a_very_deep_tree_does_not_exhaust_the_stack() {
        let mut fixture = Fixture::new();
        let mut dir = TOP;
        for _ in 0..100_000 {
            dir = fixture.dir(dir, Flags::default());
        }
        let kept = [(); 2].map(|()| fixture.file(dir, BIG, Flags::default()));
        fixture.file(dir, BIG, Flags::HIDDEN);
        let tree = fixture.finish();
        assert_eq!(all(&tree), kept);
        assert!(Selection::new(&tree, &Options::default()).holds_ineligible(tree.root()));
        let options = Options {
            within: Some(dir),
            ..Options::default()
        };
        assert_eq!(found(&tree, &options), kept);
    }
}
