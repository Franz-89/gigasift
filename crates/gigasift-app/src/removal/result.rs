use std::collections::HashSet;
use std::io;
use std::path::PathBuf;

use gigasift_actions::{Outcome, Skip, Status, Stop};

use super::{Path, Released, RemovalEngine, ReviewId, ReviewRefusal};
use crate::Viewport;
use crate::text::{self, Locale, ReviewRowText};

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
            Status::Partial { .. }
            | Status::Skipped(_)
            | Status::Failed(_)
            | Status::NotReached => Other,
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
            Status::InBin
            | Status::Deleted
            | Status::SetAside(_)
            | Status::Partial { .. }
            | Status::Failed(_) => {}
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
    pub executed: bool,
    pub rows: Vec<ResultItem>,
    pub journal: Option<ResultMessage>,
    pub failure: Option<ResultMessage>,
    /// Items of the last operation that can now be deleted from the Bin.
    pub can_free: u64,
    /// Items that the Bin did not take and that can be reviewed again.
    pub can_delete: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResultMessage {
    pub(crate) it: String,
    pub(crate) en: String,
}

impl ResultMessage {
    pub fn new(render: impl Fn(Locale) -> String) -> Self {
        Self {
            it: render(Locale::It),
            en: render(Locale::En),
        }
    }

    pub(crate) fn get(&self, locale: Locale) -> &str {
        match locale {
            Locale::It => &self.it,
            Locale::En => &self.en,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResultItem {
    pub path: Path,
    pub archive: Option<PathBuf>,
    pub temporary: Option<Path>,
    pub(crate) action: (&'static str, &'static str),
    pub(crate) reason: ResultMessage,
    pub(crate) undone: bool,
    pub(crate) touched: bool,
    failed: bool,
    set_aside: bool,
    /// The item that this one went with.
    pub(crate) within: Option<Path>,
}

impl ResultItem {
    pub fn status(path: Path, status: &Status) -> Self {
        Self::with_status(path, status, |_, _| None)
    }

    pub(crate) fn with_status(
        path: Path,
        status: &Status,
        explain: impl Fn(Locale, &(dyn std::error::Error + 'static)) -> Option<String>,
    ) -> Self {
        let ItemFate {
            location,
            undone,
            touched,
        } = ItemFate::of(status);
        Self {
            path,
            archive: None,
            temporary: None,
            action: text::result_fate(location, status),
            reason: ResultMessage::new(|locale| text::result_reason(locale, status, &explain)),
            undone,
            touched,
            failed: matches!(status, Status::Failed(_)),
            set_aside: matches!(status, Status::SetAside(_)),
            within: None,
        }
    }

    /// Tells what a later permanent action did to an item that was moved or set aside.
    pub fn follow(
        &mut self,
        action: (&'static str, &'static str),
        fate: ItemFate,
        status: &Status,
        explain: impl Fn(Locale, &(dyn std::error::Error + 'static)) -> Option<String>,
    ) {
        self.action = action;
        self.reason = ResultMessage::new(|locale| text::result_reason(locale, status, &explain));
        self.undone = fate.undone;
        self.touched |= fate.touched;
        self.failed = matches!(status, Status::Failed(_));
        self.set_aside &= fate.undone;
    }

    pub(super) fn add_reason(&mut self, words: (&'static str, &'static str)) {
        self.reason = ResultMessage {
            it: format!("{} {}", self.reason.it, words.0),
            en: format!("{} {}", self.reason.en, words.1),
        };
    }

    pub fn refused(path: Path, reason: &ReviewRefusal) -> Self {
        Self {
            path,
            archive: None,
            temporary: None,
            action: text::RESULT_NOT_MOVED,
            reason: ResultMessage::new(|locale| text::review_refusal(locale, reason)),
            undone: true,
            touched: false,
            failed: false,
            set_aside: false,
            within: None,
        }
    }

    pub fn included(path: Path, parent: &Self) -> Self {
        let mut row = parent.clone();
        row.path = path;
        row.within = Some(parent.path.clone());
        row.archive = None;
        row.temporary = None;
        row.reason = ResultMessage::new(|locale| {
            text::result_included(locale, &parent.path, parent.reason.get(locale))
        });
        row
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResultTitle {
    Done,
    Partial,
    Cancelled,
    Nothing,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResultSummary {
    pub title: ResultTitle,
    pub in_bin: u64,
    pub in_bin_at_most: bool,
    pub freed: u64,
    pub freed_at_most: bool,
    pub written: u64,
    pub journal: Option<String>,
    pub failure: Option<String>,
    pub temporary: bool,
    pub can_free: u64,
    pub can_delete: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResultPage {
    pub id: ReviewId,
    pub first: u64,
    pub total: u64,
    pub rows: Vec<ReviewRowText>,
    pub summary: ResultSummary,
}

impl RemovalResult {
    pub(crate) fn order_rows(&mut self) {
        self.rows.sort_by_key(|row| !row.undone);
    }

    /// The paths of the items that the Bin did not take and that are still there.
    pub(super) fn set_aside(&self) -> HashSet<Path> {
        let rows = self.rows.iter();
        rows.filter(|row| row.set_aside && row.within.is_none())
            .map(|row| row.path.clone())
            .collect()
    }

    pub(super) fn stop(&mut self, stop: &Stop, path: Option<&[Vec<u8>]>) {
        match stop {
            Stop::Cancelled => self.cancelled = true,
            Stop::Ledger { .. } => {
                self.add_journal(|locale| text::result_stop(locale, stop, path));
            }
        }
    }

    /// Earlier problems with the journal stay told.
    pub(super) fn add_journal(&mut self, render: impl Fn(Locale) -> String) {
        self.journal_failed = true;
        let earlier = self.journal.take();
        self.journal = Some(ResultMessage::new(|locale| {
            let last = render(locale);
            match &earlier {
                Some(first) => format!("{} {last}", first.get(locale)),
                None => last,
            }
        }));
    }

    pub(super) fn not_begun(&mut self, engine: &impl RemovalEngine, error: &io::Error) {
        let (it, journal) = engine.explain_start_error(Locale::It, error);
        let (en, _) = engine.explain_start_error(Locale::En, error);
        let message = ResultMessage { it, en };
        if journal {
            self.add_journal(|locale| message.get(locale).to_owned());
        } else {
            self.failure = Some(message);
        }
    }

    pub fn page(&self, id: ReviewId, locale: Locale, viewport: Viewport) -> ResultPage {
        self.page_with_summary(id, locale, viewport, self.summary(locale))
    }

    pub(crate) fn summary(&self, locale: Locale) -> ResultSummary {
        let temporary = self.rows.iter().any(|row| row.temporary.is_some());
        let changed = self.completed > 0
            || self.written > 0
            || self
                .rows
                .iter()
                .any(|row| row.touched || row.archive.is_some());
        let title = if self.cancelled {
            ResultTitle::Cancelled
        } else if changed
            && (self.undone > 0 || self.journal_failed || self.failure.is_some() || temporary)
        {
            ResultTitle::Partial
        } else if changed {
            ResultTitle::Done
        } else if self.failure.is_some()
            || self.journal_failed
            || temporary
            || self.rows.iter().any(|row| row.failed)
        {
            ResultTitle::Failed
        } else {
            ResultTitle::Nothing
        };
        ResultSummary {
            title,
            in_bin: self.in_bin,
            in_bin_at_most: self.in_bin_at_most,
            freed: self.freed,
            freed_at_most: self.freed_at_most,
            written: self.written,
            journal: self
                .journal
                .as_ref()
                .map(|message| message.get(locale).into())
                .or_else(|| {
                    self.journal_failed
                        .then(|| text::text(locale, text::TextKey::ResultJournalFailed))
                }),
            failure: self
                .failure
                .as_ref()
                .map(|message| message.get(locale).into()),
            temporary,
            can_free: self.can_free,
            can_delete: self.can_delete,
        }
    }

    pub(crate) fn page_with_summary(
        &self,
        id: ReviewId,
        locale: Locale,
        viewport: Viewport,
        summary: ResultSummary,
    ) -> ResultPage {
        let total = self.rows.len() as u64;
        let count = Viewport {
            first: 0,
            ..viewport
        }
        .count(total);
        let first = viewport.first.min(total - count as u64);
        ResultPage {
            id,
            first,
            total,
            rows: self.rows[first as usize..first as usize + count]
                .iter()
                .map(|row| text::result_row(locale, row))
                .collect(),
            summary,
        }
    }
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
