//! Rules on the user's own files: downloads, phone backups, the recycle bin and
//! large files.

use std::ops::Range;

use gigasift_core::record::Flags;
use gigasift_core::tree::NodeId;

use crate::engine::{Group, Run};
use crate::pattern::matches;
use crate::projects::project_internals;
use crate::rules::matching;
use crate::types::PlaceKind::{Downloads, Profile, RecycleBin, RoamingData};
use crate::types::{Action, Level, RuleId};

const INSTALLER: &str = "*.exe|*.msi|*.iso|*.msix|*.appx|*.msixbundle";

/// The first level of every Downloads folder.
fn downloaded(run: &Run<'_>) -> Vec<NodeId> {
    let folders = run.places(Downloads);
    let tree = run.tree;
    folders.iter().flat_map(|&f| tree.children(f)).collect()
}

pub(crate) fn installers(run: &mut Run<'_>) {
    let days = run.facts.thresholds.installer_days;
    let group = Group::new(RuleId::Installers, Level::Review, Action::Delete);
    for node in downloaded(run) {
        let file = !run.tree.flags(node).contains(Flags::DIRECTORY);
        if file
            && matches(INSTALLER, run.tree.name(node))
            && run.older_than(node, days)
            && let Some(candidate) = run.candidate(node, Downloads)
        {
            run.propose(group, candidate);
        }
    }
}

pub(crate) fn old_downloads(run: &mut Run<'_>) {
    let thresholds = run.facts.thresholds;
    let group = Group::new(RuleId::OldDownloads, Level::Review, Action::Delete);
    for node in downloaded(run) {
        if !run.at_least(node, thresholds.old_download_days) {
            continue;
        }
        if let Some(candidate) = run.candidate(node, Downloads)
            && candidate.bytes >= thresholds.old_download_bytes
        {
            run.propose(group, candidate);
        }
    }
}

/// One suggestion each: the interface names the device of every backup.
pub(crate) fn phone_backups(run: &mut Run<'_>) {
    let mut group = Group::new(RuleId::PhoneBackup, Level::Review, Action::Delete);
    group.apart = true;
    for (place, path) in [
        (RoamingData, r"Apple Computer\MobileSync\Backup\*"),
        (Profile, r"Apple\MobileSync\Backup\*"),
    ] {
        let folders = run.places(place);
        for node in matching(run, &folders, path) {
            let folder = run.tree.flags(node).contains(Flags::DIRECTORY);
            if folder
                && is_device_id(run.tree.name(node))
                && let Some(candidate) = run.candidate(node, place)
            {
                run.propose(group, candidate);
            }
        }
    }
}

/// 40 hex digits, or 8 and 16 joined by `-`; an archived backup adds the date
/// and time it was put aside.
fn is_device_id(name: &[u8]) -> bool {
    let hex = |part: &[u8]| part.iter().all(u8::is_ascii_hexdigit);
    let digits = |part: &[u8]| part.iter().all(u8::is_ascii_digit);
    let long = name.split_at_checked(40).filter(|(id, _)| hex(id));
    let short = name.split_at_checked(25).filter(|(id, _)| {
        let (model, serial) = id.split_at(8);
        hex(model) && serial.starts_with(b"-") && hex(&serial[1..])
    });
    long.or(short).is_some_and(|(_, rest)| {
        rest.is_empty()
            || (rest.len() == 16
                && rest[0] == b'-'
                && digits(&rest[1..9])
                && rest[9] == b'-'
                && digits(&rest[10..]))
    })
}

/// The only rule whose node is a place: emptying keeps the folder itself.
pub(crate) fn recycle_bin(run: &mut Run<'_>) {
    let group = Group::new(RuleId::RecycleBin, Level::Review, Action::EmptyRecycleBin);
    for folder in run.places(RecycleBin) {
        let mut content = run.tree.children(folder);
        if !content.any(|c| !run.tree.name(c).eq_ignore_ascii_case(b"desktop.ini")) {
            continue;
        }
        if let Some(candidate) = run.emptying(folder) {
            run.propose(group, candidate);
        }
    }
}

pub(crate) fn large_files(run: &mut Run<'_>) {
    let thresholds = run.facts.thresholds;
    let group = Group::new(RuleId::LargeFiles, Level::Review, Action::Choose);
    let mut internals: Vec<Range<u32>> = project_internals(run.tree)
        .into_iter()
        .map(|n| run.span(n))
        .collect();
    internals.sort_unstable_by_key(|span| span.start);
    let mut held = run.held.clone();
    held.sort_unstable_by_key(|span| span.start);
    // Disjoint within each list.
    let inside = |spans: &[Range<u32>], at: u32| {
        let after = spans.partition_point(|span| span.start <= at);
        spans[..after].last().is_some_and(|span| at < span.end)
    };
    for node in run.nodes() {
        if run.tree.flags(node).contains(Flags::DIRECTORY)
            || !run.is_users_own(node)
            || inside(&internals, run.span(node).start)
            || inside(&held, run.span(node).start)
            || !run.older_than(node, thresholds.large_file_days)
        {
            continue;
        }
        if let Some(candidate) = run.any_zone(node)
            && candidate.bytes >= thresholds.large_file_bytes
        {
            run.propose(group, candidate);
        }
    }
}
