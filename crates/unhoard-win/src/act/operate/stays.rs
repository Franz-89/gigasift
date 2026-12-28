//! The copies that stay, looked at on the disk right before something that takes another one
//! goes: a tree tells what was there, and nobody knows what was done since.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::ops::ControlFlow;
use std::rc::Rc;

use unhoard_actions::{Item, Kind, Platform, State};
use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};

use super::kept::Altered;
use super::notes::{Entries, Folders, TakenGroup};
use super::{Names, Withheld, owned};

/// What was at a path of the disk at one moment.
#[derive(Debug)]
pub(super) struct Looked {
    pub(super) names: Names,
    itself: Told,
    /// How many entries it held, and one sum over all of them, whatever their order.
    holds: (u64, u64),
}

impl Looked {
    /// Whether the other was the same, at the same path.
    pub(super) fn same(&self, other: &Self) -> bool {
        (self.itself, self.holds) == (other.itself, other.holds)
    }
}

/// The kind, the id where it lasts, and the size and date of a file.
type Told = (Kind, Option<u64>, Option<(u64, i64)>);

fn told<P: Platform>(platform: &P, state: &State) -> Told {
    let id = platform.lasting_id(state.file_id).then_some(state.file_id);
    let file = (state.kind == Kind::File).then_some((state.logical, state.modified));
    (state.kind, id, file)
}

/// What is at `names` now, with all it holds. `known` is asked about each entry, with the number
/// of its folder and its name for all but the first: what it does not know has changed.
pub(super) fn look<P: Platform>(
    platform: &P,
    names: &[Vec<u8>],
    hasher: &RandomState,
    progress: &Progress,
    mut known: impl FnMut(Option<(usize, &[u8])>, &State) -> bool,
) -> Result<Looked, Altered> {
    let path: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
    let held = platform.open(&path)?;
    let state = platform.state(&held)?;
    if state.cloud || !known(None, &state) {
        return Err(Altered::Changed);
    }
    let mut holds = (0u64, 0u64);
    if state.kind == Kind::Directory {
        // By the number of the entry.
        let mut paths = vec![0u64];
        let mut altered = false;
        platform.contents(&held, &mut |entry| {
            let folder = usize::try_from(entry.folder).unwrap_or(usize::MAX);
            let above = paths.get(folder);
            let path = hasher.hash_one((above, entry.name));
            altered = progress.is_cancelled()
                || above.is_none()
                || entry.state.cloud
                || !known(Some((folder, entry.name)), &entry.state);
            paths.push(path);
            let entry = hasher.hash_one((path, told(platform, &entry.state)));
            holds = (holds.0 + 1, holds.1.wrapping_add(entry));
            match altered {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        })?;
        if altered {
            return Err(Altered::Changed);
        }
    }
    Ok(Looked {
        names: names.to_vec(),
        itself: told(platform, &state),
        holds,
    })
}

/// A copy that some items need to stay.
struct Wanted {
    /// Where the copies that may stand for them are, the best first: one list for the whole group.
    copies: Rc<Vec<NodeId>>,
    /// Where in each of them it is what the items take: nowhere for the whole.
    below: Names,
    /// Those before were not as the tree has them, and are not looked at again.
    next: usize,
}

/// What has to be found on the disk before each item goes.
pub(super) struct Stays<'a, L> {
    tree: &'a Tree,
    wanted: Vec<Wanted>,
    of: HashMap<NodeId, Vec<usize>>,
    entries: Entries<'a, L>,
    folders: Folders<'a>,
    hasher: &'a RandomState,
}

impl<'a, L: Fn(u64) -> bool> Stays<'a, L> {
    /// For what `items` take of `groups`, of which the user was not told that nothing stays.
    pub(super) fn new(
        tree: &'a Tree,
        items: &[Item],
        groups: impl Iterator<Item = TakenGroup>,
        lasting: L,
        hasher: &'a RandomState,
    ) -> Self {
        let mut wanted: Vec<Wanted> = Vec::new();
        let mut of: HashMap<NodeId, Vec<usize>> = HashMap::new();
        for group in groups {
            let copies = Rc::new(group.stays);
            let mut places: HashMap<Names, usize> = HashMap::new();
            for (item, below) in group.needs {
                let place = *places.entry(below).or_insert_with_key(|below| {
                    wanted.push(Wanted {
                        copies: Rc::clone(&copies),
                        below: below.clone(),
                        next: 0,
                    });
                    wanted.len() - 1
                });
                of.entry(items[item].node).or_default().push(place);
            }
        }
        Self {
            tree,
            wanted,
            of,
            entries: Entries::new(tree, lasting, hasher),
            folders: Folders::default(),
            hasher,
        }
    }

    /// Looks for a copy of all that the item takes. `differs` gets the paths of what is not as the
    /// tree has it, the item too if a copy is missing.
    pub(super) fn check<P: Platform>(
        &mut self,
        item: NodeId,
        platform: &P,
        progress: &Progress,
        differs: &mut Vec<Names>,
    ) -> Result<Vec<Looked>, Withheld> {
        let places = self.of.remove(&item).unwrap_or_default().into_iter();
        let found: Option<_> = places
            .map(|place| self.copy(place, platform, progress, differs))
            .collect();
        found.ok_or_else(|| {
            if !progress.is_cancelled() {
                differs.push(owned(&self.tree.path(item)));
            }
            Withheld::CopyGone
        })
    }

    fn copy<P: Platform>(
        &mut self,
        place: usize,
        platform: &P,
        progress: &Progress,
        differs: &mut Vec<Names>,
    ) -> Option<Looked> {
        loop {
            let wanted = &self.wanted[place];
            let &copy = wanted.copies.get(wanted.next)?;
            if let Some(node) = self.folders.below(self.tree, copy, &wanted.below) {
                match self.as_known(node, platform, progress) {
                    Ok(looked) => return Some(looked),
                    Err(_) if progress.is_cancelled() => return None,
                    Err(_) => differs.push(owned(&self.tree.path(node))),
                }
            }
            self.wanted[place].next += 1;
        }
    }

    /// What is at the place of the node, if it is all that the tree has there and no more.
    fn as_known<P: Platform>(
        &mut self,
        top: NodeId,
        platform: &P,
        progress: &Progress,
    ) -> Result<Looked, Altered> {
        let whole = self.entries.of(top).ok_or(Altered::Untellable)?;
        // By the number of the entry.
        let mut nodes = Vec::new();
        let names = owned(&self.tree.path(top));
        let looked = look(platform, &names, self.hasher, progress, |place, state| {
            let node = match place {
                None => Some(top),
                Some((folder, name)) => {
                    let folder = nodes.get(folder).copied().flatten();
                    folder.and_then(|folder| self.folders.child(self.tree, folder, name))
                }
            };
            nodes.push(node);
            let known = node.and_then(|node| self.entries.own(node));
            known.is_some_and(|known| known.is(state))
        })?;
        let all = looked.holds.0 == whole.holds.0;
        all.then_some(looked).ok_or(Altered::Changed)
    }
}
