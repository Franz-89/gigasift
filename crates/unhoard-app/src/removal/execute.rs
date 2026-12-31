use std::collections::HashSet;
use std::io;
use std::path::PathBuf;

use unhoard_actions::{
    Action, FinalPlan, Freeing, Guard, Irrevocable, Outcome, Place, Request, Status, Stop,
};
use unhoard_core::scan::{Progress, ScanOutcome};
use unhoard_dupes::Group;

use super::{
    Path, PreparedReview, RemovalEngine, RemovalError, RemovalMode, RemovalResult, ResultItem,
    ResultMessage, ReviewDetails, ReviewRefusal, describe_existing_path, describe_path,
    has_all_names, item_status, prepare, zip_space_warnings,
};

#[allow(clippy::too_many_arguments)]
pub fn run_window_removal<E: RemovalEngine>(
    engine: &E,
    platform: &E::Platform,
    scan: &ScanOutcome,
    places: &[Place],
    requests: &[Request],
    mode: RemovalMode,
    progress: &Progress,
    review: &mut dyn FnMut(&ReviewDetails<'_, '_>) -> Option<RemovalConsent>,
    last_operation: &mut Option<E::Operated>,
) -> Result<Option<RemovalResult>, RemovalError> {
    *last_operation = None;
    let tree = &scan.tree;
    let guard = Guard::new(tree, places).map_err(|_| RemovalError::SourceChanged)?;
    let mut unopenable = Vec::new();
    let requests: Vec<_> = requests
        .iter()
        .copied()
        .filter(|request| {
            if tree.contains(request.node) && engine.unopenable(tree, request.node).is_some() {
                unopenable.push(request.node);
                false
            } else {
                true
            }
        })
        .collect();
    let mut zip_refusals = Vec::new();
    let prepared = prepare(
        engine,
        &guard,
        &requests,
        mode,
        progress,
        E::estimate,
        |node, reason| zip_refusals.push((node, reason)),
    )
    .map_err(|_| RemovalError::Cancelled)?;
    if progress.is_cancelled() {
        return Err(RemovalError::Cancelled);
    }
    let warnings = zip_space_warnings(engine, [&prepared]);
    let all_names = has_all_names(scan);
    let Some(consent) = review(&ReviewDetails {
        prepared: &prepared,
        unopenable: &unopenable,
        zip_refusals: &zip_refusals,
        all_names,
        zip_space_warnings: &warnings,
    }) else {
        return Ok(None);
    };
    let plan = &prepared.plan;
    let mut result = RemovalResult {
        cancelled: progress.is_cancelled(),
        ..RemovalResult::default()
    };
    if !result.cancelled {
        result.executed = true;
        // A window removal by path has no duplicate groups chosen by the user.
        match engine.operate(platform, plan, &[], consent, progress) {
            Ok(operated) => *last_operation = Some(operated),
            Err(error) => {
                let (it, journal) = engine.explain_start_error(crate::text::Locale::It, &error);
                let (en, _) = engine.explain_start_error(crate::text::Locale::En, &error);
                result.journal_failed = journal;
                let message = ResultMessage { it, en };
                if journal {
                    result.journal = Some(message);
                } else {
                    result.failure = Some(message);
                }
            }
        }
    }

    let outcome = last_operation
        .as_ref()
        .map(|operated| engine.outcome(operated));
    for (index, item) in plan.items().iter().enumerate() {
        let status = outcome.map_or(&Status::NotReached, |outcome| item_status(outcome, index));
        let names = tree.path(item.node);
        let path = names.iter().map(|name| name.to_vec()).collect();
        let mut row = ResultItem::with_status(path, status, |locale, error| {
            engine.explain_refusal(locale, error)
        });
        if let Some(operated) = last_operation.as_ref()
            && matches!(item.action, Action::Zip { .. })
        {
            row.archive = engine.archive(operated, &names);
            row.temporary = engine.temporary_zip(operated, index).map(<[_]>::to_vec);
        }
        result.completed += u64::from(!row.undone);
        result.undone += u64::from(row.undone);
        result.rows.push(row);
    }
    if let Some(outcome) = outcome {
        result.rescan.clone_from(&outcome.rescan);
        result.moved(outcome);
        result.deleted(outcome, all_names);
        result.in_bin_at_most = !all_names && result.in_bin > 0;
        result.cancelled = matches!(outcome.stopped, Some(Stop::Cancelled))
            || (result.undone > 0 && progress.is_cancelled());
        if let Some(stop @ Stop::Ledger { unrecorded, .. }) = &outcome.stopped {
            let not_reached = outcome
                .results
                .iter()
                .position(|done| matches!(done.status, Status::NotReached));
            let index = if *unrecorded {
                not_reached.unwrap_or(outcome.results.len()).checked_sub(1)
            } else {
                not_reached
            };
            let path = index
                .and_then(|index| result.rows.get(index))
                .map(|row| row.path.as_slice());
            result.journal_failed = true;
            result.journal = Some(ResultMessage::new(|locale| {
                crate::text::result_stop(locale, stop, path)
            }));
        }
    }
    if let Some(error) = last_operation
        .as_ref()
        .and_then(|operated| engine.journal_finish_error(operated))
    {
        result.journal_failed = true;
        let earlier = result.journal.take();
        result.journal = Some(ResultMessage::new(|locale| {
            let last = crate::text::result_journal_finish(locale, error);
            match &earlier {
                Some(first) => format!("{} {last}", first.get(locale)),
                None => last,
            }
        }));
    }
    for included in plan.included() {
        let row = ResultItem::included(
            describe_path(tree, included.node),
            &result.rows[included.item],
        );
        result.rows.push(row);
    }
    let refusals = plan
        .refused()
        .iter()
        .map(|row| (row.node, ReviewRefusal::Plan(row.reason)))
        .chain(
            unopenable
                .into_iter()
                .map(|node| (node, ReviewRefusal::Unopenable)),
        )
        .chain(
            zip_refusals
                .iter()
                .map(|(node, reason)| (*node, reason.into())),
        );
    for (node, reason) in refusals {
        result.rows.push(ResultItem::refused(
            describe_existing_path(tree, node).unwrap_or_default(),
            &reason,
        ));
        result.undone += 1;
    }
    Ok(Some(result))
}

/// Permission to carry out one shown plan.
#[must_use]
pub struct RemovalConsent {
    _private: (),
}

impl RemovalConsent {
    /// Call at the action boundary after the caller has accepted the review.
    pub fn confirmed_by_user() -> Self {
        Self { _private: () }
    }
}

pub struct PublishedArchive {
    /// Index of the original in the reviewed plan.
    pub item: usize,
    pub path: PathBuf,
    /// Bytes reported by the executor for this archive.
    pub bytes: u64,
}

pub struct ExecutedReview<O> {
    pub operated: O,
    pub archives: Vec<PublishedArchive>,
}

pub fn execute_review<E: RemovalEngine>(
    engine: &E,
    platform: &E::Platform,
    review: PreparedReview<'_>,
    groups: &[Group],
    consent: RemovalConsent,
    progress: &Progress,
) -> io::Result<ExecutedReview<E::Operated>> {
    let plan = review.plan;
    let operated = engine.operate(platform, &plan, groups, consent, progress)?;
    let archives = plan
        .items()
        .iter()
        .zip(&engine.outcome(&operated).results)
        .enumerate()
        .filter_map(|(index, (item, done))| {
            if !matches!(item.action, Action::Zip { .. }) {
                return None;
            }
            let path = engine.archive(&operated, &plan.tree().path(item.node))?;
            Some(PublishedArchive {
                item: index,
                path,
                bytes: done.written,
            })
        })
        .collect();
    Ok(ExecutedReview { operated, archives })
}

/// What became of the items of the Bin.
#[derive(Debug)]
pub struct Released<O> {
    /// One for each item that was in the Bin, in the same order.
    pub results: Vec<Freeing>,
    /// Estimated space freed. Partial deletions do not count toward this estimate.
    pub freed: u64,
    /// A journal error can follow even the last successful deletion. After cancellation the
    /// executor reports the cancellation instead.
    pub stopped: Option<Stop>,
    /// What kept an item in the Bin by not being as the operation left it.
    pub rescan: Vec<Path>,
    /// Items partially deleted because they acquired a stream or reparse point absent from the
    /// archive, with the original path and the detail of what stayed.
    pub lacking: Vec<(Path, String)>,
    /// The operation with its Bin receipts and estimate updated for another review. The rows from
    /// the first operation still describe what happened then.
    pub left: O,
}

/// A group of duplicates of which the second review takes a copy and leaves none.
#[derive(PartialEq, Eq, Debug)]
pub struct LostCopies {
    /// The group's index in the list passed to the first operation.
    pub group: usize,
    /// Paths of the reviewed items that take from the group.
    pub items: Vec<Path>,
    /// Paths of the group's members that the reviewed items take, wholly or in part.
    pub members: Vec<Path>,
}

pub struct PreparedFinal<S> {
    second: S,
    pub lost_copies: Vec<LostCopies>,
}

impl<'t, S> PreparedFinal<S> {
    pub fn plan<'s>(&'s self, engine: &impl RemovalEngine<Second<'t> = S>) -> &'s FinalPlan<'t> {
        engine.plan(&self.second)
    }
}

/// Rechecks what was set aside against the identities from the first operation, keeping anything
/// that would remove a copy explicitly named to stay.
/// Reports exclusions as they are found, even if a subsequent check is interrupted.
pub fn review_set_aside<'t, E: RemovalEngine>(
    engine: &E,
    operated: &E::Operated,
    guard: &Guard<'t>,
    platform: &E::Platform,
    named: &[usize],
    progress: &Progress,
    mut keep: impl FnMut(&[Vec<u8>]),
) -> io::Result<PreparedFinal<E::Second<'t>>> {
    let set_aside = &engine.outcome(operated).set_aside;
    let mut chosen: Vec<usize> = (0..set_aside.len()).collect();
    loop {
        let second = engine.review_again(operated, guard, platform, &chosen, progress)?;
        let lost_copies = engine.left_without_copy(&second);
        let last: HashSet<_> = lost_copies
            .iter()
            .filter(|lost| named.contains(&lost.group))
            .flat_map(|lost| lost.items.iter().map(Vec::as_slice))
            .collect();
        if last.is_empty() {
            return Ok(PreparedFinal {
                second,
                lost_copies,
            });
        }
        let (mut out, mut stay): (Vec<_>, Vec<_>) = chosen
            .into_iter()
            .partition(|&at| last.contains(set_aside[at].path()));
        // In doubt nothing goes.
        if out.is_empty() {
            std::mem::swap(&mut out, &mut stay);
        }
        for at in out {
            keep(set_aside[at].path());
        }
        chosen = stay;
    }
}

pub fn execute_final<E: RemovalEngine>(
    engine: &E,
    platform: &E::Platform,
    review: PreparedFinal<E::Second<'_>>,
    consent: Irrevocable,
    progress: &Progress,
) -> io::Result<Outcome<E::Receipt>> {
    engine.delete_for_good(platform, review.second, consent, progress)
}
