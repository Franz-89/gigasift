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
            Status::Skipped(why) => !matches!(why, Skip::Missing),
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
    /// `None` for an entry that no plan had.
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
    pub space: u64,
}

#[derive(Default)]
pub struct Report {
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
    pub freed: u64,
    pub dry_run: bool,
    stopped: Option<&'static str>,
    cancelled: bool,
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
    pub fn new(dry_run: bool) -> Self {
        Self {
            dry_run,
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

    pub fn plan(&mut self, plan: &Plan<'_>) -> Group {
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
        self.freed = self.freed.saturating_add(outcome.freed);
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
            self.settle(at, Fate::of_freeing(&done.status));
        }
        self.in_bin.insert(group.start, in_bin);
        self.freed = self.freed.saturating_add(freed);
        self.stop(stopped);
    }

    /// Takes over what the second review found: the figures and warnings of now, and what is left
    /// out of it.
    pub fn review(&mut self, group: &Group, plan: &FinalPlan<'_>) -> Last {
        let tree = plan.tree();
        let mut last = Last {
            space: plan.space(),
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
        let skipped = words::status_name(&Status::Skipped(Skip::Changed));
        for refused in plan.refused() {
            let at = self.at(group, &owned(&tree.path(refused.node)));
            let name = words::refused_name(refused.reason);
            let text = words::untouched(&words::refused(refused.reason));
            self.settle(at, Fate::left(skipped, name, text));
            self.items[at].left_out = true;
        }
        for lost in plan.lost() {
            let at = self.at(group, &lost.path);
            let text = words::untouched(words::loss(lost.why));
            self.settle(at, Fate::left(skipped, words::loss_name(lost.why), text));
            self.items[at].left_out = true;
        }
        last
    }

    /// What was set aside stays by the choice of the person.
    pub fn declined(&mut self, last: &Last) {
        let inside = last.included.iter().map(|&(at, _)| at);
        for at in last.items.iter().copied().chain(inside) {
            if let Some(fate) = &mut self.items[at].fate {
                fate.undone = false;
            }
        }
    }

    pub fn deleted<R>(&mut self, last: &Last, outcome: &Outcome<R>) {
        let results = &outcome.results;
        let of = |place: usize| Fate::of(&results[place].status, Context::Scan);
        for (place, &at) in last.items.iter().enumerate() {
            self.settle(at, of(place));
        }
        for &(at, place) in &last.included {
            self.settle(at, of(place));
        }
        self.freed = self.freed.saturating_add(outcome.freed);
        self.stop(outcome.stopped.as_ref());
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
                let fate = Fate::left("not_begun", name, words::untouched(text));
                self.settle(at, fate);
                self.items[at].left_out = aside;
            }
        }
    }

    /// The person stopped it all: what was still to be done is not reached.
    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.stopped = Some(words::stop_name(&Stop::Cancelled));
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
        self.stopped = Some("not_confirmed");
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

    /// Once all was done that was to be.
    pub fn exit(&self) -> Exit {
        let undone = |entry: &Entry| entry.fate.as_ref().is_some_and(|fate| fate.undone);
        let touched = self.items.iter().any(|entry| entry.touched);
        let undone = self.leaves_out() || self.items.iter().any(undone);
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
                        "freed": self.freed,
                    }),
                ),
                ("stopped", json!(self.stopped)),
            ],
        )
    }
}
