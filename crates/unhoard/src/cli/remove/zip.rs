//! What a zip needs to know before the list: how large each will be, which folders cannot have
//! one, and whether the disk has room for them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use unhoard_actions::{Choice, Guard, Plan, Request};
use unhoard_archive::{Error, ErrorKind, Options};
use unhoard_core::tree::{NodeId, Tree};

use super::Desk;
use super::engine::Engine;
use super::report::Report;
use crate::show::{joined, size};
use crate::terminal::{Talk, watch};
use crate::words;

/// The expected size of the zip of a folder, or why nobody can tell.
pub type Expected = Result<u64, String>;

/// Ctrl+C came.
pub struct Cancelled;

/// Where the zip of this folder of the tree goes: beside it, under its name.
pub fn zip_of(folder: &str) -> String {
    format!("{folder}.zip")
}

/// Estimates the zip of each folder that would get one, leaves out of `requests` those that
/// cannot have one, telling why in the report, and gives the others their expected size.
pub fn estimates<E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    report: &mut Report,
    guard: &Guard<'_>,
    requests: &mut Vec<Request>,
) -> Result<HashMap<NodeId, Expected>, Cancelled> {
    let progress = (desk.progress)();
    let mut expected = HashMap::new();
    // What each folder holds, which is the most its zip can take.
    let mut holds = HashMap::new();
    // By folder, the names in it, so that no folder is read once for each thing in it.
    let mut names = HashMap::new();
    loop {
        for request in requests.iter_mut() {
            request.choice = Choice::Zip { archive: 0 };
        }
        let plan = Plan::new(guard, requests);
        let tree = plan.tree();
        let mut unfit = HashSet::new();
        for item in plan.items() {
            holds.insert(item.node, item.logical);
            if expected.contains_key(&item.node) {
                continue;
            }
            let path = joined(tree.path(item.node));
            // Before anything of it is read: no zip would come of it.
            if let Some(why) = engine.no_archive(&engine.disk_path(tree, item.node)) {
                report.refuse(path, words::no_archive_name(why), words::no_archive(why));
                unfit.insert(item.node);
                continue;
            }
            if is_taken(tree, item.node, &mut names) {
                let there = ErrorKind::Exists(zip_of(&path).into());
                refuse(report, path, &there.into());
                unfit.insert(item.node);
                continue;
            }
            let estimate = watch(&progress, words::ESTIMATING, || {
                engine.estimate(tree, item.node, &progress)
            });
            if progress.is_cancelled() {
                return Err(Cancelled);
            }
            match estimate {
                Ok(bytes) => {
                    expected.insert(item.node, Ok(bytes));
                }
                Err(error) if matches!(error.kind, ErrorKind::Refused(_)) => {
                    refuse(report, path, &error);
                    unfit.insert(item.node);
                }
                Err(error) => {
                    expected.insert(item.node, Err(words::archive_error(&error, size)));
                }
            }
        }
        if unfit.is_empty() {
            // Right before the list: a zip can have been made since the scan.
            for item in plan.items() {
                let mut zip = engine.disk_path(tree, item.node).into_os_string();
                zip.push(".zip");
                if engine.is_there(Path::new(&zip)) {
                    let path = joined(tree.path(item.node));
                    let there = ErrorKind::Exists(zip_of(&path).into());
                    refuse(report, path, &there.into());
                    unfit.insert(item.node);
                }
            }
        }
        if unfit.is_empty() {
            break;
        }
        // What was inside one of these may now be an item of its own.
        requests.retain(|request| !unfit.contains(&request.node));
    }
    for request in requests {
        let unknown = holds.get(&request.node).copied().unwrap_or(0);
        let archive = match expected.get(&request.node) {
            Some(Ok(bytes)) => *bytes,
            _ => unknown,
        };
        request.choice = Choice::Zip { archive };
    }
    Ok(expected)
}

fn refuse(report: &mut Report, path: String, error: &Error) {
    let name = words::archive_error_name(&error.kind);
    report.refuse(path, name, words::archive_error(error, size));
}

/// Whether the folder of this one has something by the name of its zip, which is never replaced.
fn is_taken(tree: &Tree, node: NodeId, names: &mut HashMap<NodeId, HashSet<String>>) -> bool {
    let lower = |name: &[u8]| String::from_utf8_lossy(name).to_lowercase();
    let Some(folder) = tree.parent(node) else {
        return false;
    };
    let names = names.entry(folder).or_insert_with(|| {
        let children = tree.children(folder);
        children.map(|child| lower(tree.name(child))).collect()
    });
    names.contains(&zip_of(&lower(tree.name(node))))
}

/// Tells of each volume whose free space the zips to be written do not fit in: what is zipped
/// stays on it until the Bin is emptied.
pub fn check_space<E: Engine>(engine: &E, report: &mut Report) {
    // By the root of the volume: what is free there, and what the zips are expected to take.
    let mut volumes: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for zip in report.planned_zips() {
        let Ok(volume) = engine.volume_of(&zip.folder) else {
            continue;
        };
        let (_, sum) = volumes.entry(volume.root).or_insert((volume.free, 0));
        // Where nobody can tell, it is at most what the folder holds.
        let expected = zip.expected.as_ref().copied().unwrap_or(zip.holds);
        *sum = sum.saturating_add(expected);
    }
    for (root, (free, expected)) in volumes {
        // As much as the library asks for, as an estimate can fall short.
        let needed = expected
            .saturating_add(expected / 20)
            .saturating_add(Options::default().keep_free);
        if free < needed {
            report.short_of_space(words::short_of_space(&root, &size(free), &size(needed)));
        }
    }
}
