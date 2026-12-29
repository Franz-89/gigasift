//! What a removal is about and what became of it, as it goes on.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::mem;
use std::ops::Range;
use std::path::Path;

use serde_json::{Value, json};
use unhoard_actions::{
    Action, FinalPlan, Freeing, Item, ItemWarning, Outcome, Plan, Skip, Status, Stop,
};
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_win::locate::Refusal;

use super::scanned::Trouble;
use crate::cli::Exit;
use crate::show::{envelope, joined, size};
use crate::words::{self, Context};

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
    /// As the object names it.
    pub command: &'static str,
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
    /// Something in it is no longer whole, or could not be looked at.
    pub in_bin_at_most: bool,
    pub freed: u64,
    /// A file of it can have a name that no scan saw, which keeps its space.
    pub freed_at_most: bool,
    pub dry_run: bool,
    permanently: bool,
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
            command: "delete",
            dry_run,
            permanently,
            ..Self::default()
        }
    }

    pub fn not_located(&mut self, typed: &Path, error: &io::Error) {
        let path = typed.to_string_lossy().into_owned();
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
        self.to_bin = self.to_bin.saturating_add(plan.space());
        first..self.items.len()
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
        groups.any(|(&first, &bytes)| bytes > 0 && !self.items[first].sure)
    }

    /// Ctrl+C came before the deletion of what the group has in the Bin.
    pub fn not_freed(&mut self, group: &Group) {
        for at in group.clone() {
            if self.is_at(at, Now::InBin) {
                self.settle_freeing(at, Fate::of_freeing(&Status::NotReached));
            }
        }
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

    /// Whether something that was named is not among the items.
    pub fn leaves_out(&self) -> bool {
        !self.refused.is_empty() || !self.missing.is_empty()
    }

    /// Once all was done that was to be. What the command ends with, in all:
    ///
    /// | Code | When |
    /// |---|---|
    /// | 0 | All done, also if Ctrl+C came during the last item, or if a later question was declined and the rest went well. A dry run with nothing missing or refused. |
    /// | 1 | Nothing done: every item failed, was refused, set aside or is missing; `--yes` with something missing or refused; the list could not be shown. |
    /// | 2 | A wrong command: no path, a wildcard, an unknown option, `--yes` with `--permanently`, `--permanently` without a terminal. |
    /// | 3 | Some done and some not, or never asked about; or the log lacks some of it. A dry run with something missing or refused. |
    /// | 4 | Not confirmed: another answer than `yes`, no terminal, `--yes` with a warning, all of it left where it is at the last question. Ctrl+C with anything left undone. |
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

    pub fn json(&self, command: &str) -> Value {
        let path = |&at: &usize| json!(self.items[at].path);
        let items = self.items.iter().map(|entry| {
            let warnings = entry.warnings.iter();
            let warnings: Vec<_> = warnings.map(|&w| words::item_warning_name(w)).collect();
            let fate = entry.fate.as_ref();
            json!({
                "path": entry.path,
                "action": entry.action.map(words::action_name),
                "size": entry.size,
                "files": entry.files,
                "warnings": warnings,
                "outcome": fate.map(|fate| fate.outcome),
                "reason": fate.and_then(|fate| fate.reason),
                "detail": fate.and_then(|fate| fate.text.as_ref()),
            })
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
        envelope(
            command,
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
                ("stopped", json!(self.stopped)),
            ],
        )
    }
}
