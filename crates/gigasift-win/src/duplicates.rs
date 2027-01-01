//! The search for duplicates as the command line and the window make it: where it looks, how
//! many files it reads at once, and what it keeps for the next one.

use std::io;
use std::iter::successors;
use std::num::NonZeroUsize;
use std::path::Path;

use gigasift_actions::Place;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::{Options, Report, Source, find};
use gigasift_rules::project_internals;

use crate::act::places::{PlacesError, protected_places};
use crate::act::{LeftOut, excluded_from_chosen_folder};
use crate::facts::folders_of_passage;
use crate::fingerprints::Fingerprints;
use crate::volume::{DriveKind, Volume, volume_of};

/// Files read at once from a disk that can serve them together.
const SOLID_STATE_READERS: NonZeroUsize = NonZeroUsize::new(4).unwrap();

/// Where a search looks in what was scanned.
pub struct Grounds {
    pub places: Vec<Place>,
    /// A search of a whole disk leaves the scanned folder out: whoever searches it must be told.
    pub left_out_place: bool,
    /// Copies that tools make inside projects are left out.
    pub internals_left_out: bool,
    excluded: Vec<NodeId>,
    transient: Vec<NodeId>,
    readers: NonZeroUsize,
}

/// Why nothing is searched.
#[derive(Debug)]
pub enum NotSearched {
    Places(PlacesError),
    LeftOut(LeftOut),
}

impl Grounds {
    /// Of `tree`, which was scanned from `root`.
    pub fn of(tree: &Tree, root: &Path) -> Result<Self, NotSearched> {
        let protected = protected_places(tree, root).map_err(NotSearched::Places)?;
        let chosen = excluded_from_chosen_folder(tree, &protected).map_err(NotSearched::LeftOut)?;
        // Copies that tools make inside projects are theirs, not the user's. The chosen folder
        // is searched whatever it is.
        let mut internals = project_internals(tree);
        internals.retain(|&node| node != tree.root());
        Ok(Self {
            places: protected.places,
            left_out_place: chosen.left_out_place,
            internals_left_out: !internals.is_empty(),
            excluded: [chosen.excluded, internals].concat(),
            transient: folders_of_passage(tree, root),
            readers: readers(volume_of(root).ok().as_ref()),
        })
    }

    /// Leaves `nodes` out too, with what they hold.
    pub fn leaving_out(mut self, nodes: &[NodeId]) -> Self {
        self.excluded.extend_from_slice(nodes);
        self
    }

    /// Whether `folder` is or lies in a place where nothing is searched.
    pub fn leaves_out(&self, tree: &Tree, folder: NodeId) -> bool {
        successors(Some(folder), |&node| tree.parent(node))
            .any(|node| self.excluded.contains(&node))
    }

    /// `unreadable` are the folders that the scan could not list completely.
    pub fn options<'a>(&'a self, unreadable: &'a [NodeId]) -> Options<'a> {
        Options {
            excluded: &self.excluded,
            unreadable,
            transient: &self.transient,
            readers: self.readers,
            ..Options::default()
        }
    }
}

/// Why what was learned could not be saved.
#[derive(Debug)]
pub enum Unsaved {
    /// Windows does not say where the data of programs is.
    NoFolder,
    Failed(io::Error),
}

/// How a search ended.
pub struct Searched {
    /// `None` if the search was stopped.
    pub report: Option<Report>,
    /// Whether there is something for the next search. Not on a disk whose file ids do not last.
    pub kept: bool,
    /// Why what was learned could not be saved.
    pub unsaved: Option<Unsaved>,
}

/// Searches with what earlier searches of the volume learned, and keeps what this one did,
/// also when it is stopped, if that is anything new.
pub fn search<S: Source>(
    tree: &Tree,
    source: &S,
    options: &Options<'_>,
    saved: Option<&Fingerprints>,
    volume_id: u64,
    progress: &Progress,
) -> Searched {
    let known = saved.map_or_else(Vec::new, |saved| saved.load(volume_id));
    let (report, learned) = match find(tree, source, options, &known, progress) {
        Ok(mut report) => {
            let learned = std::mem::take(&mut report.fingerprints);
            (Some(report), learned)
        }
        Err(cancelled) => (None, cancelled.fingerprints),
    };
    let unsaved = match saved {
        _ if learned == known => None,
        Some(saved) => saved.save(volume_id, &learned).err().map(Unsaved::Failed),
        None => Some(Unsaved::NoFolder),
    };
    Searched {
        report,
        // Nothing is saved for a volume without a number.
        kept: unsaved.is_none() && !learned.is_empty() && volume_id != 0,
        unsaved,
    }
}

/// One file at a time unless the disk is known to serve several as fast.
fn readers(volume: Option<&Volume>) -> NonZeroUsize {
    match volume {
        Some(volume) if volume.kind != DriveKind::Network && volume.rotational == Some(false) => {
            SOLID_STATE_READERS
        }
        _ => NonZeroUsize::MIN,
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    use gigasift_core::scan::{ScanOutcome, Scanner};
    use gigasift_dupes::Stamp;
    use tempfile::TempDir;

    use super::*;
    use crate::act::{DupeFile, DupeSource, WinPlatform};
    use crate::walk::WalkScanner;

    const MIB: usize = 1 << 20;

    /// A folder with a pair of 3 MiB, three files of 1 MiB and a file with no copy.
    fn files() -> TempDir {
        let folder = tempfile::tempdir().unwrap();
        let write = |name: &str, byte: u8, length: usize| {
            let path = folder.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![byte; length]).unwrap();
            // One date for all, so that age never says which copy to keep.
            let file = fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1 << 30))
                .unwrap();
        };
        write("big.bin", 1, 3 * MIB);
        write(r"deeper\big copy.bin", 1, 3 * MIB);
        for name in ["a.bin", "b.bin", "c.bin"] {
            write(name, 2, MIB);
        }
        write("alone.bin", 3, 2 * MIB);
        folder
    }

    fn scan(root: &Path) -> (ScanOutcome, WinPlatform) {
        let scanner = WalkScanner {
            root: root.to_path_buf(),
            threads: 2,
        };
        let outcome = scanner.scan(&Progress::default()).unwrap();
        let platform =
            WinPlatform::new(root, &outcome.tree, outcome.meta.volume_id, outcome.method).unwrap();
        (outcome, platform)
    }

    /// Cancels the search when it opens its file number `stop_at`.
    struct Stopping<'a> {
        source: DupeSource<'a>,
        opened: AtomicUsize,
        stop_at: usize,
        progress: &'a Progress,
    }

    impl Source for Stopping<'_> {
        type File = DupeFile;

        fn open(&self, node: NodeId) -> io::Result<DupeFile> {
            if self.opened.fetch_add(1, Ordering::Relaxed) + 1 == self.stop_at {
                self.progress.cancel();
            }
            self.source.open(node)
        }

        fn stamp(&self, file: &DupeFile) -> io::Result<Stamp> {
            self.source.stamp(file)
        }

        fn modified(&self, stamp: &Stamp) -> i64 {
            self.source.modified(stamp)
        }

        fn lasting_id(&self, file_id: u64) -> bool {
            self.source.lasting_id(file_id)
        }

        fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
            self.source.list(node)
        }

        fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
            self.source.has_extra_data(node)
        }
    }

    #[test]
    fn a_stopped_search_keeps_what_it_read_and_the_next_does_not_read_it_again() {
        let folder = files();
        let data = tempfile::tempdir().unwrap();
        let saved = Fingerprints {
            dir: data.path().join("Gigasift").join("fingerprints"),
        };
        let (outcome, platform) = scan(folder.path());
        let volume_id = outcome.meta.volume_id;
        let options = Options::default();
        let read_by = |saved: Option<&Fingerprints>| {
            let progress = Progress::default();
            let source = DupeSource::new(&platform, &outcome.tree);
            let searched = search(
                &outcome.tree,
                &source,
                &options,
                saved,
                volume_id,
                &progress,
            );
            assert_eq!(searched.report.unwrap().groups.len(), 2);
            (progress.bytes_done(), searched.kept)
        };
        let (from_nothing, _) = read_by(None);

        let progress = Progress::default();
        let stopping = Stopping {
            source: DupeSource::new(&platform, &outcome.tree),
            opened: AtomicUsize::new(0),
            stop_at: 4,
            progress: &progress,
        };
        let searched = search(
            &outcome.tree,
            &stopping,
            &options,
            Some(&saved),
            volume_id,
            &progress,
        );

        assert!(searched.report.is_none());
        assert!(searched.kept);
        assert!(searched.unsaved.is_none());
        assert!(!saved.load(volume_id).is_empty());
        let (resumed, _) = read_by(Some(&saved));
        assert!(resumed < from_nothing, "{resumed} of {from_nothing}");
        let (again, _) = read_by(Some(&saved));
        assert_eq!(again, 0);
    }

    #[test]
    fn a_search_that_learned_nothing_new_writes_nothing() {
        let folder = files();
        let data = tempfile::tempdir().unwrap();
        let saved = Fingerprints {
            dir: data.path().join("Gigasift").join("fingerprints"),
        };
        let (outcome, platform) = scan(folder.path());
        let volume_id = outcome.meta.volume_id;
        let source = DupeSource::new(&platform, &outcome.tree);
        let run = |min_size, saved: Option<&Fingerprints>| {
            let options = Options {
                min_size,
                ..Options::default()
            };
            let progress = Progress::default();
            search(
                &outcome.tree,
                &source,
                &options,
                saved,
                volume_id,
                &progress,
            )
        };
        let above_every_file = 100 * MIB as u64;

        // Nothing to compare: no file is made, and there is nothing to warn about.
        for saved in [Some(&saved), None] {
            let searched = run(above_every_file, saved);
            assert_eq!((searched.kept, searched.unsaved.is_none()), (false, true));
        }
        assert!(!saved.dir.exists());

        assert!(run(1, Some(&saved)).kept);
        let file = fs::read_dir(&saved.dir).unwrap().next().unwrap().unwrap();
        // Held so that it cannot be replaced: writing it again would fail.
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(file.path())
            .unwrap();
        for min_size in [1, above_every_file] {
            let searched = run(min_size, Some(&saved));
            assert_eq!(
                (searched.kept, searched.unsaved.is_none()),
                (true, true),
                "{min_size}"
            );
        }
        drop(held);
    }

    #[test]
    fn only_a_solid_state_disk_of_this_computer_is_read_four_files_at_a_time() {
        let volume = |kind, rotational| Volume {
            root: r"C:\".to_string(),
            label: String::new(),
            file_system: "NTFS".to_string(),
            volume_id: 1,
            total: 0,
            free: 0,
            kind,
            rotational,
        };
        let of = |kind, rotational| readers(Some(&volume(kind, rotational))).get();

        assert_eq!(of(DriveKind::Fixed, Some(false)), 4);
        assert_eq!(of(DriveKind::Removable, Some(false)), 4);
        assert_eq!(of(DriveKind::Fixed, Some(true)), 1);
        assert_eq!(of(DriveKind::Fixed, None), 1);
        assert_eq!(of(DriveKind::Network, Some(false)), 1);
        assert_eq!(readers(None).get(), 1);
    }
}
