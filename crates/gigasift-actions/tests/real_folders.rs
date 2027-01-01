//! The whole life of a few files in real temporary folders.
//!
//! [`Folders`] is a stand-in for the tests, not a model for a real `Platform`:
//! its Bin is just another temporary folder, and it works by path, holding
//! nothing open. It gives none of the guarantees the contract asks for against
//! something else changing the disk at the same time, and it must never be used
//! on files that matter.

use std::cell::Cell;
use std::error::Error;
use std::fs;
use std::io;
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use gigasift_actions::{
    Choice, Deletion, Entry, Failure, Guard, Intent, Irrevocable, Item, Kind, Ledger, NoBin,
    Outcome, Plan, Platform, Prepared, RecycleError, Request, Size, Skip, State, Status, Ticket,
    delete_for_good, free_now, review_set_aside, run,
};
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};
use tempfile::TempDir;

/// Where std gives no id of a file, none lasts.
fn id_of(_data: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::ino(_data);
    #[cfg(not(unix))]
    0
}

fn state_of(path: &Path) -> io::Result<State> {
    let data = fs::symlink_metadata(path)?;
    let kind = if data.is_symlink() {
        Kind::Link
    } else if data.is_dir() {
        Kind::Directory
    } else {
        Kind::File
    };
    let since = data.modified()?.duration_since(UNIX_EPOCH).ok();
    let modified = since.and_then(|d| i64::try_from(d.as_secs()).ok());
    Ok(State {
        file_id: id_of(&data),
        kind,
        logical: if kind == Kind::File { data.len() } else { 0 },
        modified: modified.unwrap_or(i64::MIN),
        cloud: false,
    })
}

fn failure(error: io::Error) -> Failure {
    match error.kind() {
        io::ErrorKind::NotFound => Failure::Missing,
        _ => Failure::Other(error.to_string()),
    }
}

fn names(folder: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder)? {
        let name = entry?.file_name().into_string();
        names.push(name.map_err(|_| io::Error::other("a name the tests did not make"))?);
    }
    Ok(names)
}

struct Folders {
    /// What was scanned.
    root: PathBuf,
    bin: TempDir,
    bin_off: bool,
    moved: Cell<u64>,
}

impl Platform for Folders {
    type Held = PathBuf;
    type Receipt = PathBuf;

    fn lasting_id(&self, _: u64) -> bool {
        cfg!(unix)
    }

    fn open(&self, path: &[&[u8]]) -> Result<PathBuf, Failure> {
        let mut at = self.root.clone();
        for (number, name) in path.iter().skip(1).enumerate() {
            let name = std::str::from_utf8(name).map_err(|e| Failure::Other(e.to_string()))?;
            let mut parts = Path::new(name).components();
            let one = matches!(parts.next(), Some(Component::Normal(part)) if part == name);
            if !one || parts.next().is_some() {
                return Err(Failure::Other("not one name".into()));
            }
            // No link is followed on the way.
            if number > 0 && state_of(&at).map_err(failure)?.kind != Kind::Directory {
                return Err(Failure::Missing);
            }
            at.push(name);
        }
        state_of(&at).map_err(failure)?;
        Ok(at)
    }

    fn state(&self, held: &PathBuf) -> Result<State, Failure> {
        state_of(held).map_err(failure)
    }

    fn contents(
        &self,
        held: &PathBuf,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        let mut folders = vec![(held.clone(), 0)];
        let mut number = 0;
        while let Some((folder, of)) = folders.pop() {
            for name in names(&folder).map_err(failure)? {
                let path = folder.join(&name);
                let state = state_of(&path).map_err(failure)?;
                number += 1;
                let entry = Entry {
                    folder: of,
                    name: name.as_bytes(),
                    state,
                };
                if visit(&entry).is_break() {
                    return Ok(());
                }
                if state.kind == Kind::Directory {
                    folders.push((path, number));
                }
            }
        }
        Ok(())
    }

    fn bin_accepts(&self, _: &PathBuf, _: &Size) -> Result<(), NoBin> {
        match self.bin_off {
            true => Err(NoBin::Disabled),
            false => Ok(()),
        }
    }

    fn recycle(&self, held: PathBuf) -> Result<Option<PathBuf>, RecycleError> {
        // A new name each time: a receipt never means a later item.
        let entry = self.bin.path().join(self.moved.get().to_string());
        self.moved.set(self.moved.get() + 1);
        fs::rename(held, &entry).map_err(|e| RecycleError::Failed(failure(e)))?;
        Ok(Some(entry))
    }

    fn open_recycled(&self, receipt: &PathBuf) -> Result<PathBuf, Failure> {
        state_of(receipt).map_err(failure)?;
        Ok(receipt.clone())
    }

    fn delete(
        &self,
        held: PathBuf,
        approve: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        if state_of(&held).map_err(failure)?.kind != Kind::Directory {
            fs::remove_file(held).map_err(failure)?;
            return Ok(Deletion::Whole);
        }
        // Each folder is visited, then taken away once its content was.
        let mut to_do = vec![(held.clone(), 0, false)];
        let mut calls = 0;
        let mut left = 0;
        while let Some((folder, number, emptied)) = to_do.pop() {
            if emptied {
                // Only an empty folder can go this way.
                left += u64::from(fs::remove_dir(&folder).is_err());
                continue;
            }
            to_do.push((folder.clone(), number, true));
            let Ok(names) = names(&folder) else {
                continue;
            };
            for name in names {
                let path = folder.join(&name);
                // Unreadable: it stays, with all it holds.
                let Ok(state) = state_of(&path) else {
                    left += count(&path);
                    continue;
                };
                calls += 1;
                let approved = approve(&Entry {
                    folder: number,
                    name: name.as_bytes(),
                    state,
                });
                if !approved {
                    left += count(&path);
                } else if state.kind == Kind::Directory {
                    to_do.push((path, calls, false));
                } else {
                    left += u64::from(fs::remove_file(&path).is_err());
                }
            }
        }
        match left {
            0 => Ok(Deletion::Whole),
            left => Ok(Deletion::Partial { left }),
        }
    }
}

/// An entry with all it holds.
fn count(path: &Path) -> u64 {
    let mut found = 0;
    let mut to_visit = vec![path.to_owned()];
    while let Some(path) = to_visit.pop() {
        found += 1;
        if state_of(&path).is_ok_and(|state| state.kind == Kind::Directory) {
            let below = names(&path).unwrap_or_default();
            to_visit.extend(below.into_iter().map(|name| path.join(name)));
        }
    }
    found
}

/// The tree of a folder, numbered as the disk does where it can.
fn scan(root: &Path) -> Tree {
    // Not the very last, which the tree keeps for itself.
    const ROOT_ID: u64 = u64::MAX - 1;
    let mut builder = TreeBuilder::new(ROOT_ID, b"root");
    let mut folders = vec![(root.to_owned(), ROOT_ID)];
    let mut invented = 0;
    while let Some((folder, parent_id)) = folders.pop() {
        for name in names(&folder).unwrap() {
            let path = folder.join(&name);
            let state = state_of(&path).unwrap();
            invented += 1;
            let file_id = if cfg!(unix) { state.file_id } else { invented };
            let flags = match state.kind {
                Kind::File => Flags::default(),
                Kind::Directory => Flags::DIRECTORY,
                Kind::Link => Flags::LINK,
            };
            builder.add(&Record {
                file_id,
                links: &[Link {
                    parent_id,
                    name: name.as_bytes(),
                }],
                logical: state.logical,
                allocated: state.logical,
                modified: state.modified,
                flags,
            });
            if state.kind == Kind::Directory {
                folders.push((path, file_id));
            }
        }
    }
    builder.finish()
}

struct NoLedger;

impl Ledger for NoLedger {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        Ok(Ticket(0))
    }

    fn settle(&mut self, _: Ticket, _: &gigasift_actions::Ending) -> io::Result<()> {
        Ok(())
    }
}

/// A temporary folder holding `work/old/{a, deep/b}` and `keep`.
fn disk() -> (TempDir, Folders) {
    let scanned = tempfile::tempdir().unwrap();
    let root = scanned.path().to_owned();
    fs::create_dir_all(root.join("work/old/deep")).unwrap();
    fs::write(root.join("work/old/a"), "first").unwrap();
    fs::write(root.join("work/old/deep/b"), "second").unwrap();
    fs::write(root.join("keep"), "kept").unwrap();
    let folders = Folders {
        root,
        bin: tempfile::tempdir().unwrap(),
        bin_off: false,
        moved: Cell::new(0),
    };
    (scanned, folders)
}

fn node(tree: &Tree, path: &str) -> NodeId {
    path.split('/').fold(tree.root(), |at, name| {
        let mut children = tree.children(at);
        let found = children.find(|&child| tree.name(child) == name.as_bytes());
        found.expect("not in the tree")
    })
}

fn no_check(_: &Item) -> Result<Prepared, Box<dyn Error + Send + Sync>> {
    Ok(Prepared::default())
}

fn recycle(folders: &Folders, tree: &Tree, chosen: &[&str]) -> Outcome<PathBuf> {
    let guard = Guard::new(tree, &[]).unwrap();
    let requests: Vec<Request> = chosen
        .iter()
        .map(|path| Request {
            node: node(tree, path),
            choice: Choice::Recycle,
        })
        .collect();
    let plan = Plan::new(&guard, &requests);
    let progress = Progress::default();
    run(&plan, folders, &mut no_check, &mut NoLedger, &progress)
}

fn free(folders: &Folders, outcome: Outcome<PathBuf>) -> (Vec<Status>, u64) {
    let progress = Progress::default();
    let freed = free_now(
        outcome.bin,
        Irrevocable::confirmed_by_user(),
        folders,
        &mut |_| Ok(()),
        &mut NoLedger,
        &progress,
    );
    let results = freed.results.into_iter().map(|freeing| freeing.status);
    (results.collect(), freed.freed)
}

#[test]
fn what_is_recycled_can_be_freed_right_away() {
    let (_scanned, folders) = disk();
    let tree = scan(&folders.root);

    let outcome = recycle(&folders, &tree, &["work/old", "keep"]);

    assert_eq!(outcome.in_bin, 15);
    assert!(!folders.root.join("work/old").exists());
    assert_eq!(names(folders.bin.path()).unwrap().len(), 2);
    let (results, freed) = free(&folders, outcome);
    assert!(matches!(results[..], [Status::Deleted, Status::Deleted]));
    assert_eq!(freed, 15);
    assert!(names(folders.bin.path()).unwrap().is_empty());
}

#[test]
fn what_changed_after_the_scan_stays() {
    let (_scanned, folders) = disk();
    let tree = scan(&folders.root);
    fs::write(folders.root.join("keep"), "written again").unwrap();
    fs::write(folders.root.join("work/old/deep/new"), "new").unwrap();

    let outcome = recycle(&folders, &tree, &["work/old", "keep"]);

    assert!(matches!(
        outcome.results[0].status,
        Status::Skipped(Skip::Unexpected)
    ));
    assert!(matches!(
        outcome.results[1].status,
        Status::Skipped(Skip::Changed)
    ));
    assert!(names(folders.bin.path()).unwrap().is_empty());
}

#[test]
fn what_changed_in_the_bin_is_not_freed() {
    let (_scanned, folders) = disk();
    let tree = scan(&folders.root);
    let outcome = recycle(&folders, &tree, &["work/old"]);
    let entry = outcome.bin.items()[0].receipt().unwrap().clone();
    fs::write(entry.join("deep/new"), "new").unwrap();

    let (results, freed) = free(&folders, outcome);

    assert!(matches!(
        results[..],
        [Status::Skipped(Skip::ContentChanged)]
    ));
    assert_eq!(freed, 0);
    assert!(entry.join("a").exists() && entry.join("deep/b").exists());
}

#[test]
fn what_the_bin_does_not_take_can_be_deleted_for_good() {
    let (_scanned, mut folders) = disk();
    folders.bin_off = true;
    let tree = scan(&folders.root);
    let outcome = recycle(&folders, &tree, &["work/old"]);
    assert_eq!(outcome.set_aside[0].why(), NoBin::Disabled);
    let guard = Guard::new(&tree, &[]).unwrap();

    let plan = review_set_aside(&guard, &outcome.set_aside, &folders);
    assert_eq!(plan.space(), 11);
    let progress = Progress::default();
    let deleted = delete_for_good(
        plan,
        Irrevocable::confirmed_by_user(),
        &folders,
        &mut no_check,
        &mut NoLedger,
        &progress,
    );

    assert!(matches!(deleted.results[0].status, Status::Deleted));
    assert!(!folders.root.join("work/old").exists());
    assert!(folders.root.join("keep").exists());
}

#[cfg(unix)]
#[test]
fn a_link_goes_and_its_target_stays() {
    let (_scanned, mut folders) = disk();
    folders.bin_off = true;
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("target"), "not chosen").unwrap();
    let link = folders.root.join("work/old/link");
    std::os::unix::fs::symlink(outside.path(), link).unwrap();
    let tree = scan(&folders.root);
    let outcome = recycle(&folders, &tree, &["work/old"]);
    let guard = Guard::new(&tree, &[]).unwrap();
    let plan = review_set_aside(&guard, &outcome.set_aside, &folders);

    let progress = Progress::default();
    delete_for_good(
        plan,
        Irrevocable::confirmed_by_user(),
        &folders,
        &mut no_check,
        &mut NoLedger,
        &progress,
    );

    assert!(!folders.root.join("work/old").exists());
    assert!(outside.path().join("target").exists());
}
