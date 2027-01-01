use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use gigasift_actions::{Action, Choice, Guard, Plan, Request};
use gigasift_archive::{Error, ErrorKind, Options};
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use super::{NoArchive, RemovalEngine};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RemovalMode {
    Recycle,
    Zip,
}

impl RemovalMode {
    pub(crate) fn choice(self) -> Choice {
        match self {
            Self::Recycle => Choice::Recycle,
            Self::Zip => Choice::Zip { archive: 0 },
        }
    }
}

#[derive(Debug)]
pub enum ZipRefusal {
    Volume(NoArchive),
    Exists,
    CannotKeep(Error),
}

#[derive(Debug)]
pub struct ReviewCancelled;

struct ZipEstimate {
    folder: PathBuf,
    expected: Result<u64, Error>,
}

pub struct PreparedReview<'t> {
    pub plan: Plan<'t>,
    zips: HashMap<NodeId, ZipEstimate>,
}

impl PreparedReview<'_> {
    /// The size of an offered zip, or why its size is unknown.
    pub fn zip_estimate(&self, node: NodeId) -> Option<&Result<u64, Error>> {
        self.zips.get(&node).map(|zip| &zip.expected)
    }
}

/// Prepares requests whose paths passed the engine's name check. The caller observes each
/// preflight refusal as it happens, including those found before a cancelled estimate.
pub fn prepare<'t, E: RemovalEngine>(
    engine: &E,
    guard: &Guard<'t>,
    requests: &[Request],
    mode: RemovalMode,
    progress: &Progress,
    mut estimate: impl FnMut(&E, &Path, &Progress) -> Result<u64, Error>,
    mut refuse: impl FnMut(NodeId, ZipRefusal),
) -> Result<PreparedReview<'t>, ReviewCancelled> {
    let choice = mode.choice();
    let mut requests: Vec<_> = requests
        .iter()
        .map(|request| Request { choice, ..*request })
        .collect();
    let mut plan = Plan::new(guard, &requests);
    let mut zips = HashMap::new();
    if mode == RemovalMode::Recycle {
        return Ok(PreparedReview { plan, zips });
    }

    let tree = plan.tree();
    // By folder, the names in it, so that no folder is read once for each thing in it.
    let mut names = HashMap::new();
    loop {
        let mut unfit = HashSet::new();
        for item in plan.items() {
            if progress.is_cancelled() {
                return Err(ReviewCancelled);
            }
            let node = item.node;
            if zips.contains_key(&node) {
                continue;
            }
            let folder = engine.disk_path(tree, node);
            // Before anything of it is read: no zip would come of it.
            if let Some(why) = engine.no_archive(&folder) {
                refuse(node, ZipRefusal::Volume(why));
            } else if is_taken(engine, tree, node, &mut names) {
                refuse(node, ZipRefusal::Exists);
            } else {
                let expected = estimate(engine, &folder, progress);
                if progress.is_cancelled() {
                    return Err(ReviewCancelled);
                }
                match expected {
                    Err(error) if matches!(error.kind, ErrorKind::Cancelled) => {
                        return Err(ReviewCancelled);
                    }
                    Err(error) if matches!(error.kind, ErrorKind::Refused(_)) => {
                        refuse(node, ZipRefusal::CannotKeep(error));
                    }
                    expected => {
                        zips.insert(node, ZipEstimate { folder, expected });
                        continue;
                    }
                }
            }
            unfit.insert(node);
        }
        if unfit.is_empty() {
            // Right before the list: a zip can have been made since the scan.
            for item in plan.items() {
                let mut destination = zips[&item.node].folder.clone().into_os_string();
                destination.push(".zip");
                if engine.zip_exists(Path::new(&destination)) {
                    refuse(item.node, ZipRefusal::Exists);
                    unfit.insert(item.node);
                    zips.remove(&item.node);
                }
            }
        }
        if progress.is_cancelled() {
            return Err(ReviewCancelled);
        }
        if unfit.is_empty() {
            break;
        }
        // What was inside one of these may now be an item of its own.
        requests.retain(|request| !unfit.contains(&request.node));
        plan = Plan::new(guard, &requests);
    }
    plan.set_zip_sizes(|item| {
        zips[&item.node]
            .expected
            .as_ref()
            .copied()
            .unwrap_or(item.logical)
    });
    Ok(PreparedReview { plan, zips })
}

/// Whether the folder of this one has something by the name of its zip, which is never replaced.
fn is_taken(
    engine: &impl RemovalEngine,
    tree: &Tree,
    node: NodeId,
    names: &mut HashMap<NodeId, HashSet<String>>,
) -> bool {
    let Some(folder) = tree.parent(node) else {
        return false;
    };
    let names = names.entry(folder).or_insert_with(|| {
        tree.children(folder)
            .map(|child| engine.zip_name_key(tree.name(child)))
            .collect()
    });
    let mut zip = engine.zip_name_key(tree.name(node));
    zip.push_str(".zip");
    names.contains(&zip)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ZipSpaceWarning {
    pub root: String,
    pub free: u64,
    pub needed: u64,
}

pub fn zip_space_needed(expected: u64) -> u64 {
    Options::default().space_needed(expected)
}

/// The archives share free space with their originals until the Bin is emptied.
pub fn zip_space_warnings<'a, 't: 'a>(
    engine: &impl RemovalEngine,
    reviews: impl IntoIterator<Item = &'a PreparedReview<'t>>,
) -> Vec<ZipSpaceWarning> {
    let mut volumes = BTreeMap::new();
    for review in reviews {
        for item in review.plan.items() {
            let Action::Zip { archive } = item.action else {
                continue;
            };
            let Some((root, free)) = engine.zip_volume(&review.zips[&item.node].folder) else {
                continue;
            };
            let (_, sum) = volumes.entry(root).or_insert((free, 0u64));
            *sum = sum.saturating_add(archive);
        }
    }
    volumes
        .into_iter()
        .filter_map(|(root, (free, expected))| {
            let needed = zip_space_needed(expected);
            (free < needed).then_some(ZipSpaceWarning { root, free, needed })
        })
        .collect()
}
