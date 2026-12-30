//! What a removal is about and what became of it, as it goes on.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::mem;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use unhoard_actions::{
    Action, FinalPlan, Freeing, Item, ItemWarning, Outcome, Plan, Skip, Status, Stop,
};
use unhoard_archive::ErrorKind;
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_win::act::Withheld;
use unhoard_win::locate::Refusal;

use super::scanned::Trouble;
use super::zip::{Expected, zip_of};
use crate::cli::Exit;
use crate::cli::args::Verb;
use crate::show::{envelope, joined, size, spelled};
use crate::words::{self, Beside, Context};

type Names = Vec<Vec<u8>>;

/// The items of one plan, by their place in [`Report::items`].
pub type Group = Range<usize>;

/// Where an item is now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Now {
    InBin,
    Deleted,
    /// Where it was, as the Bin did not take it.
    SetAside,
    /// Where it was, or as its text tells.
    Other,
}

#[derive(Clone, Debug)]
pub struct Fate {
    pub now: Now,
    outcome: &'static str,
    reason: Option<&'static str>,
    /// Why, if there is more to say than where it is.
    pub text: Option<String>,
    /// Not all that was asked for it was done.
    undone: bool,
    /// Something was done to it.
    touched: bool,
}

impl Fate {
    fn of(status: &Status, context: Context) -> Self {
        let now = match status {
            Status::InBin => Now::InBin,
            Status::Deleted => Now::Deleted,
            Status::SetAside(_) => Now::SetAside,
            Status::Partial { .. }
            | Status::Skipped(_)
            | Status::Failed(_)
            | Status::NotReached => Now::Other,
        };
        let undone = !matches!(now, Now::InBin | Now::Deleted);
        let touched = !undone || matches!(status, Status::Partial { .. });
        Self {
            now,
            outcome: words::status_name(status),
            reason: words::status_reason_name(status),
            text: undone.then(|| words::status(status, context, size)),
            undone,
            touched,
        }
    }

    /// Of an item of the Bin that was to be deleted for good. What was not acted on is still there.
    fn of_freeing(status: &Status) -> Self {
        let fate = Self::of(status, Context::Bin);
        let stays = match status {
            Status::Skipped(why) => !matches!(why, Skip::Missing | Skip::Replaced),
            Status::NotReached => true,
            _ => false,
        };
        if !stays {
            return fate;
        }
        Self {
            now: Now::InBin,
            outcome: words::status_name(&Status::InBin),
            reason: fate.reason.or(Some(fate.outcome)),
            ..fate
        }
    }

    fn left(outcome: &'static str, reason: &'static str, text: String) -> Self {
        Self {
            now: Now::Other,
            outcome,
            reason: Some(reason),
            text: Some(text),
            undone: true,
            touched: false,
        }
    }
}

pub struct Entry {
    pub path: String,
    /// What gave its outcome or the reason for it, or was to. `None` for an entry that no plan had.
    action: Option<Action>,
    pub size: u64,
    /// `None` for a link.
    pub files: Option<u64>,
    pub warnings: Vec<ItemWarning>,
    /// `None` until something was to be done.
    pub fate: Option<Fate>,
    /// Something was done to it, whatever came after.
    touched: bool,
    was_in_bin: bool,
    /// It cannot be deleted for good either, after the Bin did not take it.
    left_out: bool,
    /// The scan it came from knows every name of its files.
    sure: bool,
    pub zip: Option<Zip>,
}

/// The zip that an item gets before it goes.
pub struct Zip {
    /// Where it goes, or went.
    pub to: String,
    pub expected: Expected,
    /// The folder on the disk, with every name as it is.
    pub folder: PathBuf,
    /// What the folder holds.
    pub holds: u64,
    /// How large it is, once it was written.
    pub made: Option<u64>,
    /// What is to say of the zip where its folder is left beside it.
    pub beside: Option<Beside>,
}

/// What is to say of the zip of an item with this status; `None` if the folder is not there.
fn beside(status: &Status) -> Option<Beside> {
    let skip = match status {
        Status::Skipped(why) => why,
        Status::Failed(_) => return Some(Beside::MoveFailed),
        _ => return None,
    };
    Some(match skip {
        Skip::Missing | Skip::Replaced => return None,
        Skip::NoBin(_) => Beside::Checked,
        Skip::Cancelled => Beside::CheckedBeforeStop,
        Skip::Changed | Skip::Unexpected | Skip::ContentChanged => Beside::ChangedAfter,
        Skip::Refused(why) if was_cut_short(why.downcast_ref()) => Beside::Unfinished,
        Skip::Refused(_) => Beside::CheckFailed,
        _ => Beside::NotCheckedAgain,
    })
}

/// Whether Ctrl+C is why the check of a zip that stayed did not pass.
fn was_cut_short(why: Option<&Withheld>) -> bool {
    matches!(
        why,
        Some(Withheld::ArchiveStays { why, .. })
            if matches!(&**why, Withheld::Zip(error) if matches!(error.kind, ErrorKind::Cancelled))
    )
}

/// Something that nothing will be done to.
pub struct LeftOut {
    pub path: String,
    reason: &'static str,
    pub text: String,
}

/// Items that share space, by their place in [`Report::items`].
pub struct SharedSpace {
    pub size: u64,
    pub items: Vec<usize>,
}

/// What the second review of a group is about.
#[derive(Default)]
pub struct Last {
    /// For each item of its plan, the entry.
    pub items: Vec<usize>,
    /// Entries inside an item, with the place of that in `items`.
    included: Vec<(usize, usize)>,
    pub shared: Vec<SharedSpace>,
    pub space: u64,
    /// Whether the scan knows every name of the files.
    sure: bool,
}

impl Last {
    /// The entries inside an item, with that.
    pub fn inside(&self) -> impl Iterator<Item = (usize, usize)> {
        let held = self.included.iter();
        held.map(|&(at, place)| (at, self.items[place]))
    }

    /// All it is about.
    pub fn all(&self) -> impl Iterator<Item = usize> + Clone {
        let inside = self.included.iter().map(|&(at, _)| at);
        self.items.iter().copied().chain(inside)
    }

    pub fn is_at_most(&self) -> bool {
        !self.sure && self.space > 0
    }
}

#[derive(Default)]
pub struct Report {
    pub verb: Verb,
    /// As the object names it, where that is not as the verb does.
    pub command: Option<&'static str>,
    pub items: Vec<Entry>,
    /// By the group and the names of the path, the root first.
    places: HashMap<(usize, Names), usize>,
    /// The paths inside an item, with its place in `items`.
    pub included: Vec<(String, usize)>,
    pub shared: Vec<SharedSpace>,
    pub refused: Vec<LeftOut>,
    /// As they were typed.
    pub missing: Vec<String>,
    pub to_bin: u64,
    /// What each group has in the Bin, by its first item.
    in_bin: BTreeMap<usize, u64>,
    /// The items that could be moved to the Bin but not deleted from there.
    pub not_found_again: Vec<usize>,
    /// The groups of `in_bin` that cannot be found there again, by their first item, and so are
    /// not deleted from there.
    held_back: Vec<usize>,
    /// Something in it is no longer whole, or could not be looked at.
    pub in_bin_at_most: bool,
    pub freed: u64,
    /// A file of it can have a name that no scan saw, which keeps its space.
    pub freed_at_most: bool,
    pub dry_run: bool,
    permanently: bool,
    /// The volumes that have too little room for the zips, as told to a person.
    pub short_of_space: Vec<String>,
    stopped: Option<&'static str>,
    cancelled: bool,
    log_failed: bool,
    /// What went wrong with the log, not told yet.
    complaints: Vec<String>,
}

fn files(tree: &Tree, node: NodeId) -> Option<u64> {
    let flags = tree.flags(node);
    if flags.contains(Flags::LINK) {
        None
    } else if flags.contains(Flags::DIRECTORY) {
        Some(tree.totals(node).files)
    } else {
        Some(1)
    }
}

fn owned(path: &[&[u8]]) -> Names {
    path.iter().map(|name| name.to_vec()).collect()
}

fn path_of(tree: &Tree, node: NodeId) -> String {
    joined(tree.path(node))
}

impl Report {
    pub fn new(dry_run: bool, permanently: bool) -> Self {
        Self {
            dry_run,
            permanently,
            ..Self::default()
        }
    }

    pub fn not_located(&mut self, typed: &Path, error: &io::Error) {
        let path = spelled(typed);
        if words::locate_refusal(error) == Some(Refusal::Nothing) {
            self.missing.push(path);
        } else {
            self.refuse(path, words::unlocated_name(error), error.to_string());
        }
    }

    pub fn refuse(&mut self, path: String, reason: &'static str, text: String) {
        self.refused.push(LeftOut { path, reason, text });
    }

    /// `sure` is whether the scan knows every name of the files.
    pub fn plan(&mut self, plan: &Plan<'_>, sure: bool) -> Group {
        let tree = plan.tree();
        let first = self.items.len();
        for item in plan.items() {
            let place = (first, owned(&tree.path(item.node)));
            self.places.insert(place, self.items.len());
            self.items.push(Entry {
                path: path_of(tree, item.node),
                action: Some(item.action),
                size: item.space,
                files: files(tree, item.node),
                warnings: item.warnings.clone(),
                fate: None,
                touched: false,
                was_in_bin: false,
                left_out: false,
                zip: None,
                sure,
            });
        }
        let included = plan.included().iter();
        self.included
            .extend(included.map(|held| (path_of(tree, held.node), first + held.item)));
        let shared = plan.shared().iter();
        self.shared.extend(shared.map(|group| SharedSpace {
            size: group.allocated,
            items: group.items.iter().map(|item| first + item).collect(),
        }));
        for refused in plan.refused() {
            let path = path_of(tree, refused.node);
            let reason = words::refused_name(refused.reason);
            self.refuse(path, reason, words::refused(refused.reason));
        }
        // Not `plan.space()`, which has the zips taken off.
        let items = plan.items().iter().map(|item| item.space);
        let shared = plan.shared().iter().map(|group| group.allocated);
        let space = items.chain(shared).fold(0, u64::saturating_add);
        self.to_bin = self.to_bin.saturating_add(space);
        first..self.items.len()
    }

    /// Tells what zip each item of the group gets, from the sizes that were estimated.
    pub fn zips(
        &mut self,
        group: &Group,
        plan: &Plan<'_>,
        expected: &HashMap<NodeId, Expected>,
        folder: impl Fn(NodeId) -> PathBuf,
    ) {
        let tree = plan.tree();
        for (at, item) in group.clone().zip(plan.items()) {
            let Some(expected) = expected.get(&item.node) else {
                continue;
            };
            let entry = &mut self.items[at];
            entry.zip = Some(Zip {
                to: zip_of(&entry.path),
                expected: expected.clone(),
                folder: folder(item.node),
                holds: tree.totals(item.node).logical,
                made: None,
                beside: None,
            });
        }
    }

    /// The zips that are to be written.
    pub fn planned_zips(&self) -> impl Iterator<Item = &Zip> {
        self.items.iter().filter_map(|item| item.zip.as_ref())
    }

    pub fn short_of_space(&mut self, text: String) {
        self.short_of_space.push(text);
    }

    /// A zip that was written, whatever then became of its folder.
    pub fn made(&mut self, at: usize, size: u64) {
        let entry = &mut self.items[at];
        if let Some(wanted) = &mut entry.zip {
            wanted.made = Some(size);
            // Something was done, whether or not the folder went.
            entry.touched = true;
        }
    }

    /// The place of an item of the group, which is added if the group does not have it: nothing
    /// that was done may go untold.
    fn at(&mut self, group: &Group, path: &Names) -> usize {
        let next = self.items.len();
        let place = (group.start, path.clone());
        let at = *self.places.entry(place).or_insert(next);
        if at == next {
            self.items.push(Entry {
                path: joined(path.iter().map(Vec::as_slice)),
                action: None,
                size: 0,
                files: None,
                warnings: Vec::new(),
                fate: None,
                touched: false,
                was_in_bin: false,
                left_out: false,
                zip: None,
                sure: false,
            });
        }
        at
    }

    fn settle(&mut self, at: usize, fate: Fate) {
        let entry = &mut self.items[at];
        entry.touched |= fate.touched;
        entry.was_in_bin |= fate.now == Now::InBin;
        entry.fate = Some(fate);
    }

    pub fn moved<R>(&mut self, group: &Group, outcome: &Outcome<R>) {
        for (at, done) in group.clone().zip(&outcome.results) {
            self.settle(at, Fate::of(&done.status, Context::Scan));
            if let Some(zip) = &mut self.items[at].zip {
                zip.beside = beside(&done.status);
            }
        }
        self.in_bin.insert(group.start, outcome.in_bin);
        self.stop(outcome.stopped.as_ref());
    }

    /// `in_bin` is what the group still has in the Bin.
    pub fn freed(
        &mut self,
        group: &Group,
        results: &[Freeing],
        freed: u64,
        in_bin: u64,
        stopped: Option<&Stop>,
    ) {
        for done in results {
            let at = self.at(group, &done.path);
            let fate = Fate::of_freeing(&done.status);
            self.settle_freeing(at, fate);
            self.in_bin_at_most |= !matches!(
                done.status,
                Status::Deleted
                    | Status::NotReached
                    | Status::Skipped(Skip::Missing | Skip::Cancelled)
            );
        }
        self.in_bin.insert(group.start, in_bin);
        self.add_freed(freed, self.items[group.start].sure);
        self.stop(stopped);
    }

    /// Why something of an item stayed in the Bin after the rest had gone: its zip does not have
    /// it.
    pub fn lacking(&mut self, group: &Group, lacking: &[(Names, String)]) {
        for (path, why) in lacking {
            let at = self.at(group, path);
            if let Some(fate) = &mut self.items[at].fate {
                fate.text = Some(words::lacking(fate.text.as_deref(), why));
            }
        }
    }

    /// What became of an entry when it was to be deleted from the Bin.
    fn settle_freeing(&mut self, at: usize, fate: Fate) {
        self.items[at].action = Some(Action::DeleteFromBin);
        self.settle(at, fate);
    }

    fn add_freed(&mut self, bytes: u64, sure: bool) {
        self.freed = self.freed.saturating_add(bytes);
        self.freed_at_most |= !sure && bytes > 0;
    }

    /// Whether emptying what is in the Bin may free less than [`in_bin`](Self::in_bin).
    pub fn frees_at_most(&self) -> bool {
        let mut groups = self.in_bin.iter();
        groups.any(|(&first, &bytes)| {
            bytes > 0 && !self.items[first].sure && !self.held_back.contains(&first)
        })
    }

    /// Ctrl+C came before the deletion of what the group has in the Bin.
    pub fn not_freed(&mut self, group: &Group) {
        for at in group.clone() {
            if self.is_at(at, Now::InBin) {
                self.settle_freeing(at, Fate::of_freeing(&Status::NotReached));
            }
        }
    }

    /// Tells with the list that what the group moves cannot be deleted from the Bin after.
    pub fn not_to_be_found(&mut self, group: &Group) {
        self.not_found_again.extend(group.clone());
    }

    /// What the group has in the Bin stays there, though it was to be deleted: nothing of its
    /// disk can be found there again. Returns those items.
    pub fn keep_in_bin(&mut self, group: &Group) -> Vec<usize> {
        let kept: Vec<usize> = group
            .clone()
            .filter(|&at| self.is_at(at, Now::InBin))
            .collect();
        for &at in &kept {
            let entry = &mut self.items[at];
            entry.action = Some(Action::DeleteFromBin);
            if let Some(fate) = &mut entry.fate {
                fate.reason = Some(words::skip_name(&Skip::NoReceipt));
                fate.text = Some(words::NOT_FOUND_AGAIN.to_owned());
                fate.undone = true;
            }
        }
        if !kept.is_empty() {
            self.held_back.push(group.start);
        }
        kept
    }

    /// What is in the Bin and can be deleted from there.
    pub fn to_free(&self) -> u64 {
        let held = self.held_back.iter();
        let held = held.filter_map(|first| self.in_bin.get(first).copied());
        let held = held.fold(0, u64::saturating_add);
        self.in_bin().saturating_sub(held)
    }

    /// Nobody could be asked about what is in the Bin.
    pub fn not_offered(&mut self) {
        let fates = self.items.iter_mut().filter_map(|item| item.fate.as_mut());
        for fate in fates.filter(|fate| fate.now == Now::InBin) {
            fate.undone = true;
        }
    }

    /// Takes over what the second review found: the figures and warnings of now, and what is left
    /// out of it.
    pub fn review(&mut self, group: &Group, plan: &FinalPlan<'_>, sure: bool) -> Last {
        let tree = plan.tree();
        let mut last = Last {
            space: plan.space(),
            sure,
            ..Last::default()
        };
        for item in plan.items() {
            let at = self.at(group, &owned(&tree.path(item.node)));
            let Item {
                space, warnings, ..
            } = item;
            let entry = &mut self.items[at];
            entry.size = *space;
            entry.files = files(tree, item.node);
            entry.warnings.clone_from(warnings);
            last.items.push(at);
        }
        for held in plan.included() {
            let at = self.at(group, &owned(&tree.path(held.node)));
            last.included.push((at, held.item));
        }
        let shared = plan.shared().iter();
        let shared = shared.map(|group| SharedSpace {
            size: group.allocated,
            items: group.items.iter().map(|&item| last.items[item]).collect(),
        });
        last.shared = shared.collect();
        let skipped = words::status_name(&Status::Skipped(Skip::Changed));
        for refused in plan.refused() {
            let at = self.at(group, &owned(&tree.path(refused.node)));
            let name = words::refused_name(refused.reason);
            let text = words::untouched(&words::refused(refused.reason));
            self.leave_out(at, Fate::left(skipped, name, text));
        }
        for lost in plan.lost() {
            let at = self.at(group, &lost.path);
            let text = words::untouched(words::loss(lost.why));
            self.leave_out(at, Fate::left(skipped, words::loss_name(lost.why), text));
        }
        last
    }

    /// What was set aside and stays, as deleting it for good would take the last copy.
    pub fn keep_last_copy(&mut self, group: &Group, path: &[Vec<u8>]) {
        let at = self.at(group, &path.to_vec());
        let why = words::untouched(words::LAST_COPY_CHANGED);
        let skipped = words::status_name(&Status::Skipped(Skip::Changed));
        self.leave_out(at, Fate::left(skipped, words::LAST_COPY_NAME, why));
    }

    fn leave_out(&mut self, at: usize, fate: Fate) {
        self.settle_last(at, fate);
        self.items[at].left_out = true;
    }

    /// What became of an entry in the last stage.
    fn settle_last(&mut self, at: usize, fate: Fate) {
        self.items[at].action = Some(Action::DeleteForGood);
        self.settle(at, fate);
    }

    /// What was set aside stays by the choice of the person.
    pub fn declined(&mut self, last: &Last) {
        for at in last.all() {
            if let Some(fate) = &mut self.items[at].fate {
                fate.undone = false;
            }
        }
    }

    pub fn deleted<R>(&mut self, last: &Last, outcome: &Outcome<R>) {
        let results = &outcome.results;
        let of = |place: usize| Fate::of(&results[place].status, Context::Scan);
        for (place, &at) in last.items.iter().enumerate() {
            self.settle_last(at, of(place));
        }
        for &(at, place) in &last.included {
            self.settle_last(at, of(place));
        }
        self.add_freed(outcome.freed, last.sure);
        self.stop(outcome.stopped.as_ref());
    }

    /// Ctrl+C came before the deletion of all this.
    pub fn not_deleted(&mut self, last: &Last) {
        for at in last.all() {
            self.settle_last(at, Fate::of(&Status::NotReached, Context::Scan));
        }
    }

    /// Of an operation that did nothing at all: all that it was about stays as it was.
    pub fn not_begun(&mut self, group: &Group, error: &io::Error) {
        let name = words::not_begun_error_name(error);
        self.left_as_is(group, name, &words::not_begun_error(error));
    }

    /// What was set aside cannot be looked at again.
    pub fn not_reviewed(&mut self, group: &Group, why: &Trouble) {
        self.left_as_is(group, why.name(), &words::not_reviewed(&why.text()));
    }

    fn left_as_is(&mut self, group: &Group, name: &'static str, text: &str) {
        for at in group.clone() {
            let aside = self.is_at(at, Now::SetAside);
            if aside || self.items[at].fate.is_none() {
                let fate = Fate::left(words::NOT_BEGUN_NAME, name, words::untouched(text));
                match aside {
                    true => self.leave_out(at, fate),
                    false => self.settle(at, fate),
                }
            }
        }
    }

    /// The person stopped it all: what was still to be done is not reached.
    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.stopped = Some(words::CANCELLED_NAME);
    }

    /// Whether something that was to be done was not.
    pub fn has_undone(&self) -> bool {
        let mut fates = self.items.iter().map(|item| item.fate.as_ref());
        fates.any(|fate| fate.is_none_or(|fate| fate.undone))
    }

    /// Tells of the items that no operation was begun for.
    pub fn not_reached(&mut self) {
        for entry in self.items.iter_mut().filter(|entry| entry.fate.is_none()) {
            entry.fate = Some(Fate::of(&Status::NotReached, Context::Scan));
        }
    }

    fn stop(&mut self, stop: Option<&Stop>) {
        match stop {
            Some(Stop::Cancelled) => self.cancel(),
            Some(stop) => {
                self.log_failed = true;
                self.complaints.push(words::stop(stop));
                if !self.cancelled {
                    self.stopped = Some(words::stop_name(stop));
                }
            }
            None => {}
        }
    }

    pub fn take_complaints(&mut self) -> Vec<String> {
        mem::take(&mut self.complaints)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Nobody said yes.
    pub fn not_confirmed(&mut self) {
        self.stopped = Some(words::NOT_CONFIRMED_NAME);
    }

    pub fn list_not_shown(&mut self) {
        self.stopped = Some(words::LIST_NOT_SHOWN_NAME);
    }

    /// A list of a later question could not be shown. What stopped the run before stays told.
    pub fn not_shown(&mut self) {
        self.stopped.get_or_insert(words::LIST_NOT_SHOWN_NAME);
    }

    /// A question that had to be asked could not be.
    pub fn not_asked(&mut self) {
        self.stopped.get_or_insert(words::NOT_ASKED_NAME);
    }

    pub fn in_bin(&self) -> u64 {
        self.in_bin.values().copied().fold(0, u64::saturating_add)
    }

    pub fn is_at(&self, at: usize, now: Now) -> bool {
        let fate = self.items[at].fate.as_ref();
        fate.is_some_and(|fate| fate.now == now)
    }

    pub fn has(&self, now: Now) -> bool {
        (0..self.items.len()).any(|at| self.is_at(at, now))
    }

    pub fn was_in_bin(&self, at: usize) -> bool {
        self.items[at].was_in_bin
    }

    pub fn left_out_of_review(&self) -> Vec<usize> {
        let all = 0..self.items.len();
        all.filter(|&at| self.items[at].left_out).collect()
    }

    /// Whether something on the list has a warning, or the zips may not fit.
    pub fn is_warned(&self) -> bool {
        self.items.iter().any(|item| !item.warnings.is_empty()) || !self.short_of_space.is_empty()
    }

    /// Whether something that was named is not among the items.
    pub fn leaves_out(&self) -> bool {
        !self.refused.is_empty() || !self.missing.is_empty()
    }

    /// Once all was done that was to be. What the command ends with, in all:
    ///
    /// | Code | When |
    /// |---|---|
    /// | 0 | All done, also if Ctrl+C came during the last item, or if a later question was declined and the rest went well. A dry run of such a run. |
    /// | 1 | Nothing done: every item failed, was refused, set aside or is missing; `--yes` with something missing or refused; the list could not be shown; a dry run with nothing on its list. |
    /// | 2 | A wrong command: no path, a wildcard, an unknown option, `--yes` with `--permanently`, `--permanently` without a terminal. |
    /// | 3 | Some done and some not, or never asked about; or the log lacks some of it. A dry run with something on its list and something missing or refused. |
    /// | 4 | Not confirmed: another answer than `yes`, no terminal, `--yes` with a warning (a dry run too), all of it left where it is at the last question. Ctrl+C with anything left undone. |
    pub fn exit(&self) -> Exit {
        let undone = |entry: &Entry| entry.fate.as_ref().is_some_and(|fate| fate.undone);
        let touched = self.items.iter().any(|entry| entry.touched);
        let undone = self.leaves_out() || self.log_failed || self.items.iter().any(undone);
        match (touched, undone) {
            _ if self.cancelled => Exit::NotConfirmed,
            (true, false) => Exit::Done,
            (true, true) => Exit::Partly,
            (false, true) => Exit::Failed,
            // All of it was left where it is at the last question.
            (false, false) => Exit::NotConfirmed,
        }
    }

    /// The object of a run that ends with `exit`.
    pub fn json(&self, exit: Exit) -> Value {
        // Nothing but a lack of consent ends a run so without having stopped it on the way.
        let unconfirmed = (exit == Exit::NotConfirmed).then_some(words::NOT_CONFIRMED_NAME);
        let zips = self.verb == Verb::Zip;
        let path = |&at: &usize| json!(self.items[at].path);
        let items = self.items.iter().map(|entry| {
            let warnings = entry.warnings.iter();
            let warnings: Vec<_> = warnings.map(|&w| words::item_warning_name(w)).collect();
            let fate = entry.fate.as_ref();
            let mut object = json!({
                "path": entry.path,
                "action": entry.action.map(words::action_name),
                "size": entry.size,
                "files": entry.files,
                "warnings": warnings,
                "outcome": fate.map(|fate| fate.outcome),
                "reason": fate.and_then(|fate| fate.reason),
                "detail": fate.and_then(|fate| fate.text.as_ref()),
            });
            if zips {
                let zip = entry.zip.as_ref();
                let made = zip.and_then(|zip| zip.made.as_ref());
                object["zip_to"] = json!(zip.map(|zip| &zip.to));
                object["expected_size"] = json!(zip.and_then(|zip| zip.expected.as_ref().ok()));
                object["archive"] = json!(made.and(zip).map(|zip| &zip.to));
                object["archive_size"] = json!(made);
            }
            object
        });
        let included = self.included.iter();
        let included = included.map(|(held, at)| json!({ "path": held, "inside": path(at) }));
        let shared = self.shared.iter().map(|group| {
            let items: Vec<_> = group.items.iter().map(path).collect();
            json!({ "size": group.size, "items": items })
        });
        let refused = self.refused.iter();
        let refused = refused
            .map(|left| json!({ "path": left.path, "reason": left.reason, "detail": left.text }));
        let mut object = envelope(
            self.command.unwrap_or(self.verb.name()),
            [
                ("dry_run", json!(self.dry_run)),
                ("permanently", json!(self.permanently)),
                ("items", items.collect()),
                ("included", included.collect()),
                ("shared", shared.collect()),
                ("refused", refused.collect()),
                ("missing", json!(self.missing)),
                (
                    "sums",
                    json!({
                        "to_bin": self.to_bin,
                        "in_bin": self.in_bin(),
                        "in_bin_at_most": self.in_bin_at_most,
                        "freed": self.freed,
                        "freed_at_most": self.freed_at_most,
                    }),
                ),
                ("stopped", json!(self.stopped.or(unconfirmed))),
            ],
        );
        if zips {
            object["short_of_space"] = json!(self.short_of_space);
        }
        object
    }
}
