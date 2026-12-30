//! From the items of one volume to a tree in which they can be judged.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use unhoard_actions::{Choice, Guard, Place, Request, UnknownPlace};
use unhoard_core::scan::{Method, ScanError, ScanOutcome};
use unhoard_core::tree::Tree;
use unhoard_win::act::places::PlacesError;
use unhoard_win::locate::{Located, node};
use unhoard_win::scanner::{Target, method_for};
use unhoard_win::store::Opened;
use unhoard_win::volume::Volume;

use super::Desk;
use super::engine::Engine;
use crate::cli::scan::same_folder;
use crate::terminal::{Talk, watch};
use crate::words;

/// What is scanned, now and when it is looked at again.
pub struct Area {
    pub target: Target,
    /// Its folders are walked through if its index cannot be used, as nothing smaller holds the
    /// items.
    walks: bool,
}

impl Area {
    /// One that was already scanned, as a whole.
    pub fn of(target: Target) -> Self {
        Self {
            target,
            walks: true,
        }
    }
}

/// A disk or folder as it was just scanned, with what is needed to act on it.
pub struct Scanned<P> {
    pub area: Area,
    pub opened: Opened,
    pub places: Vec<Place>,
    pub platform: P,
}

impl<P> Scanned<P> {
    pub fn tree(&self) -> &Tree {
        &self.opened.outcome.tree
    }

    pub fn guard(&self) -> Result<Guard<'_>, Trouble> {
        Guard::new(self.tree(), &self.places).map_err(Trouble::Place)
    }

    /// Whether every name of a file here is known, so that what frees no space is not taken for
    /// free: only the index has the names outside the folders that were asked for.
    pub fn has_all_names(&self) -> bool {
        has_all_names(&self.opened.outcome)
    }
}

/// As [`Scanned::has_all_names`].
pub fn has_all_names(outcome: &ScanOutcome) -> bool {
    outcome.method == Method::FileIndex && outcome.unreadable == 0
}

/// Why nothing can be done with a disk or folder.
pub enum Trouble {
    Cancelled,
    /// The index of the volume cannot be used, which was found out before its folders were
    /// scanned instead.
    NoIndex(String),
    Scan(ScanError),
    Places(PlacesError),
    Platform(io::Error),
    Place(UnknownPlace),
}

impl Trouble {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Cancelled => words::CANCELLED_NAME,
            Self::NoIndex(_) | Self::Scan(_) => words::SCAN_FAILED_NAME,
            Self::Places(why) => words::places_error_name(why),
            Self::Platform(_) => words::UNSUPPORTED_PLACE_NAME,
            Self::Place(_) => words::SCAN_OUTDATED_NAME,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Self::Cancelled => words::unscanned(&ScanError::Cancelled),
            Self::NoIndex(why) => words::unscanned(&ScanError::Unsupported(why.clone())),
            Self::Scan(why) => words::unscanned(why),
            Self::Places(why) => words::places_error(why),
            Self::Platform(why) => words::no_platform(why),
            Self::Place(why) => why.to_string(),
        }
    }
}

/// An item in the tree, or where it was looked for in vain.
pub type Sought = Result<Request, PathBuf>;

/// The items of one volume, and the scan that has them.
pub struct Found<P> {
    pub scanned: Scanned<P>,
    pub items: Vec<Sought>,
}

/// Scans what is needed to act on the items: the whole volume if its index can be read, which is
/// faster than walking through folders, or else the folder around them.
pub fn scan_around<E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    located: Located,
    choice: Choice,
) -> Result<Found<E::Platform>, (Trouble, Vec<PathBuf>)> {
    let Located { root, items } = located;
    // Without the facts about the volume the folder can still be scanned.
    let volume = engine.volume_of(&root).ok();
    let whole = volume.and_then(|volume| {
        let items = below(&volume, &items)?;
        Some((volume, items))
    });
    let folder = |root| Area {
        target: Target::Folder(root),
        walks: true,
    };
    let (scanned, items) = match whole {
        Some((volume, spelled)) => {
            let around = same_folder(&root, &volume.root);
            let target = Target::Volume(volume);
            let indexed = engine.method_for(&target) == Method::FileIndex;
            if !indexed && !around {
                (scan(engine, desk, folder(root)), items)
            } else {
                if !indexed && method_for(&target, true) == Method::FileIndex {
                    desk.say(words::NOT_ELEVATED);
                }
                let whole = Area {
                    target,
                    walks: around,
                };
                match scan(engine, desk, whole) {
                    Err(Trouble::NoIndex(why)) => {
                        desk.say(&words::no_index(&why));
                        (scan(engine, desk, folder(root)), items)
                    }
                    scanned => (scanned, spelled),
                }
            }
        }
        None => (scan(engine, desk, folder(root)), items),
    };
    let scanned = match scanned {
        Ok(scanned) => scanned,
        Err(trouble) => return Err((trouble, items)),
    };
    let sought = items.into_iter().map(|item| {
        let node = node(scanned.tree(), &item).ok_or(item)?;
        Ok(Request { node, choice })
    });
    let items = sought.collect();
    Ok(Found { scanned, items })
}

/// The items as the tree of the whole volume spells them, if all are below its root as text. A
/// path that Windows is told to take as it is has a mark in front that the volume has not.
fn below(volume: &Volume, items: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let root = &volume.root;
    let marked = format!(r"\\?\{root}");
    let spelled = items.iter().map(|item| {
        let text = item.as_os_str().as_encoded_bytes();
        if text.starts_with(root.as_bytes()) {
            return Some(item.clone());
        }
        let mut path = OsString::from(root);
        path.push(item.strip_prefix(&marked).ok()?);
        Some(path.into())
    });
    spelled.collect()
}

/// Scans `area` as it is now, with its protected places. A volume whose index cannot be used is
/// not scanned at all, unless its folders may be walked through.
pub fn scan<E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    area: Area,
) -> Result<Scanned<E::Platform>, Trouble> {
    let mut opened = open(engine, desk, &area.target, false);
    if let (true, Err(Trouble::NoIndex(why))) = (area.walks, &opened) {
        desk.say(&words::no_index_for_all(why));
        opened = open(engine, desk, &area.target, true);
    }
    let opened = opened?;
    let root = match &area.target {
        Target::Volume(volume) => Path::new(&volume.root),
        Target::Folder(folder) => folder,
    };
    let tree = &opened.outcome.tree;
    let places = engine.protected_places(tree, root);
    let places = places.map_err(Trouble::Places)?.places;
    let platform = engine.platform(root, &opened.outcome);
    let platform = platform.map_err(Trouble::Platform)?;
    Ok(Scanned {
        area,
        opened,
        places,
        platform,
    })
}

/// The scan alone. [`Trouble::NoIndex`] comes before the folders are walked through, which can take
/// minutes for a whole volume; if it `walks`, they are.
fn open<E: Engine, T: Talk, O: Write, W: Write>(
    engine: &E,
    desk: &mut Desk<'_, T, O, W>,
    target: &Target,
    walks: bool,
) -> Result<Opened, Trouble> {
    let progress = (desk.progress)();
    let no_index = Arc::new(Mutex::new(None));
    let on_fallback = {
        let (progress, no_index) = (Arc::clone(&progress), Arc::clone(&no_index));
        move |why: &ScanError| {
            if !walks {
                *no_index.lock().unwrap_or_else(PoisonError::into_inner) = Some(why.to_string());
                progress.cancel();
            }
        }
    };
    let opened = watch(&progress, words::SCANNING, || {
        engine.open_unsaved(target, &progress, on_fallback)
    });
    let why = no_index.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(why) = why.clone() {
        return Err(Trouble::NoIndex(why));
    }
    opened.map_err(|error| match error {
        ScanError::Cancelled => Trouble::Cancelled,
        error => Trouble::Scan(error),
    })
}
