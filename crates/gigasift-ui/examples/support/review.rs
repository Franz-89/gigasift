use std::{
    io,
    path::{Path, PathBuf},
};

use gigasift_actions::{
    Action, Ending, FinalPlan, Guard, History, Irrevocable, Logged, NoBin, Outcome, Place,
    PlaceKind, Plan, Request,
};
use gigasift_app::{
    host::OpenedScan,
    removal::{
        LostCopies, NoArchive, Released, RemovalConsent, RemovalEngine, RemovalError, RemovalMode,
        ReviewDetails, has_all_names, prepare, zip_space_warnings,
    },
};
use gigasift_archive::{Error, ErrorKind};
use gigasift_core::{
    scan::Progress,
    tree::{NodeId, Tree},
};
use gigasift_dupes::Group;

/// Operations that nobody carried out, the oldest first.
pub fn history() -> History {
    let entry = |name: &str, action, ending| Logged {
        started: 1_589_448_600,
        ended: None,
        path: ["V:", "Winter workshop", name]
            .map(|part| part.as_bytes().to_vec())
            .into(),
        action,
        size: 24 << 20,
        ending,
    };
    let zip = Action::Zip { archive: 8 << 20 };
    History {
        operations: vec![
            entry("Contact sheets", Action::Recycle, Some(Ending::InBin)),
            entry("Workshop drafts", zip, Some(Ending::InBin)),
            entry(
                "Project sketches",
                Action::Recycle,
                Some(Ending::SetAside(NoBin::TooLarge)),
            ),
            entry(
                "Project sketches",
                Action::DeleteForGood,
                Some(Ending::Partial { left: 3 }),
            ),
            entry("Contact\u{202e}sheets", Action::DeleteFromBin, None),
        ],
        damaged: 1,
    }
}

pub fn offer(
    scan: &OpenedScan,
    requests: &[Request],
    places: &[(u64, PlaceKind)],
    mode: RemovalMode,
    progress: &Progress,
    review: &mut dyn FnMut(&ReviewDetails<'_, '_>) -> Option<RemovalConsent>,
) -> Result<bool, RemovalError> {
    let outcome = scan.outcome.as_ref().unwrap();
    let tree = &outcome.tree;
    let places: Vec<_> = places
        .iter()
        .flat_map(|&(id, kind)| {
            tree.nodes_of(id)
                .into_iter()
                .map(move |node| Place { node, kind })
        })
        .collect();
    let guard = Guard::new(tree, &places).unwrap();
    let mut choices = requests.to_vec();
    // Include one child of each selected folder so the demo can show covered choices.
    choices.extend(requests.iter().filter_map(|&request| {
        let node = tree.children(request.node).next()?;
        Some(Request { node, ..request })
    }));
    let mut refusals = Vec::new();
    let engine = FixtureEngine;
    let prepared = prepare(
        &engine,
        &guard,
        &choices,
        mode,
        progress,
        FixtureEngine::estimate,
        |node, reason| refusals.push((node, reason)),
    )
    .map_err(|_| RemovalError::Cancelled)?;
    let warnings = zip_space_warnings(&engine, [&prepared]);
    Ok(review(&ReviewDetails {
        prepared: &prepared,
        unopenable: &[],
        last_copies: &[],
        zip_refusals: &refusals,
        all_names: has_all_names(outcome),
        zip_space_warnings: &warnings,
    })
    .is_some())
}

struct FixtureEngine;

impl RemovalEngine for FixtureEngine {
    type Platform = ();
    type Receipt = ();
    type Operated = ();
    type Second<'t> = ();

    fn unopenable(&self, _: &Tree, _: NodeId) -> Option<String> {
        None
    }
    fn disk_path(&self, tree: &Tree, node: NodeId) -> PathBuf {
        gigasift_app::display::display_name(tree.name(node)).into()
    }
    fn zip_name_key(&self, name: &[u8]) -> String {
        String::from_utf8_lossy(name).to_lowercase()
    }
    fn zip_exists(&self, _: &Path) -> bool {
        false
    }
    fn no_archive(&self, _: &Path) -> Option<NoArchive> {
        None
    }
    fn zip_volume(&self, _: &Path) -> Option<(String, u64)> {
        Some(("V:".into(), 512 << 20))
    }
    fn estimate(&self, folder: &Path, _: &Progress) -> Result<u64, Error> {
        if folder == Path::new("Delivery copy in use") {
            Err(ErrorKind::InUse(folder.to_owned()).into())
        } else {
            Ok(64 << 20)
        }
    }

    fn left_without_copy_by(&self, _: &(), _: &Plan<'_>, _: &[Group]) -> io::Result<Vec<usize>> {
        unreachable!()
    }
    fn finds_again(&self, _: &()) -> bool {
        unreachable!()
    }
    fn has_bin(&self, _: &()) -> bool {
        unreachable!()
    }
    fn archive(&self, _: &(), _: &[&[u8]]) -> Option<PathBuf> {
        unreachable!()
    }
    fn operate(
        &self,
        _: &(),
        _: &Plan<'_>,
        _: &[Group],
        _: RemovalConsent,
        _: &Progress,
    ) -> io::Result<()> {
        unreachable!()
    }
    fn outcome<'o>(&self, _: &'o ()) -> &'o Outcome<()> {
        unreachable!()
    }
    fn free(&self, _: &(), _: (), _: Irrevocable, _: &Progress) -> Released<()> {
        unreachable!()
    }
    fn review_again(
        &self,
        _: &(),
        _: &Guard<'_>,
        _: &(),
        _: &[usize],
        _: &Progress,
    ) -> io::Result<()> {
        unreachable!()
    }
    fn plan<'s, 't>(&self, _: &'s ()) -> &'s FinalPlan<'t> {
        unreachable!()
    }
    fn left_without_copy(&self, _: &()) -> Vec<LostCopies> {
        unreachable!()
    }
    fn delete_for_good(
        &self,
        _: &(),
        _: (),
        _: Irrevocable,
        _: &Progress,
    ) -> io::Result<Outcome<()>> {
        unreachable!()
    }
}
