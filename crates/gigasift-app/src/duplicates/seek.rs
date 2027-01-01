//! The search for duplicates, and what the window shows of it.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::{Group, KeepReason, Kind, Report};

use super::{CopyFile, Taken, above, ordered, shown};
use crate::Viewport;
use crate::display::display_name;
use crate::host::{Host, HostError, OpenedScan};
use crate::removal::has_all_names;
use crate::selection::{CheckState, Selection};
use crate::session::Problem;
use crate::settings::{Limits, Settings};
use crate::text::Locale;

/// How often a running search tells how far it is.
const STEP: Duration = Duration::from_millis(100);

/// Goes to the thread that looks for duplicates, away from the [`Host`].
pub trait Finder: Send {
    /// Looks in the folder `within`, or else in all that was scanned, and keeps to `limits`.
    /// Counts in `progress`, and stops when that is cancelled.
    fn find(
        &self,
        scan: &OpenedScan,
        within: Option<NodeId>,
        limits: &Limits,
        progress: &Progress,
    ) -> Result<Sought, HostError>;
}

/// What a search came to.
#[derive(Debug, Default)]
pub struct Sought {
    /// `None` if it was stopped.
    pub report: Option<Report>,
    /// Whether the next search goes on from what this one read.
    pub kept: bool,
    pub notes: SearchNotes,
}

/// What is to be told of where a search looked.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SearchNotes {
    /// The files of the system and of programs are left alone, and the folder holds only those.
    pub nothing_searched: bool,
    /// Programs keep their data in this folder, so a copy in it may be needed.
    pub data_of_programs: bool,
    /// The copies that tools make inside projects were left out.
    pub internals_left_out: bool,
    /// What was read could not be kept for the next search.
    pub not_kept: bool,
    /// Something in what was scanned was left out because the user ignores it. With
    /// `nothing_searched`, that was the whole folder. Hosts need not tell.
    pub ignored: bool,
}

pub(crate) struct NoFinder;

impl Finder for NoFinder {
    fn find(
        &self,
        _: &OpenedScan,
        _: Option<NodeId>,
        _: &Limits,
        _: &Progress,
    ) -> Result<Sought, HostError> {
        Err(HostError::Unsupported("no duplicates".into()))
    }
}

/// One search. Unique in this process.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DuplicatesId(pub(crate) u64);

impl DuplicatesId {
    pub fn serial(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FindStep {
    pub files: u64,
    pub bytes: u64,
    /// An upper bound, that can grow. Zero while sizes and folders are being compared.
    pub of: u64,
}

/// How the duplicates of the live scan stand.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Duplicates {
    /// Not asked for since the scan was read.
    #[default]
    None,
    Seeking(FindStep),
    /// `kept` is known once the search has let go of the scan.
    Stopped {
        kept: bool,
    },
    Failed(Problem),
    Found(DuplicatesPage),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DuplicatesSummary {
    pub groups: u64,
    pub recoverable: u64,
    /// The files that could not be read.
    pub unread: u64,
    /// A name of a file may be out of sight, so less may be recovered.
    pub at_most: bool,
    pub notes: SearchNotes,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DuplicatesPage {
    pub id: DuplicatesId,
    pub summary: DuplicatesSummary,
    pub first: u64,
    pub total: u64,
    pub rows: Vec<DuplicateRow>,
    /// The group of the first row, if it is scrolled out of sight.
    pub above: Option<DuplicateRow>,
}

/// Why a copy cannot be checked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Blocked {
    /// All the others are checked, and one has to stay.
    LastCopy,
    /// One operation cannot take from a folder and also from what lies in it, and a copy was
    /// chosen in another group that holds or lies in one of these.
    OtherGroup,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DuplicateRow {
    Group {
        index: u32,
        kind: Kind,
        /// That of the copy proposed to stay.
        name: String,
        copies: u64,
        /// The length of each copy.
        each: u64,
        recoverable: u64,
        open: bool,
        /// [`CheckState::Checked`] once a single copy is left to stay.
        check: CheckState,
        blocked: Option<Blocked>,
    },
    Copy {
        /// The [`DuplicateRow::Group::index`] it belongs to.
        group: u32,
        copy: u32,
        kind: Kind,
        path: String,
        /// The local date, or nothing if it is not known. Of a folder, that of the newest file in
        /// it.
        modified: String,
        bytes: u64,
        /// Why this is the copy proposed to stay.
        keep: Option<KeepReason>,
        check: CheckState,
        blocked: Option<Blocked>,
    },
}

pub(crate) struct Found {
    /// Its groups by what they give back. Whatever acts on them goes by the plan, not by this.
    report: Report,
    summary: DuplicatesSummary,
    /// The copies of each group that was opened, the one proposed to stay first.
    copies: Vec<Option<Vec<(NodeId, String)>>>,
    open: Vec<bool>,
    rows: Vec<Place>,
    /// The groups in which a copy was chosen here. Those of which none is checked any more do
    /// not count.
    chosen: BTreeSet<usize>,
}

/// What the rows are written from.
pub(crate) struct Shown<'a> {
    pub tree: &'a Tree,
    /// Writes the local date of a time in Unix seconds, or nothing if it is not known.
    pub date: &'a dyn Fn(i64) -> String,
    pub selection: Option<&'a Selection>,
    pub locale: Locale,
}

#[derive(Clone, Copy)]
enum Place {
    Group(usize),
    Copy(usize, usize),
}

impl Found {
    pub(super) fn new(mut report: Report, notes: SearchNotes, at_most: bool) -> Self {
        report.groups = shown(&report, usize::MAX).into_iter().cloned().collect();
        let groups = report.groups.len();
        let mut found = Self {
            summary: DuplicatesSummary {
                groups: groups as u64,
                recoverable: report.recoverable,
                unread: report.unread.len() as u64,
                at_most,
                notes,
            },
            copies: vec![None; groups],
            open: vec![false; groups],
            rows: Vec::new(),
            chosen: BTreeSet::new(),
            report,
        };
        found.place_rows();
        found
    }

    fn place_rows(&mut self) {
        self.rows.clear();
        for (index, group) in self.report.groups.iter().enumerate() {
            self.rows.push(Place::Group(index));
            if self.open[index] {
                let copies = 0..group.members.len();
                self.rows
                    .extend(copies.map(|copy| Place::Copy(index, copy)));
            }
        }
    }

    pub fn set_open(&mut self, tree: &Tree, host: &dyn Host, index: u32, open: bool) {
        let index = index as usize;
        let Some(is_open) = self.open.get_mut(index) else {
            return;
        };
        if std::mem::replace(is_open, open) == open {
            return;
        }
        self.copies[index].get_or_insert_with(|| {
            ordered(&self.report.groups[index], |node| {
                let path: Vec<_> = tree.path(node).into_iter().map(<[u8]>::to_vec).collect();
                host.display_path(&path)
            })
        });
        self.place_rows();
    }

    /// One copy of a group of files. Until the group is opened only the first is known.
    pub fn file(&self, tree: &Tree, index: u32, copy: u32) -> Option<CopyFile> {
        let group = self.report.groups.get(index as usize)?;
        let node = match &self.copies[index as usize] {
            Some(copies) => copies.get(copy as usize)?.0,
            None if copy == 0 => group.keep,
            None => return None,
        };
        let totals = tree.totals(node);
        (group.kind == Kind::Files).then(|| CopyFile {
            parts: tree.path(node).into_iter().map(<[u8]>::to_vec).collect(),
            size: totals.logical,
            modified: totals.newest,
        })
    }

    /// The groups of which a copy is to go, for whoever acts to compare the one that stays.
    pub fn kept<'a>(
        &'a self,
        tree: &'a Tree,
        selection: &'a Selection,
    ) -> impl Iterator<Item = &'a Group> {
        let groups = self.chosen.iter().map(|&index| &self.report.groups[index]);
        groups.filter(|group| held(tree, selection, group) > 0)
    }

    fn taken(&self, tree: &Tree, selection: &Selection) -> Taken {
        let mut taken = Taken::default();
        for group in self.kept(tree, selection) {
            taken.take(tree, group);
        }
        taken
    }

    /// Whether another group keeps this one from being chosen from.
    fn overlaps(&self, tree: &Tree, selection: &Selection, taken: &Taken, index: usize) -> bool {
        let group = &self.report.groups[index];
        let is_chosen = self.chosen.contains(&index) && held(tree, selection, group) > 0;
        !is_chosen && taken.overlaps(tree, group)
    }

    /// Checks or unchecks one copy, but never the last. Fails with the checked folder around it.
    pub fn toggle(
        &mut self,
        tree: &Tree,
        selection: &mut Selection,
        index: u32,
        copy: u32,
    ) -> Result<(), NodeId> {
        let index = index as usize;
        let copies = self.copies.get(index).and_then(Option::as_ref);
        let Some(&(node, _)) = copies.and_then(|copies| copies.get(copy as usize)) else {
            return Ok(());
        };
        let taken = self.taken(tree, selection);
        if self.overlaps(tree, selection, &taken, index) {
            return Ok(());
        }
        let group = &self.report.groups[index];
        if !selection.holds(tree, node) {
            if held(tree, selection, group) + 1 >= group.members.len() {
                return Ok(());
            }
            self.chosen.insert(index);
        }
        selection.toggle(tree, node)
    }

    /// Checks all the copies but the one proposed to stay, or none if `clear`. Without it, none if
    /// a single one is left.
    /// Fails with the checked folder around one that should not be checked.
    pub fn toggle_others(
        &mut self,
        tree: &Tree,
        selection: &mut Selection,
        index: u32,
        clear: Option<bool>,
    ) -> Result<(), NodeId> {
        let index = index as usize;
        let Some(group) = self.report.groups.get(index) else {
            return Ok(());
        };
        let taken = self.taken(tree, selection);
        if self.overlaps(tree, selection, &taken, index) {
            return Ok(());
        }
        let single_left = || held(tree, selection, group) + 1 >= group.members.len();
        if clear.unwrap_or_else(single_left) {
            return selection.remove_all(tree, &group.members);
        }
        selection.remove_all(tree, &[group.keep])?;
        let others = group.members.iter().copied();
        let others: Vec<NodeId> = others.filter(|&node| node != group.keep).collect();
        selection.add_all(tree, &others);
        self.chosen.insert(index);
        Ok(())
    }

    pub fn page(&self, id: DuplicatesId, shown: &Shown<'_>, viewport: Viewport) -> DuplicatesPage {
        let total = self.rows.len() as u64;
        let count = Viewport {
            first: 0,
            ..viewport
        }
        .count(total);
        let first = viewport.first.min(total - count as u64);
        let rows = self.rows[first as usize..][..count].iter();
        let taken = shown
            .selection
            .map(|selection| self.taken(shown.tree, selection))
            .unwrap_or_default();
        DuplicatesPage {
            id,
            summary: self.summary,
            first,
            total,
            rows: rows
                .filter_map(|&place| self.row(shown, &taken, place))
                .collect(),
            above: match self.rows.get(first as usize) {
                Some(&Place::Copy(group, _)) => self.row(shown, &taken, Place::Group(group)),
                _ => None,
            },
        }
    }

    fn row(&self, shown: &Shown<'_>, taken: &Taken, place: Place) -> Option<DuplicateRow> {
        let &Shown {
            tree,
            date,
            selection,
            locale,
        } = shown;
        let blocked = |index| {
            selection
                .is_some_and(|selection| self.overlaps(tree, selection, taken, index))
                .then_some(Blocked::OtherGroup)
        };
        match place {
            Place::Group(index) => {
                let group = &self.report.groups[index];
                Some(DuplicateRow::Group {
                    index: index as u32,
                    kind: group.kind,
                    name: display_name(tree.name(group.keep)),
                    copies: group.members.len() as u64,
                    each: tree.totals(group.keep).logical,
                    recoverable: group.recoverable,
                    open: self.open[index],
                    check: selection.map_or(CheckState::Unavailable, |selection| {
                        match held(tree, selection, group) {
                            held if held + 1 >= group.members.len() => CheckState::Checked,
                            _ => selection.check_all(tree, &group.members),
                        }
                    }),
                    blocked: blocked(index),
                })
            }
            Place::Copy(index, copy) => {
                let group = &self.report.groups[index];
                // Made when the group was opened.
                let (node, path) = self.copies[index].as_ref()?.get(copy)?;
                Some(DuplicateRow::Copy {
                    group: index as u32,
                    copy: copy as u32,
                    kind: group.kind,
                    path: path.clone(),
                    modified: date(tree.totals(*node).newest),
                    bytes: tree.totals(*node).allocated,
                    keep: (*node == group.keep).then_some(group.reason),
                    check: selection.map_or(CheckState::Unavailable, |selection| {
                        selection.check_node(tree, *node, locale)
                    }),
                    blocked: blocked(index).or_else(|| {
                        let selection = selection?;
                        let last = !selection.holds(tree, *node)
                            && held(tree, selection, group) + 1 >= group.members.len();
                        last.then_some(Blocked::LastCopy)
                    }),
                })
            }
        }
    }
}

/// How many copies of a group the selection takes.
fn held(tree: &Tree, selection: &Selection, group: &Group) -> usize {
    let members = group.members.iter();
    members.filter(|&&node| selection.holds(tree, node)).count()
}

pub(crate) enum Seen {
    Step(FindStep),
    End(Result<End, HostError>),
}

pub(crate) enum End {
    Found(Box<Found>),
    Stopped { kept: bool },
}

/// Runs on a thread of its own. The scan is let go before the end is told.
pub(crate) fn run(
    finder: &dyn Finder,
    scan: Arc<OpenedScan>,
    within: Option<NodeId>,
    settings: &Settings,
    progress: &Progress,
    seen: &Sender<Seen>,
    wake: impl Fn() + Sync,
) {
    let end = thread::scope(|scope| {
        // Dropped at the end of the search, which ends what watches it.
        let (searching, ended) = mpsc::channel::<()>();
        let (seen, wake) = (seen.clone(), &wake);
        scope.spawn(move || {
            let mut last = FindStep::default();
            while ended.recv_timeout(STEP) == Err(RecvTimeoutError::Timeout) {
                let step = FindStep {
                    files: progress.items(),
                    bytes: progress.bytes_done(),
                    of: progress.bytes_total(),
                };
                if step != last && seen.send(Seen::Step(step)).is_ok() {
                    last = step;
                    wake();
                }
            }
        });
        let end = catch_unwind(AssertUnwindSafe(|| {
            find(finder, &scan, within, settings, progress)
        }))
        .unwrap_or_else(|_| Err(HostError::ReadFailed("the search failed".into())));
        drop(searching);
        end
    });
    let at_most = !scan.outcome.as_ref().is_some_and(has_all_names);
    drop(scan);
    let end = end.map(|sought| match sought.report {
        Some(report) => End::Found(Box::new(Found::new(report, sought.notes, at_most))),
        None => End::Stopped { kept: sought.kept },
    });
    let _ = seen.send(Seen::End(end));
    wake();
}

fn find(
    finder: &dyn Finder,
    scan: &OpenedScan,
    within: Option<NodeId>,
    settings: &Settings,
    progress: &Progress,
) -> Result<Sought, HostError> {
    let no_tree = || HostError::Unsupported("no tree".into());
    let tree = &scan.outcome.as_ref().ok_or_else(no_tree)?.tree;
    let limits = settings.limits(tree);
    let start = within.unwrap_or(tree.root());
    if above(tree, start).any(|node| limits.ignored.contains(&node)) {
        return Ok(Sought {
            report: Some(Report::default()),
            notes: SearchNotes {
                nothing_searched: true,
                ignored: true,
                ..SearchNotes::default()
            },
            ..Sought::default()
        });
    }
    let mut sought = finder.find(scan, within, &limits, progress)?;
    let inside = |&node: &NodeId| above(tree, node).any(|node| node == start);
    let searched = !sought.notes.nothing_searched;
    sought.notes.ignored = searched && limits.ignored.iter().any(inside);
    Ok(sought)
}

/// Whether `node` is a folder that can be searched by itself.
pub(crate) fn is_folder(tree: &Tree, node: NodeId) -> bool {
    let flags = tree.flags(node);
    flags.contains(Flags::DIRECTORY) && !flags.contains(Flags::LINK)
}
