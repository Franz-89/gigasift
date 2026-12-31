use std::collections::HashSet;
use std::io;
use std::path::PathBuf;

use unhoard_actions::{Action, FinalPlan, Freeing, Guard, Irrevocable, Outcome, Stop};
use unhoard_core::scan::Progress;
use unhoard_dupes::Group;

use super::{Path, PreparedReview, RemovalEngine};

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
