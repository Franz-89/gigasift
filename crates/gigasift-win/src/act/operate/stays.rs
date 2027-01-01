//! The copies that stay, looked at on the disk right before something that takes another one
//! goes: a tree tells what was there, and nobody knows what was done since.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gigasift_actions::{Entry, Item, Kind, Platform, State};
use gigasift_archive::Survey;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use super::kept::{Altered, shown};
use super::notes::{Entries, Folders, TakenGroup};
use super::{Names, Withheld, owned};
use crate::walk::unix_time;

/// What was at a path of the disk at one moment.
#[derive(Clone, Debug)]
pub(super) struct Looked {
    pub(super) names: Names,
    /// The id where it lasts.
    id: Option<u64>,
    itself: Told,
    /// Over what it held, with the ids.
    ids: Sum,
    holds: Sum,
    /// The names of the folder with which it went to the Bin, if the archive that was made of that
    /// folder first has it as it was here: the archive stands for it now.
    pub(super) archived: Option<Arc<Names>>,
}

impl Looked {
    /// Whether the other was the same, at the same path.
    pub(super) fn same(&self, other: &Self) -> bool {
        (self.id, self.itself, self.ids) == (other.id, other.itself, other.ids)
    }

    /// The same, for which the archive of this folder stands now.
    pub(super) fn archived_in(&self, folder: &Arc<Names>) -> Self {
        Self {
            archived: Some(Arc::clone(folder)),
            ..self.clone()
        }
    }
}

impl Altered {
    /// Whether it may still be as it was, and only could not be looked at.
    fn is_unread(&self) -> bool {
        matches!(self, Self::InUse | Self::Unreadable(_))
    }
}

/// The kind, and the size and date of a file.
type Told = (Kind, Option<(u64, i64)>);

fn told(state: &State) -> Told {
    let file = (state.kind == Kind::File).then_some((state.logical, dated(state.modified)));
    (state.kind, file)
}

/// A date in seconds, one for all that is no later than the first second there is: the two
/// scanners tell a file without a date in different ways.
fn dated(seconds: i64) -> i64 {
    seconds.max(-TO_1970)
}

/// The seconds from where the dates of files start, in 1601.
const TO_1970: i64 = 11_644_473_600;

/// The id of what a platform lists, where it lasts. Without one, as for some files of ReFS whose
/// id does not fit the tree, two files with the same name, size and date count as the same.
fn lasting<P: Platform>(platform: &P, state: &State) -> Option<u64> {
    platform.lasting_id(state.file_id).then_some(state.file_id)
}

/// How many entries a folder holds, and one sum over all of them, whatever their order.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) struct Sum(u64, u64);

impl Sum {
    fn add(&mut self, entry: u64) {
        *self = Self(self.0 + 1, self.1.wrapping_add(entry));
    }
}

/// Sums up a folder as a platform lists it.
pub(super) struct Summing<'h> {
    hasher: &'h RandomState,
    /// The path of each entry by its number, as one number.
    paths: Vec<u64>,
    pub(super) sum: Sum,
}

impl<'h> Summing<'h> {
    pub(super) fn new(hasher: &'h RandomState) -> Self {
        Self {
            hasher,
            paths: vec![TOP],
            sum: Sum::default(),
        }
    }

    /// Returns the path of the entry, `None` if its folder was not listed.
    pub(super) fn add<P: Platform>(&mut self, platform: &P, entry: &Entry<'_>) -> Option<u64> {
        let folder = usize::try_from(entry.folder).unwrap_or(usize::MAX);
        let above = self.paths.get(folder).copied();
        let path = above.map(|above| step(self.hasher, above, entry.name));
        self.paths.push(path.unwrap_or_default());
        // An archive tells none of a folder.
        let id = lasting(platform, &entry.state).filter(|_| entry.state.kind == Kind::File);
        let told = (path, told(&entry.state), id);
        self.sum.add(self.hasher.hash_one(told));
        path
    }
}

/// The path of a folder below itself, as [`step`] tells the others.
const TOP: u64 = 0;

fn step(hasher: &RandomState, above: u64, name: &[u8]) -> u64 {
    hasher.hash_one((above, name))
}

/// What the archive made of `survey` has at `names` below the folder, in the terms of
/// [`Summing`], the same whichever of the two tells it. `ids` are those of the files that were
/// read for it, in the order of the entries.
fn archived(
    survey: &Survey,
    ids: &[Option<u64>],
    names: &[Vec<u8>],
    hasher: &RandomState,
) -> Option<(Told, Option<u64>, Sum)> {
    let entries = survey.entries();
    let id = |entry: usize| ids.get(entry).copied().flatten();
    // In the order of these names, that of a folder with a `/` at its end.
    let top = entries.first()?.archive_name().as_bytes();
    let mut name = [top, &names.join(&b'/')].concat();
    let find = |name: &[u8]| {
        let found = entries.binary_search_by(|entry| entry.archive_name().as_bytes().cmp(name));
        found.ok()
    };
    if !names.is_empty() {
        if let Some(file) = find(&name) {
            return Some((told_of(&entries[file]), id(file), Sum::default()));
        }
        name.push(b'/');
    }
    let folder = find(&name)?;
    let inside = (folder + 1..entries.len()).map_while(|entry| {
        let below = entries[entry].archive_name().as_bytes();
        let below = below.strip_prefix(&*name)?;
        Some((entry, below.strip_suffix(b"/").unwrap_or(below)))
    });
    let mut sum = Sum::default();
    for (entry, below) in inside {
        let names = below.split(|&byte| byte == b'/');
        let path = names.fold(TOP, |above, name| step(hasher, above, name));
        let told = (Some(path), told_of(&entries[entry]), id(entry));
        sum.add(hasher.hash_one(told));
    }
    Some((told_of(&entries[folder]), None, sum))
}

/// As [`told`], of what is in an archive.
fn told_of(entry: &gigasift_archive::Entry) -> Told {
    match entry.is_dir() {
        true => (Kind::Directory, None),
        false => (Kind::File, Some((entry.size(), seconds(entry.modified())))),
    }
}

/// A date as a scan and a platform tell it.
fn seconds(time: SystemTime) -> i64 {
    let start = SystemTime::UNIX_EPOCH - Duration::from_secs(TO_1970.unsigned_abs());
    let since = time.duration_since(start).unwrap_or_default();
    dated(unix_time(
        i64::try_from(since.as_nanos() / 100).unwrap_or_default(),
    ))
}

/// What the archive of a folder made in the operation has, kept until it is known whether the
/// folder went to the Bin.
#[derive(Debug)]
pub(super) struct Archived {
    /// Over all that is in it.
    pub(super) all: Sum,
    /// Of the copies looked at in that folder, which the archive has: the item each was looked at
    /// for, and its places in the list of that item.
    pub(super) copies: Vec<(Names, Vec<usize>)>,
}

impl Archived {
    /// `survey` is what the archive was made of, with `ids` as [`archived`] takes them, `folder`
    /// the names of its folder. `copies` were looked at in it before, and `looked` gives each of
    /// them.
    pub(super) fn new<'l>(
        survey: &Survey,
        ids: &[Option<u64>],
        folder: &[Vec<u8>],
        mut copies: Vec<(Names, Vec<usize>)>,
        looked: impl Fn(&Names, usize) -> Option<&'l Looked>,
        hasher: &RandomState,
    ) -> Self {
        for (item, places) in &mut copies {
            places.retain(|&place| {
                looked(item, place).is_some_and(|copy| {
                    let below = copy.names.get(folder.len()..);
                    let has = below.and_then(|below| archived(survey, ids, below, hasher));
                    let id = copy.id.filter(|_| copy.itself.0 == Kind::File);
                    has == Some((copy.itself, id, copy.holds))
                })
            });
        }
        Self {
            all: archived(survey, ids, &[], hasher).map_or(Sum::default(), |(.., all)| all),
            copies,
        }
    }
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
    let mut ids = Sum::default();
    let mut holds = Summing::new(hasher);
    if state.kind == Kind::Directory {
        let mut altered = false;
        platform.contents(&held, &mut |entry| {
            let folder = usize::try_from(entry.folder).unwrap_or(usize::MAX);
            let path = holds.add(platform, entry);
            ids.add(hasher.hash_one((path, told(&entry.state), lasting(platform, &entry.state))));
            altered = progress.is_cancelled()
                || path.is_none()
                || entry.state.cloud
                || !known(Some((folder, entry.name)), &entry.state);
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
        id: lasting(platform, &state),
        itself: told(&state),
        ids,
        holds: holds.sum,
        archived: None,
    })
}

/// A copy that some items need to stay.
struct Wanted {
    /// Where the copies that may stand for them are, the best first: one list for the whole group.
    copies: Rc<Vec<NodeId>>,
    /// Where in each of them the like of the items is: nowhere if they need the whole.
    below: Names,
    /// Those before were not as the tree has them, and are not looked at again.
    next: usize,
    /// The last of those that may still be as the tree has it, as it could not be looked at.
    unread: Option<(Names, Altered)>,
    /// What was found last, which is the same for every item as long as nothing changes.
    found: Option<Arc<Looked>>,
}

/// What has to be found on the disk before each item goes.
pub(super) struct Stays<'e, 'a, L> {
    tree: &'a Tree,
    wanted: Vec<Wanted>,
    /// The places in `wanted` for each item, in lists that items share.
    of: HashMap<NodeId, Vec<Rc<[usize]>>>,
    entries: &'e mut Entries<'a, L>,
    hasher: &'e RandomState,
    folders: Folders<'a>,
}

impl<'e, 'a, L: Fn(u64) -> bool + Copy> Stays<'e, 'a, L> {
    /// For what `items` take of `groups`, of which the user was not told that nothing stays.
    pub(super) fn new(
        tree: &'a Tree,
        items: &[Item],
        groups: impl IntoIterator<Item = TakenGroup>,
        entries: &'e mut Entries<'a, L>,
        hasher: &'e RandomState,
    ) -> Self {
        let mut wanted: Vec<Wanted> = Vec::new();
        let mut of: HashMap<NodeId, Vec<Rc<[usize]>>> = HashMap::new();
        for group in groups {
            let copies = Rc::new(group.stays);
            let mut places: HashMap<Names, usize> = HashMap::new();
            // By where each list of names is, which stays there as long as the group does.
            let mut lists: HashMap<*const Names, Rc<[usize]>> = HashMap::new();
            for (item, likes) in &group.needs {
                let list = lists.entry(likes.as_ptr()).or_insert_with(|| {
                    let place = |below: &Names| {
                        *places.entry(below.clone()).or_insert_with_key(|below| {
                            wanted.push(Wanted {
                                copies: Rc::clone(&copies),
                                below: below.clone(),
                                next: 0,
                                unread: None,
                                found: None,
                            });
                            wanted.len() - 1
                        })
                    };
                    likes.iter().map(place).collect()
                });
                let lists = of.entry(items[*item].node).or_default();
                lists.push(Rc::clone(list));
            }
        }
        Self {
            tree,
            wanted,
            of,
            entries,
            hasher,
            folders: Folders::new(tree),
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
    ) -> Result<Vec<Arc<Looked>>, Withheld> {
        let lists = self.of.remove(&item).unwrap_or_default();
        let places = lists.iter().flat_map(|list| list.iter());
        let found: Result<_, _> = places
            .map(|&place| self.copy(place, platform, progress, differs))
            .collect();
        found.inspect_err(|_| {
            if !progress.is_cancelled() {
                differs.push(owned(&self.tree.path(item)));
            }
        })
    }

    /// Looks for one of `names`, the other names of an item, each once and in this order. `None`
    /// if there are none to look for.
    pub(super) fn by_name<P: Platform>(
        &mut self,
        names: &[NodeId],
        platform: &P,
        progress: &Progress,
        differs: &mut Vec<Names>,
    ) -> Option<Result<Arc<Looked>, Withheld>> {
        let mut why = None;
        for &name in names {
            match self.as_known(name, platform, progress) {
                Ok(looked) => return Some(Ok(Arc::new(looked))),
                Err(_) if progress.is_cancelled() => return Some(Err(Withheld::CopyGone)),
                Err(altered) => {
                    let names = owned(&self.tree.path(name));
                    if altered.is_unread() {
                        let path = shown(&names);
                        why = Some(Withheld::CopyUnread { path, why: altered });
                    }
                    differs.push(names);
                }
            }
        }
        (!names.is_empty()).then(|| Err(why.unwrap_or(Withheld::CopyGone)))
    }

    fn copy<P: Platform>(
        &mut self,
        place: usize,
        platform: &P,
        progress: &Progress,
        differs: &mut Vec<Names>,
    ) -> Result<Arc<Looked>, Withheld> {
        loop {
            // One item can need many files, and the look at a file does not ask.
            if progress.is_cancelled() {
                return Err(Withheld::CopyGone);
            }
            let wanted = &self.wanted[place];
            let Some(&copy) = wanted.copies.get(wanted.next) else {
                return Err(match &wanted.unread {
                    Some((names, why)) => Withheld::CopyUnread {
                        path: shown(names),
                        why: why.clone(),
                    },
                    None => Withheld::CopyGone,
                });
            };
            if let Some(node) = self.folders.below(copy, &wanted.below) {
                match self.as_known(node, platform, progress) {
                    Ok(looked) => {
                        let found = &mut self.wanted[place].found;
                        let same = found.take().filter(|found| {
                            (&found.names, found.holds) == (&looked.names, looked.holds)
                                && found.same(&looked)
                        });
                        return Ok(Arc::clone(
                            found.insert(same.unwrap_or_else(|| Arc::new(looked))),
                        ));
                    }
                    Err(_) if progress.is_cancelled() => continue,
                    Err(why) => {
                        let names = owned(&self.tree.path(node));
                        if why.is_unread() {
                            self.wanted[place].unread = Some((names.clone(), why));
                        }
                        differs.push(names);
                    }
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
        let below = self.entries.below(top).ok_or(Altered::Untellable)?;
        // By the number of the entry.
        let mut nodes = Vec::new();
        let names = owned(&self.tree.path(top));
        let looked = look(platform, &names, self.hasher, progress, |place, state| {
            let node = match place {
                None => Some(top),
                Some((folder, name)) => {
                    let folder = nodes.get(folder).copied().flatten();
                    folder.and_then(|folder| self.folders.child(folder, name))
                }
            };
            nodes.push(node);
            let known = node.and_then(|node| self.entries.own(node));
            known.is_some_and(|known| known.is(state))
        })?;
        let all = looked.holds.0 == below;
        all.then_some(looked).ok_or(Altered::Changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntfs::record;

    /// A tree has the dates as its scanner tells them, and an archive as the disk does.
    #[test]
    fn a_date_is_the_same_whichever_way_it_is_told() {
        let start = SystemTime::UNIX_EPOCH - Duration::from_secs(TO_1970.unsigned_abs());
        let told = |modified| {
            told(&State {
                file_id: 1,
                kind: Kind::File,
                logical: 1,
                modified,
                cloud: false,
            })
        };
        let mut dates = Vec::new();
        for ticks in [0, 1, 9_999_999, 10_000_000, 133_444_736_000_000_000u64] {
            let rest = (ticks % 10_000_000) as u32 * 100;
            let on_disk = start + Duration::new(ticks / 10_000_000, rest);
            let archived = (Kind::File, Some((1, seconds(on_disk))));
            assert_eq!(told(unix_time(ticks as i64)), archived, "{ticks}");
            assert_eq!(told(record::unix_time(ticks)), archived, "{ticks}");
            dates.push(archived);
        }
        assert_ne!(dates[2], dates[3]);
        assert_ne!(dates[3], dates[4]);
    }
}
