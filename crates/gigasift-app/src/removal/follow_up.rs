//! The two permanent actions offered after an operation. Each has its own list and consent, and
//! deletes only through the engine's guarded functions.

use std::collections::HashMap;

use gigasift_actions::{Guard, Irrevocable, ItemWarning, NoBin, Place};
use gigasift_core::record::Flags;
use gigasift_core::scan::{Progress, ScanOutcome};

use super::{
    ItemFate, Path, RemovalEngine, RemovalError, RemovalMode, RemovalResult, ResultItem,
    ResultMessage, ReviewPage, ReviewRefusal, ReviewRow, ReviewSummary, describe_path,
    has_all_names,
};
use crate::text;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FollowUp {
    /// Deletes what this operation put in the Bin.
    FreeFromBin,
    /// Deletes what the Bin did not take, from where it is.
    DeleteSetAside,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReviewKind {
    Remove(RemovalMode),
    FollowUp(FollowUp),
}

impl From<RemovalMode> for ReviewKind {
    fn from(mode: RemovalMode) -> Self {
        Self::Remove(mode)
    }
}

/// What a permanent action would delete, and what it leaves out.
pub struct FollowUpDetails {
    pub follow_up: FollowUp,
    /// Those to delete first.
    pub rows: Vec<ReviewRow>,
    pub actions: u64,
    pub space: u64,
    pub all_names: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FinalItem {
    pub follow_up: FollowUp,
    pub path: Path,
    pub space: u64,
    pub is_directory: bool,
    /// The zip becomes the only copy.
    pub zipped: bool,
    pub warnings: Vec<ItemWarning>,
    /// Why the Bin did not take it.
    pub refused_by_bin: Option<NoBin>,
}

impl FollowUpDetails {
    pub fn page(&self, id: super::ReviewId, viewport: crate::Viewport) -> ReviewPage {
        let total = self.rows.len() as u64;
        let count = crate::Viewport {
            first: 0,
            ..viewport
        }
        .count(total);
        let first = viewport.first.min(total - count as u64);
        ReviewPage {
            id,
            kind: ReviewKind::FollowUp(self.follow_up),
            first,
            total,
            actions: self.actions,
            rows: self.rows[first as usize..first as usize + count].to_vec(),
            summary: ReviewSummary {
                gross_space: self.space,
                net_space: self.space,
                shared_groups: 0,
                all_names: self.all_names,
                zip_space_warnings: Vec::new(),
            },
        }
    }
}

/// Reviews one permanent action on the last operation and carries it out if the review consents.
/// `scan` must be from after that operation. Returns whether the executor was called, with what
/// happened in `report`. An error means that nothing was touched.
#[allow(clippy::too_many_arguments)]
pub fn run_follow_up<E: RemovalEngine>(
    engine: &E,
    platform: &E::Platform,
    scan: &ScanOutcome,
    places: &[Place],
    follow_up: FollowUp,
    report: &mut RemovalResult,
    progress: &Progress,
    review: &mut dyn FnMut(&FollowUpDetails) -> Option<Irrevocable>,
    last_operation: &mut Option<E::Operated>,
) -> Result<bool, RemovalError> {
    let executed = match follow_up {
        FollowUp::FreeFromBin => free(
            engine,
            platform,
            scan,
            report,
            progress,
            review,
            last_operation,
        ),
        FollowUp::DeleteSetAside => delete(
            engine,
            platform,
            scan,
            places,
            report,
            progress,
            review,
            last_operation.as_ref(),
        ),
    }?;
    if executed {
        report.settle();
        report.offer(engine, platform, last_operation.as_ref());
    }
    Ok(executed)
}

fn free<E: RemovalEngine>(
    engine: &E,
    platform: &E::Platform,
    scan: &ScanOutcome,
    report: &mut RemovalResult,
    progress: &Progress,
    review: &mut dyn FnMut(&FollowUpDetails) -> Option<Irrevocable>,
    last_operation: &mut Option<E::Operated>,
) -> Result<bool, RemovalError> {
    let operated = last_operation.as_ref().ok_or(RemovalError::Unavailable)?;
    if !engine.finds_again(platform) {
        return Err(RemovalError::Unavailable);
    }
    let all_names = has_all_names(scan) && !report.in_bin_at_most;
    let bin = &engine.outcome(operated).bin;
    let (found, unknown): (Vec<_>, Vec<_>) = bin
        .items()
        .iter()
        .partition(|item| item.receipt().is_some());
    let shared = bin.shared().iter().filter(|shared| {
        shared
            .items
            .iter()
            .all(|&item| bin.items()[item].receipt().is_some())
    });
    let space = found
        .iter()
        .map(|item| item.space())
        .chain(shared.map(|shared| shared.allocated))
        .fold(0, u64::saturating_add);
    let items = found.iter().map(|item| {
        ReviewRow::Final(FinalItem {
            follow_up: FollowUp::FreeFromBin,
            path: item.path().to_vec(),
            space: item.space(),
            is_directory: false,
            zipped: matches!(item.action(), gigasift_actions::Action::Zip { .. }),
            warnings: Vec::new(),
            refused_by_bin: None,
        })
    });
    let left_out = unknown.iter().map(|item| ReviewRow::Refused {
        path: Some(item.path().to_vec()),
        reason: ReviewRefusal::NoReceipt,
    });
    let details = FollowUpDetails {
        follow_up: FollowUp::FreeFromBin,
        actions: found.len() as u64,
        rows: items.chain(left_out).collect(),
        space,
        all_names,
    };
    let Some(consent) = review(&details) else {
        return Ok(false);
    };
    let operated = last_operation.take().expect("reviewed operation");
    let released = engine.free(platform, operated, consent, progress);
    report.begin_follow_up();
    let remaining = engine.outcome(&released.left).in_bin;
    report.released(&released, remaining, all_names);
    for done in &released.results {
        report.update(&done.path, |row| {
            row.follow(
                text::freed_fate(&done.status),
                ItemFate::from_bin(&done.status),
                &done.status,
                |locale, error| engine.explain_refusal(locale, error),
            );
        });
    }
    for (path, _) in &released.lacking {
        report.update(path, |row| row.add_reason(text::NOT_IN_ZIP));
    }
    if let Some(stop) = &released.stopped {
        let statuses = released.results.iter().map(|done| &done.status);
        let path = stopped_at(stop, statuses).map(|at| released.results[at].path.as_slice());
        report.stop(stop, path);
    }
    report.rescan.extend(released.rescan);
    *last_operation = Some(released.left);
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn delete<E: RemovalEngine>(
    engine: &E,
    platform: &E::Platform,
    scan: &ScanOutcome,
    places: &[Place],
    report: &mut RemovalResult,
    progress: &Progress,
    review: &mut dyn FnMut(&FollowUpDetails) -> Option<Irrevocable>,
    last_operation: Option<&E::Operated>,
) -> Result<bool, RemovalError> {
    let operated = last_operation.ok_or(RemovalError::Unavailable)?;
    let tree = &scan.tree;
    let all_names = has_all_names(scan);
    let guard = Guard::new(tree, places).map_err(|_| RemovalError::SourceChanged)?;
    let set_aside = &engine.outcome(operated).set_aside;
    let waiting = report.set_aside();
    let chosen: Vec<_> = (0..set_aside.len())
        .filter(|&at| waiting.contains(set_aside[at].path()))
        .collect();
    // The window gives no groups of duplicates to the operation, so no last copy is in question.
    let second = engine
        .review_again(operated, &guard, platform, &chosen, progress)
        .map_err(|_| match progress.is_cancelled() {
            true => RemovalError::Cancelled,
            false => RemovalError::Unavailable,
        })?;
    let plan = engine.plan(&second);
    let why: HashMap<_, _> = set_aside
        .iter()
        .map(|item| (item.path(), item.why()))
        .collect();
    let paths: Vec<Path> = plan
        .items()
        .iter()
        .map(|item| describe_path(tree, item.node))
        .collect();
    let included: Vec<(Path, usize)> = plan
        .included()
        .iter()
        .map(|held| (describe_path(tree, held.node), held.item))
        .collect();
    let left_out: Vec<(Path, ReviewRefusal)> = plan
        .refused()
        .iter()
        .map(|row| {
            (
                describe_path(tree, row.node),
                ReviewRefusal::Plan(row.reason),
            )
        })
        .chain(
            plan.lost()
                .iter()
                .map(|lost| (lost.path.clone(), ReviewRefusal::Lost(lost.why))),
        )
        .collect();
    let items = plan.items().iter().zip(&paths).map(|(item, path)| {
        let flags = tree.flags(item.node);
        ReviewRow::Final(FinalItem {
            follow_up: FollowUp::DeleteSetAside,
            path: path.clone(),
            space: item.space,
            is_directory: flags.contains(Flags::DIRECTORY) && !flags.contains(Flags::LINK),
            zipped: false,
            warnings: item.warnings.clone(),
            refused_by_bin: why.get(path.as_slice()).copied(),
        })
    });
    let inside = included.iter().map(|(path, item)| ReviewRow::Included {
        path: path.clone(),
        in_item: paths[*item].clone(),
    });
    let refused = left_out
        .iter()
        .cloned()
        .map(|(path, reason)| ReviewRow::Refused {
            path: Some(path),
            reason,
        });
    let details = FollowUpDetails {
        follow_up: FollowUp::DeleteSetAside,
        actions: paths.len() as u64,
        rows: items.chain(inside).chain(refused).collect(),
        space: plan.space(),
        all_names,
    };
    let Some(consent) = review(&details) else {
        return Ok(false);
    };
    report.begin_follow_up();
    match engine.delete_for_good(platform, second, consent, progress) {
        Ok(outcome) => {
            report.deleted(&outcome, all_names);
            let results = paths.iter().zip(0..);
            let inside = included.iter().map(|(path, item)| (path, *item));
            for (path, item) in results.chain(inside) {
                let status = super::item_status(&outcome, item);
                report.update(path, |row| {
                    row.follow(
                        text::result_fate(ItemFate::of(status).location, status),
                        ItemFate::of(status),
                        status,
                        |locale, error| engine.explain_refusal(locale, error),
                    );
                });
            }
            if let Some(stop) = &outcome.stopped {
                let statuses = outcome.results.iter().map(|done| &done.status);
                let path = stopped_at(stop, statuses)
                    .and_then(|at| paths.get(at))
                    .map(Vec::as_slice);
                report.stop(stop, path);
            }
            report.rescan.extend(outcome.rescan);
        }
        Err(error) => report.not_begun(engine, &error),
    }
    for (path, reason) in left_out {
        report.update(&path, |row| {
            row.reason = ResultMessage::new(|locale| text::review_refusal(locale, &reason));
        });
    }
    Ok(true)
}

/// The item that the journal failed on: the last that was begun, or the first that could not be.
pub(super) fn stopped_at<'s>(
    stop: &gigasift_actions::Stop,
    statuses: impl ExactSizeIterator<Item = &'s gigasift_actions::Status>,
) -> Option<usize> {
    let gigasift_actions::Stop::Ledger { unrecorded, .. } = stop else {
        return None;
    };
    let count = statuses.len();
    let not_reached = statuses
        .enumerate()
        .find(|(_, status)| matches!(status, gigasift_actions::Status::NotReached))
        .map(|(at, _)| at);
    if *unrecorded {
        not_reached.unwrap_or(count).checked_sub(1)
    } else {
        not_reached
    }
}

impl RemovalResult {
    /// Records which permanent actions are left for the last operation.
    pub(super) fn offer<E: RemovalEngine>(
        &mut self,
        engine: &E,
        platform: &E::Platform,
        operated: Option<&E::Operated>,
    ) {
        (self.can_free, self.can_delete) = (0, 0);
        let Some(operated) = operated else {
            return;
        };
        let outcome = engine.outcome(operated);
        if engine.finds_again(platform) {
            let found = outcome.bin.items().iter();
            self.can_free = found.filter(|item| item.receipt().is_some()).count() as u64;
        }
        let waiting = self.set_aside();
        let aside = outcome.set_aside.iter();
        self.can_delete = aside.filter(|item| waiting.contains(item.path())).count() as u64;
    }

    /// A confirmed action ended without telling what it did.
    pub(crate) fn fail(&mut self, error: RemovalError) {
        self.begin_follow_up();
        self.failure = Some(ResultMessage::new(|locale| {
            text::text(locale, text::TextKey::ReviewError(error))
        }));
        (self.can_free, self.can_delete) = (0, 0);
    }

    /// The outcome of the last action alone decides whether it was cancelled or failed.
    pub fn begin_follow_up(&mut self) {
        self.cancelled = false;
        self.failure = None;
    }

    pub fn update(&mut self, path: &[Vec<u8>], change: impl Fn(&mut ResultItem)) {
        let rows = self.rows.iter_mut();
        for row in rows.filter(|row| row.within.is_none() && row.path == path) {
            change(row);
        }
    }

    /// Brings the rows inside others and the counts up to date with the rows of the items.
    pub fn settle(&mut self) {
        let parents: HashMap<_, _> = self
            .rows
            .iter()
            .filter(|row| row.within.is_none())
            .map(|row| (row.path.clone(), row.clone()))
            .collect();
        for row in &mut self.rows {
            if let Some(parent) = row.within.as_ref().and_then(|path| parents.get(path)) {
                *row = ResultItem::included(std::mem::take(&mut row.path), parent);
            }
        }
        let items = self.rows.iter().filter(|row| row.within.is_none());
        self.undone = items.clone().filter(|row| row.undone).count() as u64;
        self.completed = items.count() as u64 - self.undone;
    }
}
