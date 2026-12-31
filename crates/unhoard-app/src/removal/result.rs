use unhoard_actions::{Outcome, Skip, Status};

use super::{Path, Released};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RemovalLocation {
    InBin,
    Deleted,
    SetAside,
    Other,
}

pub struct ItemFate {
    pub location: RemovalLocation,
    pub undone: bool,
    pub touched: bool,
}

impl ItemFate {
    pub fn of(status: &Status) -> Self {
        use RemovalLocation::{Deleted, InBin, Other, SetAside};

        let location = match status {
            Status::InBin => InBin,
            Status::Deleted => Deleted,
            Status::SetAside(_) => SetAside,
            _ => Other,
        };
        let undone = !matches!(location, InBin | Deleted);
        let touched = !undone || matches!(status, Status::Partial { .. });
        Self {
            location,
            undone,
            touched,
        }
    }

    pub fn from_bin(status: &Status) -> Self {
        let mut fate = Self::of(status);
        match status {
            Status::Skipped(Skip::Missing | Skip::Replaced) => {}
            Status::Skipped(_) | Status::NotReached => fate.location = RemovalLocation::InBin,
            _ => {}
        }
        fate
    }
}

/// Matches an executor result to its reviewed row, including rows never started.
pub fn item_status<R>(outcome: &Outcome<R>, item: usize) -> &Status {
    outcome
        .results
        .get(item)
        .map_or(&Status::NotReached, |done| &done.status)
}

/// Space accounting for one reviewed plan across its confirmed actions.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RemovalResult {
    pub in_bin: u64,
    pub freed: u64,
    pub written: u64,
    pub in_bin_at_most: bool,
    pub freed_at_most: bool,
    pub completed: u64,
    pub undone: u64,
    pub cancelled: bool,
    pub journal_failed: bool,
    /// Paths the executor flagged for a fresh scan, including any remaining temporary zip.
    pub rescan: Vec<Path>,
}

impl RemovalResult {
    pub fn accumulate(&mut self, other: &Self) {
        self.in_bin = self.in_bin.saturating_add(other.in_bin);
        self.freed = self.freed.saturating_add(other.freed);
        self.written = self.written.saturating_add(other.written);
        self.in_bin_at_most |= other.in_bin_at_most;
        self.freed_at_most |= other.freed_at_most;
        self.completed = self.completed.saturating_add(other.completed);
        self.undone = self.undone.saturating_add(other.undone);
        self.cancelled |= other.cancelled;
        self.journal_failed |= other.journal_failed;
        self.rescan.extend(other.rescan.iter().cloned());
    }

    pub fn moved<R>(&mut self, outcome: &Outcome<R>) {
        self.in_bin = outcome.in_bin;
        self.written = outcome.written;
    }

    /// `remaining` comes from the operation returned in `released.left`.
    pub fn released<O>(&mut self, released: &Released<O>, remaining: u64, all_names: bool) {
        self.in_bin = remaining;
        self.in_bin_at_most |= released.results.iter().any(|done| {
            !matches!(
                done.status,
                Status::Deleted
                    | Status::NotReached
                    | Status::Skipped(Skip::Missing | Skip::Cancelled)
            )
        });
        self.add_freed(released.freed, all_names);
    }

    pub fn deleted<R>(&mut self, outcome: &Outcome<R>, all_names: bool) {
        self.add_freed(outcome.freed, all_names);
    }

    fn add_freed(&mut self, bytes: u64, all_names: bool) {
        self.freed = self.freed.saturating_add(bytes);
        self.freed_at_most |= !all_names && bytes > 0;
    }
}
