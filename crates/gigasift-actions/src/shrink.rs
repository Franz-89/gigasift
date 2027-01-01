//! Compresses files where they are, and brings them back: nothing is taken away, and programs go
//! on using the files as before.
//!
//! An [`InPlacePlan`] says which files of the chosen folders are worth it. [`run_in_place`] goes
//! through them with an [`InPlace`] platform, checking each on the disk right before, and writes
//! one line for each folder in the [`Ledger`].

use std::collections::{BTreeMap, HashSet};
use std::io;

use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use crate::contents::{LinkedSizes, difference, scanned};
use crate::guard::{Guard, Place, PlaceKind, Refusal, UnknownPlace, Verdict, Warning};
use crate::plan::Action;
use crate::platform::{Failure, Platform};
use crate::run::{Ending, Intent, Ledger};

#[cfg(test)]
mod tests;

/// Files up to here take one unit of the disk, or less, whatever is done to them.
const SMALL: u64 = 4096;

/// What has to stay free on a disk while files grow back.
pub const ROOM_TO_LEAVE: u64 = 1 << 30;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    Compress,
    Decompress,
}

impl Way {
    fn action(self) -> Action {
        match self {
            Self::Compress => Action::Compress,
            Self::Decompress => Action::Decompress,
        }
    }
}

/// A disk whose files can be compressed where they are. The content, the dates, the attributes
/// and the id of a file stay as they were.
pub trait InPlace: Platform {
    /// What an opened file takes on the disk now.
    fn on_disk(&self, held: &Self::Held) -> Result<u64, Failure>;

    /// Compresses an opened file. It never does so behind who has it open for writing, which is
    /// [`Failure::InUse`], nor where the user has no right to write, which is
    /// [`Failure::Denied`], even if the system would.
    fn compress(&self, held: &Self::Held) -> Result<Pressed, Failure>;

    /// Undoes [`compress`](Self::compress), with the same limits. It does nothing to a file
    /// compressed in another way.
    fn decompress(&self, held: &Self::Held) -> Result<Pressed, Failure>;

    /// What the user can still write on the disk.
    fn free_space(&self) -> Result<u64, Failure>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pressed {
    Done,
    /// It was so already.
    Already,
    /// It would not take less, and is as it was.
    NotSmaller,
    /// It is stored in another way that does not go with this one, such as encrypted.
    Special,
}

/// Why a file is left as it is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Left {
    Small,
    /// Its content is, or may be, in the cloud.
    Cloud,
    /// The system can need it before it can read what is compressed.
    Driver,
    Already,
    NotSmaller,
    Special,
    InUse,
    Denied,
    /// It is not as the scan saw it.
    Changed,
    Missing,
    Failed,
}

/// How many files are left, by reason.
pub type LeftFiles = BTreeMap<Left, u64>;

/// Why nothing in a chosen file or folder is touched.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unfit {
    Guard(Refusal),
    /// It is in this synced folder, or holds it.
    Synced(NodeId),
    Link,
}

/// One chosen file or folder.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct InPlaceItem {
    pub node: NodeId,
    /// One name of each file to go through. None is in two items.
    pub files: Vec<NodeId>,
    /// What the files take on the disk, as the scan saw them.
    pub allocated: u64,
    pub logical: u64,
    /// What is left out from the start.
    pub left: LeftFiles,
}

/// What is to be done to a selection.
#[derive(Clone)]
pub struct InPlacePlan<'t> {
    tree: &'t Tree,
    way: Way,
    items: Vec<InPlaceItem>,
    refused: Vec<(NodeId, Unfit)>,
}

impl<'t> InPlacePlan<'t> {
    /// `places` are those of a [`Guard`]. Installed programs are not protected here, as they go
    /// on working; the folders that hold all of them are. What is chosen inside something else
    /// that is chosen is part of it.
    pub fn new(
        tree: &'t Tree,
        places: &[Place],
        way: Way,
        chosen: &[NodeId],
    ) -> Result<Self, UnknownPlace> {
        let places = without_programs(places);
        let guard = Guard::new(tree, &places)?;
        let mut plan = Self {
            tree,
            way,
            items: Vec::new(),
            refused: Vec::new(),
        };
        let mut judged = HashSet::new();
        let mut fit = Vec::new();
        for &node in chosen.iter().filter(|&&node| judged.insert(node)) {
            match unfit(&guard, node) {
                Some(why) => plan.refused.push((node, why)),
                None => fit.push(node),
            }
        }
        let all: HashSet<NodeId> = fit.iter().copied().collect();
        fit.retain(|&node| !is_inside(tree, node, &all));
        let mut seen = HashSet::new();
        let mut linked = LinkedSizes::new();
        let items = fit.into_iter();
        plan.items
            .extend(items.map(|node| item(tree, way, node, &mut seen, &mut linked)));
        Ok(plan)
    }

    /// Those that [`new`](Self::new) would not refuse.
    pub fn allowed(
        tree: &Tree,
        places: &[Place],
        nodes: &[NodeId],
    ) -> Result<Vec<NodeId>, UnknownPlace> {
        let places = without_programs(places);
        let guard = Guard::new(tree, &places)?;
        let nodes = nodes.iter().copied();
        Ok(nodes
            .filter(|&node| unfit(&guard, node).is_none())
            .collect())
    }

    pub fn tree(&self) -> &'t Tree {
        self.tree
    }

    pub fn way(&self) -> Way {
        self.way
    }

    pub fn items(&self) -> &[InPlaceItem] {
        &self.items
    }

    pub fn refused(&self) -> &[(NodeId, Unfit)] {
        &self.refused
    }

    /// What the disk needs at most for the files to grow back.
    pub fn growth(&self) -> u64 {
        let grown = self.items.iter();
        grown
            .map(|item| item.logical.saturating_sub(item.allocated))
            .fold(0, u64::saturating_add)
    }
}

/// An installed program goes on working when compressed.
fn without_programs(places: &[Place]) -> Vec<Place> {
    let places = places.iter().copied();
    places
        .filter(|place| place.kind != PlaceKind::Program)
        .collect()
}

fn unfit(guard: &Guard<'_>, node: NodeId) -> Option<Unfit> {
    match guard.verdict(node) {
        Verdict::Refused(why) => Some(Unfit::Guard(why)),
        Verdict::Warned(Warning::InSynced(at) | Warning::HoldsSynced(at)) => {
            Some(Unfit::Synced(at))
        }
        Verdict::Allowed => guard
            .tree()
            .flags(node)
            .contains(Flags::LINK)
            .then_some(Unfit::Link),
    }
}

fn is_inside(tree: &Tree, node: NodeId, chosen: &HashSet<NodeId>) -> bool {
    std::iter::successors(tree.parent(node), |&at| tree.parent(at)).any(|at| chosen.contains(&at))
}

fn item(
    tree: &Tree,
    way: Way,
    node: NodeId,
    seen: &mut HashSet<u64>,
    linked: &mut LinkedSizes,
) -> InPlaceItem {
    let mut item = InPlaceItem {
        node,
        files: Vec::new(),
        allocated: 0,
        logical: 0,
        left: LeftFiles::new(),
    };
    let mut to_visit = vec![node];
    while let Some(at) = to_visit.pop() {
        let flags = tree.flags(at);
        if flags.contains(Flags::LINK) || flags.contains(Flags::SYNTHETIC) {
            continue;
        }
        if flags.contains(Flags::DIRECTORY) {
            to_visit.extend(tree.children(at));
            continue;
        }
        if !seen.insert(tree.file_id(at)) {
            continue;
        }
        let logical = scanned(tree, at, linked).logical;
        let allocated = allocated(tree, at);
        let why = if flags.contains(Flags::CLOUD) {
            Some(Left::Cloud)
        } else if logical <= SMALL {
            Some(Left::Small)
        } else if is_driver(tree.name(at)) {
            Some(Left::Driver)
        } else {
            None
        };
        match (why, way) {
            (Some(why), Way::Compress) => *item.left.entry(why).or_default() += 1,
            (None, Way::Compress) => item.take(at, logical, allocated),
            // A driver too: another program can have compressed it.
            (None | Some(Left::Driver), Way::Decompress) if allocated < logical => {
                item.take(at, logical, allocated);
            }
            (_, Way::Decompress) => {}
        }
    }
    item
}

impl InPlaceItem {
    fn take(&mut self, file: NodeId, logical: u64, allocated: u64) {
        self.files.push(file);
        self.logical = self.logical.saturating_add(logical);
        self.allocated = self.allocated.saturating_add(allocated);
    }
}

/// Only one name of a file carries what it takes.
fn allocated(tree: &Tree, node: NodeId) -> u64 {
    if tree.flags(node).contains(Flags::EXTRA_NAME) {
        let names = tree.nodes_of(tree.file_id(node)).into_iter();
        names
            .map(|name| tree.own(name).allocated)
            .fold(0, u64::saturating_add)
    } else {
        tree.own(node).allocated
    }
}

fn is_driver(name: &[u8]) -> bool {
    let end = name.len().saturating_sub(4);
    name[end..].eq_ignore_ascii_case(b".sys")
}

/// What became of one item of the plan.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct Resized {
    /// What the files gone through took on the disk, and what they take now, both read from it.
    pub before: u64,
    pub after: u64,
    /// How many files were compressed, or brought back.
    pub files: u64,
    /// With what the plan had left out.
    pub left: LeftFiles,
    /// How many files the operation stopped before.
    pub not_reached: u64,
}

#[derive(Debug)]
pub enum InPlaceStop {
    Cancelled,
    /// The disk would have been left with less than [`ROOM_TO_LEAVE`].
    NoRoom,
    Ledger {
        error: io::Error,
        /// The end of the last item was not written.
        unrecorded: bool,
    },
}

#[derive(Debug)]
pub struct InPlaceOutcome {
    /// One for each item of the plan, in the same order.
    pub results: Vec<Resized>,
    pub stopped: Option<InPlaceStop>,
}

/// Goes through the files of the plan. Each is as it was or wholly done: cancelling `progress`
/// stops between two of them, and what was done stays. An error on one does not stop the others.
/// `progress` counts the files and their logical size.
pub fn run_in_place<P: InPlace>(
    plan: &InPlacePlan<'_>,
    platform: &P,
    ledger: &mut dyn Ledger,
    progress: &Progress,
) -> InPlaceOutcome {
    let items = plan.items();
    let total = items.iter().map(|item| item.logical);
    progress.set_bytes_total(total.fold(0, u64::saturating_add));
    let mut stopped = None;
    let mut results = Vec::with_capacity(items.len());
    let mut linked = LinkedSizes::new();
    for item in items {
        let mut done = Resized {
            left: item.left.clone(),
            not_reached: item.files.len() as u64,
            ..Resized::default()
        };
        if stopped.is_none() && progress.is_cancelled() {
            stopped = Some(InPlaceStop::Cancelled);
        }
        if stopped.is_none() && !item.files.is_empty() {
            let path = plan.tree.path(item.node);
            let intent = Intent {
                path: &path,
                action: plan.way.action(),
                size: item.logical,
            };
            match ledger.intend(&intent) {
                Ok(ticket) => {
                    stopped = go_through(plan, item, platform, progress, &mut linked, &mut done);
                    let ending = Ending::Resized {
                        before: done.before,
                        after: done.after,
                    };
                    if let Err(error) = ledger.settle(ticket, &ending) {
                        let unrecorded = true;
                        stopped = Some(InPlaceStop::Ledger { error, unrecorded });
                    }
                }
                Err(error) => {
                    let unrecorded = false;
                    stopped = Some(InPlaceStop::Ledger { error, unrecorded });
                }
            }
        }
        results.push(done);
    }
    InPlaceOutcome { results, stopped }
}

fn go_through<P: InPlace>(
    plan: &InPlacePlan<'_>,
    item: &InPlaceItem,
    platform: &P,
    progress: &Progress,
    linked: &mut LinkedSizes,
    done: &mut Resized,
) -> Option<InPlaceStop> {
    for &file in &item.files {
        if progress.is_cancelled() {
            return Some(InPlaceStop::Cancelled);
        }
        let logical = scanned(plan.tree, file, linked).logical;
        match one(plan, file, platform, linked, done) {
            Ok(None) => done.files += 1,
            Ok(Some(why)) => *done.left.entry(why).or_default() += 1,
            Err(stop) => return Some(stop),
        }
        done.not_reached -= 1;
        progress.add_items(1);
        progress.add_bytes(logical);
    }
    None
}

/// Why the file was left, if it was.
fn one<P: InPlace>(
    plan: &InPlacePlan<'_>,
    file: NodeId,
    platform: &P,
    linked: &mut LinkedSizes,
    done: &mut Resized,
) -> Result<Option<Left>, InPlaceStop> {
    let seen = scanned(plan.tree, file, linked);
    let checked = || {
        let held = platform.open(&plan.tree.path(file))?;
        let found = platform.state(&held)?;
        let same = difference(&seen, &found, |id| platform.lasting_id(id)).is_none();
        let before = platform.on_disk(&held)?;
        Ok((held, same, found.cloud, before))
    };
    let (held, same, cloud, before) = match checked() {
        Ok(checked) => checked,
        Err(failure) => return Ok(Some(left_by(&failure))),
    };
    if cloud {
        return Ok(Some(Left::Cloud));
    }
    if !same {
        return Ok(Some(Left::Changed));
    }
    let pressed = match plan.way {
        Way::Compress => platform.compress(&held),
        Way::Decompress => {
            let growth = seen.logical.saturating_sub(before);
            let room = platform.free_space();
            // Without an answer nothing says that there is room.
            if room.map_or(true, |room| room < growth.saturating_add(ROOM_TO_LEAVE)) {
                return Err(InPlaceStop::NoRoom);
            }
            platform.decompress(&held)
        }
    };
    // Also after an error, which does not tell whether anything changed.
    let after = platform.on_disk(&held).unwrap_or(before);
    done.before = done.before.saturating_add(before);
    done.after = done.after.saturating_add(after);
    Ok(match pressed {
        Ok(Pressed::Done) => None,
        Ok(Pressed::Already) => Some(Left::Already),
        Ok(Pressed::NotSmaller) => Some(Left::NotSmaller),
        Ok(Pressed::Special) => Some(Left::Special),
        Err(failure) => Some(left_by(&failure)),
    })
}

fn left_by(failure: &Failure) -> Left {
    match failure {
        Failure::Missing => Left::Missing,
        Failure::InUse => Left::InUse,
        Failure::Denied => Left::Denied,
        Failure::Other(_) => Left::Failed,
    }
}
