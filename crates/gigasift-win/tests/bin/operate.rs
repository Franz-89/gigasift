//! `operate`, `free` and `delete_for_good`, as the program calls them, on the Bin of the virtual
//! disk. Their log is where `LOCALAPPDATA` says, which the script that makes the disks sets to
//! one of them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use gigasift_actions::{
    Action, Choice, Ending, Failure, Guard, Irrevocable, Item, Logged, NoBin, Outcome, Place,
    PlaceKind, Plan, Reason, Request, Skip, Status, Stop, read_journal,
};
use gigasift_app::shrink::ShrinkError;
use gigasift_core::change::{Change, OwnedLink, OwnedRecord};
use gigasift_core::record::Flags;
use gigasift_core::scan::{Progress, ScanOutcome, Scanner};
use gigasift_core::tree::{NodeId, Tree};
use gigasift_dupes::{Group, Options, find};
use gigasift_win::act::{
    Change as Asked, DupeSource, Receipt, Step, WinPlatform, Withheld, at, delete_for_good, free,
    journal_path, left_without_copy, misreport, operate, refuse_with, use_the_bin,
};
use gigasift_win::walk::WalkScanner;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE,
};

use super::*;
use crate::ci_disk::{expected, volume_name, windows_volume};
use crate::setup::make_old;

/// Refuses to go on if the log would be that of the person or of the runner.
pub(super) fn log_on_a_virtual_disk(disk: &Disk) {
    let data = PathBuf::from(expected("GIGASIFT_TEST_DATA"));
    // On exFAT the log is on a disk of its own, which the script names too.
    let mount: PathBuf = data.components().take(2).collect();
    let volume = volume_name(mount.to_str().unwrap()).unwrap();
    let made = expected("GIGASIFT_TEST_DATA_VOLUME");
    assert!(volume.eq_ignore_ascii_case(&made), "{volume} is not {made}");
    assert!(!volume.eq_ignore_ascii_case(&windows_volume()), "{volume}");
    assert!(disk.file_system == "exFAT" || data.starts_with(&disk.root));
    let log = journal_path().expect("a folder for the log");
    assert!(log.starts_with(&data), "{}", log.display());
}

fn scan(folder: &Path) -> ScanOutcome {
    let scanner = WalkScanner {
        root: folder.to_path_buf(),
        threads: 1,
    };
    scanner.scan(&Progress::default()).unwrap()
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn window_removal_moves_and_logs_the_reviewed_item() {
    use gigasift_app::host::{Host, ScanSignals, ScanTarget};
    use gigasift_app::removal::{RemovalConsent, RemovalMode};
    use gigasift_win::app_host::WinHost;

    let disk = Disk::new();
    log_on_a_virtual_disk(&disk);
    use_the_bin();
    let folder = disk.folder();
    let path = written(folder.join("window.txt"), 8192);
    let target = ScanTarget::Folder {
        path: folder.as_os_str().as_encoded_bytes().to_vec(),
    };
    let mut host = WinHost::with_store(None);
    let progress = Arc::new(Progress::default());
    let (fallback, _) = std::sync::mpsc::channel();
    let mut scan = host
        .open_scan(
            &target,
            ScanSignals {
                progress: Arc::clone(&progress),
                fallback,
            },
        )
        .unwrap();
    let tree = &scan.outcome.as_ref().unwrap().tree;
    let root = tree.name(tree.root()).to_vec();
    let request = Request {
        node: tree.children(tree.root()).next().unwrap(),
        choice: Choice::Recycle,
    };
    let result = host
        .remove(
            &mut scan,
            &[request],
            &[],
            RemovalMode::Recycle,
            progress,
            &mut |review| {
                assert_eq!(review.prepared.plan.items().len(), 1);
                Some(RemovalConsent::confirmed_by_user())
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            result.completed,
            result.undone,
            result.cancelled,
            result.journal_failed
        ),
        (1, 0, false, false)
    );
    assert_eq!(disk.fate(&[path]), Fate::in_bin(1));
    let history = read_journal(&journal_path().unwrap()).unwrap();
    let entries: Vec<_> = history
        .operations
        .iter()
        .filter(|entry| entry.path.first() == Some(&root))
        .collect();
    assert!(
        matches!(entries.as_slice(), [entry] if entry.path.last().unwrap() == b"window.txt" && matches!(entry.ending, Some(Ending::InBin)))
    );
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn window_compresses_and_brings_back_where_it_can() {
    use gigasift_actions::{InPlacePlan, Way};
    use gigasift_app::host::Host;

    let disk = Disk::new();
    let folder = disk.folder();
    let path = written(folder.join("words.txt"), 1 << 20);
    let content = fs::read(&path).unwrap();
    let mut window = Window::new(&disk, &folder);
    let Some(shrinker) = window.host.shrinker(&window.scan) else {
        assert_ne!(disk.file_system, "NTFS");
        return;
    };
    assert_eq!(disk.file_system, "NTFS");
    for way in [Way::Compress, Way::Decompress] {
        let shrinker = window.host.shrinker(&window.scan).unwrap();
        let scan = &window.scan;
        let tree = &scan.outcome.as_ref().unwrap().tree;
        let node = tree.children(tree.root()).next().unwrap();
        let places = shrinker.places(scan).unwrap();
        let plan = InPlacePlan::new(tree, &places, way, &[node]).unwrap();
        if way == Way::Compress {
            let item = &plan.items()[0];
            let expected = shrinker.expected(&plan, item, &Progress::default());
            assert!(expected.unwrap() < item.allocated / 2);
        }
        let progress = Progress::default();
        let outcome = shrinker.carry_out(scan, &plan, &progress).unwrap();
        assert!(outcome.stopped.is_none(), "{way:?}: {outcome:?}");
        let done = &outcome.results[0];
        let reached = progress.bytes_done();
        assert_eq!((done.files, reached), (1, 1 << 20), "{way:?}: {outcome:?}");
        assert_eq!(done.after < done.before, way == Way::Compress);
        assert_eq!(fs::read(&path).unwrap(), content);
        let logged = window.host.action_history().unwrap().operations;
        let last = logged.iter().max_by_key(|logged| logged.started).unwrap();
        assert!(matches!(last.ending, Some(Ending::Resized { .. })));
        let Window { host, target, scan } = &mut window;
        host.refresh_scan(target, scan, Window::signals()).unwrap();
    }
    // Of a scan that has been replaced nothing is done.
    let tree = &window.scan.outcome.as_ref().unwrap().tree;
    let node = tree.children(tree.root()).next().unwrap();
    let plan = InPlacePlan::new(tree, &[], Way::Compress, &[node]).unwrap();
    let gone = shrinker.carry_out(&window.scan, &plan, &Progress::default());
    assert_eq!(gone.unwrap_err(), ShrinkError::Changed);
}

/// The host of the window on a folder of the disk, as its worker calls it.
struct Window {
    host: gigasift_win::app_host::WinHost,
    target: gigasift_app::host::ScanTarget,
    scan: gigasift_app::host::OpenedScan,
}

impl Window {
    fn new(disk: &Disk, folder: &Path) -> Self {
        use gigasift_app::host::{Host, ScanTarget};

        log_on_a_virtual_disk(disk);
        use_the_bin();
        let target = ScanTarget::Folder {
            path: folder.as_os_str().as_encoded_bytes().to_vec(),
        };
        let mut host = gigasift_win::app_host::WinHost::with_store(None);
        let scan = host.open_scan(&target, Self::signals()).unwrap();
        Self { host, target, scan }
    }

    fn signals() -> gigasift_app::host::ScanSignals {
        gigasift_app::host::ScanSignals {
            progress: Arc::default(),
            fallback: std::sync::mpsc::channel().0,
        }
    }

    /// Moves a file to the Bin as an operation of its own, and refreshes as the worker does.
    fn remove(&mut self, name: &str) -> gigasift_app::removal::RemovalResult {
        self.act_on(name, gigasift_app::removal::RemovalMode::Recycle)
    }

    fn act_on(
        &mut self,
        name: &str,
        mode: gigasift_app::removal::RemovalMode,
    ) -> gigasift_app::removal::RemovalResult {
        use gigasift_app::host::Host;
        use gigasift_app::removal::RemovalConsent;

        let tree = &self.scan.outcome.as_ref().unwrap().tree;
        let node = tree
            .children(tree.root())
            .find(|&node| tree.name(node) == name.as_bytes())
            .unwrap();
        let request = Request {
            node,
            choice: Choice::Recycle,
        };
        let report = self
            .host
            .remove(
                &mut self.scan,
                &[request],
                &[],
                mode,
                Arc::default(),
                &mut |_| Some(RemovalConsent::confirmed_by_user()),
            )
            .unwrap()
            .unwrap();
        self.host
            .refresh_scan(&self.target, &mut self.scan, Self::signals())
            .unwrap();
        report
    }

    /// Says yes only to a list with that one name.
    fn follow_up(
        &mut self,
        follow_up: gigasift_app::removal::FollowUp,
        report: &mut gigasift_app::removal::RemovalResult,
        name: &str,
        consent: bool,
    ) -> bool {
        use gigasift_app::host::Host;
        use gigasift_app::removal::ReviewRow;

        let progress = Arc::default();
        let scan = &self.scan;
        self.host
            .follow_up(scan, follow_up, report, progress, &mut |details| {
                assert_eq!(details.actions, 1);
                assert!(matches!(&details.rows[..], [ReviewRow::Final(item)]
                        if item.path.last().unwrap() == name.as_bytes()));
                consent.then(Irrevocable::confirmed_by_user)
            })
            .unwrap()
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn window_frees_only_what_its_last_operation_moved() {
    use gigasift_app::removal::FollowUp::FreeFromBin;

    let disk = Disk::new();
    let folder = disk.folder();
    let earlier = written(folder.join("earlier.txt"), 8192);
    let last = written(folder.join("last.txt"), 8192);
    let mut window = Window::new(&disk, &folder);
    window.remove("earlier.txt");
    let mut report = window.remove("last.txt");
    let both = [earlier.clone(), last.clone()];
    assert_eq!(disk.fate(&both), Fate::in_bin(2));
    if disk.file_system == "exFAT" {
        // Its ids do not stay with the files: what is in the Bin cannot be known again for sure.
        assert_eq!((report.can_free, report.can_delete), (0, 0));
        return;
    }
    assert_eq!((report.can_free, report.can_delete), (1, 0));

    assert!(!window.follow_up(FreeFromBin, &mut report, "last.txt", false));
    assert_eq!(disk.fate(&both), Fate::in_bin(2));

    assert!(window.follow_up(FreeFromBin, &mut report, "last.txt", true));
    assert_eq!(disk.fate(&[earlier]), Fate::in_bin(1));
    assert_eq!(disk.fate(&[last]).gone, 1);
    assert_eq!((report.completed, report.undone, report.in_bin), (1, 0, 0));
    assert!(report.freed >= 8192 && !report.journal_failed);
    assert_eq!((report.can_free, report.can_delete), (0, 0));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn window_deletes_for_good_only_what_the_bin_refused() {
    use gigasift_app::removal::FollowUp::DeleteSetAside;

    let disk = Disk::new();
    let folder = disk.folder();
    let earlier = written(folder.join("earlier.txt"), 8192);
    let last = written(folder.join("last.txt"), 8192);
    let neighbour = written(folder.join("neighbour.txt"), 25);
    let mut window = Window::new(&disk, &folder);
    window.remove("earlier.txt");
    set_volume("NukeOnDelete", 1);
    let mut report = window.remove("last.txt");
    assert_eq!((report.can_free, report.can_delete), (0, 1));

    assert!(!window.follow_up(DeleteSetAside, &mut report, "last.txt", false));
    assert!(there(&last));

    assert!(window.follow_up(DeleteSetAside, &mut report, "last.txt", true));
    assert_eq!(disk.fate(&[last]).gone, 1);
    assert_eq!(disk.fate(&[earlier]), Fate::in_bin(1));
    assert!(there(&neighbour));
    assert_eq!((report.completed, report.undone, report.in_bin), (1, 0, 0));
    assert!(report.freed >= 8192 && !report.journal_failed);
    assert_eq!((report.can_free, report.can_delete), (0, 0));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn window_flow_moves_zips_and_frees_only_its_receipts() {
    use gigasift_app::removal::{FollowUp::FreeFromBin, RemovalMode};

    let disk = Disk::new();
    let folder = disk.folder();
    selection(&folder);
    let sentinel = written(folder.join("sentinel.txt"), 8192);
    let original = folder.join("zipped");
    let zip = folder.join("zipped.zip");
    let mut window = Window::new(&disk, &folder);
    window.remove("sentinel.txt");
    let mut report = window.act_on("zipped", RemovalMode::Zip);
    if disk.file_system == "exFAT" {
        // It keeps no time of the last change, so nothing is zipped there.
        assert_eq!((report.completed, report.can_free), (0, 0));
        assert!(there(&original) && !there(&zip));
        return;
    }
    assert_eq!((report.completed, report.undone), (1, 0));
    assert_eq!((report.can_free, report.can_delete), (1, 0));
    assert!(there(&zip) && !there(&original) && report.written > 0);
    let archived = snapshot(&zip);
    let in_bin = |path: &Path| {
        let entries = disk.entries().into_iter();
        entries
            .filter(|entry| entry.original == path.to_str().unwrap())
            .count()
    };
    assert_eq!((in_bin(&original), in_bin(&sentinel)), (1, 1));

    assert!(!window.follow_up(FreeFromBin, &mut report, "zipped", false));
    assert_eq!((in_bin(&original), in_bin(&sentinel)), (1, 1));

    assert!(window.follow_up(FreeFromBin, &mut report, "zipped", true));
    assert_eq!((in_bin(&original), in_bin(&sentinel)), (0, 1));
    assert!(snapshot(&zip) == archived);
    assert_eq!((report.can_free, report.in_bin), (0, 0));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_suggested_item_that_changed_or_is_open_stays() {
    use gigasift_app::host::Host;
    use gigasift_app::removal::{RemovalConsent, RemovalMode};
    use gigasift_app::settings::Limits;
    use gigasift_app::suggest::settle;
    use gigasift_rules::RuleId;

    let disk = Disk::new();
    let folder = disk.folder();
    let month = std::time::Duration::from_secs(60 * 86_400);
    let projects = ["changed", "open", "still"].map(|name| {
        let project = folder.join(name);
        let packages = project.join("node_modules");
        fs::create_dir_all(packages.join("left-pad")).unwrap();
        for file in ["package.json", "package-lock.json"] {
            written(project.join(file), 8192);
        }
        written(packages.join("left-pad").join("index.js"), 65_536)
    });
    let mut parts = vec![folder.clone()];
    while let Some(part) = parts.pop() {
        if part.is_dir() {
            parts.extend(
                fs::read_dir(&part)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        }
        let mut options = fs::OpenOptions::new();
        // `FILE_FLAG_BACKUP_SEMANTICS`, without which no folder is opened.
        let options = options.write(true).custom_flags(0x0200_0000);
        let then = std::time::SystemTime::now() - month;
        options.open(&part).unwrap().set_modified(then).unwrap();
    }

    let mut window = Window::new(&disk, &folder);
    let found = {
        let suggester = window.host.suggester();
        let facts = suggester
            .facts(&window.scan, Limits::default(), Arc::default())
            .unwrap();
        let tree = &window.scan.outcome.as_ref().unwrap().tree;
        settle(
            tree,
            |answers| facts.suggest(tree, answers),
            |nodes, until| facts.answers_in_use(tree, nodes, until),
            |question, until| facts.answer(tree, question, until, &Progress::default()),
            std::time::Instant::now,
            || false,
        )
        .unwrap()
    };
    let [suggestion] = &found.outcome.suggestions[..] else {
        panic!("{:?}", found.outcome.suggestions);
    };
    assert_eq!(suggestion.rule, RuleId::Regenerable);
    assert_eq!(suggestion.nodes.len(), 3);

    let [changed, open, still] = projects;
    fs::write(&changed, "newer").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&open)
        .unwrap();
    let requests: Vec<_> = suggestion
        .nodes
        .iter()
        .map(|&node| Request {
            node,
            choice: Choice::Recycle,
        })
        .collect();
    let report = window
        .host
        .remove(
            &mut window.scan,
            &requests,
            &[],
            RemovalMode::Recycle,
            Arc::default(),
            &mut |_| Some(RemovalConsent::confirmed_by_user()),
        )
        .unwrap()
        .unwrap();
    drop(held);
    assert_eq!((report.completed, report.undone), (1, 2));
    assert_eq!(fs::read(&changed).unwrap(), b"newer");
    assert_eq!(fs::read(&open).unwrap().len(), 65_536);
    let packages = still.ancestors().nth(2).unwrap().to_owned();
    assert!(!there(&packages) && there(packages.parent().unwrap()));
    assert_eq!(disk.fate(&[packages]), Fate::in_bin(1));
}

/// The window passes the groups that were chosen from, and the copy that is to stay is compared
/// again at the very last moment.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_copy_stays_if_the_one_to_keep_changed() {
    use gigasift_app::host::Host;
    use gigasift_app::removal::{RemovalConsent, RemovalMode};
    use gigasift_app::settings::Limits;

    let disk = Disk::new();
    let folder = disk.folder();
    for (size, names) in [(2, ["a1.bin", "a2.bin"]), (3, ["b1.bin", "b2.bin"])] {
        for name in names {
            written(folder.join(name), size << 20);
        }
    }
    let mut window = Window::new(&disk, &folder);
    let finder = window.host.finder();
    let progress = Progress::default();
    let found = finder
        .find(&window.scan, None, &Limits::default(), &progress)
        .unwrap();
    let groups = found.report.unwrap().groups;
    assert_eq!(groups.len(), 2);
    let tree = &window.scan.outcome.as_ref().unwrap().tree;
    let path = |node| folder.join(std::str::from_utf8(tree.name(node)).unwrap());
    let changed = groups
        .iter()
        .position(|group| path(group.keep).to_str().unwrap().contains("a"))
        .map(|at| (at, path(groups[at].keep)));
    let (at, keep) = changed.unwrap();
    let other = |group: &Group| {
        *group
            .members
            .iter()
            .find(|&&node| node != group.keep)
            .unwrap()
    };
    let requests: Vec<_> = groups
        .iter()
        .map(|group| Request {
            node: other(group),
            choice: Choice::Recycle,
        })
        .collect();
    let [stays, goes] = [at, 1 - at].map(|at| path(other(&groups[at])));
    let report = window
        .host
        .remove(
            &mut window.scan,
            &requests,
            &groups,
            RemovalMode::Recycle,
            Arc::default(),
            &mut |_| {
                // After the review was prepared.
                fs::write(&keep, "newer").unwrap();
                Some(RemovalConsent::confirmed_by_user())
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!((report.completed, report.undone), (1, 1));
    assert!(there(&stays) && !there(&goes));
    assert_eq!(disk.fate(&[goes]), Fate::in_bin(1));
}

/// A folder of the disk, scanned.
struct Scanned {
    folder: PathBuf,
    platform: WinPlatform,
    tree: Tree,
}

impl Scanned {
    /// Whoever has a [`Disk`] knows that it is the virtual one.
    fn new(disk: &Disk, folder: &Path) -> Self {
        log_on_a_virtual_disk(disk);
        use_the_bin();
        let scan = scan(folder);
        let volume = scan.meta.volume_id;
        Self {
            folder: folder.to_path_buf(),
            platform: WinPlatform::new(folder, &scan.tree, volume, scan.method).unwrap(),
            tree: scan.tree,
        }
    }

    fn node(&self, below: &str) -> NodeId {
        below.split('/').fold(self.tree.root(), |parent, name| {
            let mut children = self.tree.children(parent);
            children
                .find(|&child| self.tree.name(child) == name.as_bytes())
                .unwrap_or_else(|| panic!("{below}"))
        })
    }

    fn at(&self, below: &str) -> PathBuf {
        below
            .split('/')
            .fold(self.folder.clone(), |path, name| path.join(name))
    }

    /// The groups of files with one content.
    fn groups(&self) -> Vec<Group> {
        let source = DupeSource::new(&self.platform, &self.tree);
        let options = Options {
            min_size: 1,
            ..Options::default()
        };
        let progress = Progress::default();
        let report = find(&self.tree, &source, &options, &[], &progress).unwrap();
        report.groups
    }

    /// The member of the group of `file` that the finder would leave alone, and the other.
    fn kept_and_other<'n>(&self, groups: &[Group], files: [&'n str; 2]) -> (&'n str, &'n str) {
        let [first, second] = files.map(|file| self.node(file));
        let group = groups.iter().find(|group| {
            group.members.len() == 2
                && [first, second]
                    .iter()
                    .all(|node| group.members.contains(node))
        });
        match group.unwrap_or_else(|| panic!("{files:?}")).keep == second {
            true => (files[1], files[0]),
            false => (files[0], files[1]),
        }
    }

    /// That the tree is what a new scan finds, once the changes are applied and then what the
    /// outcome says is to be read again, which is `unsure` and no other, has been read.
    #[track_caller]
    fn assert_agrees(&mut self, outcome: &Outcome<Receipt>, unsure: &[&str]) {
        let left: BTreeSet<String> = outcome
            .rescan
            .iter()
            .map(|path| below(path).join("/"))
            .collect();
        assert_eq!(left, unsure.iter().map(|path| path.to_string()).collect());
        self.tree.apply(&outcome.changes);
        let fresh = scan(&self.folder).tree;
        let read = read_again(&self.tree, &fresh, &outcome.rescan);
        self.tree.apply(&read);
        assert_eq!(listing(&self.tree), listing(&fresh));
    }

    /// What the log says of the operations on this folder, by the path below it.
    fn logged(&self) -> Vec<(String, Logged)> {
        let history = read_journal(&journal_path().unwrap()).unwrap();
        assert_eq!(history.damaged, 0);
        let root = self.tree.name(self.tree.root());
        let operations = history.operations.into_iter();
        operations
            .filter(|logged| logged.path.first().is_some_and(|first| first == root))
            .map(|logged| (below(&logged.path).join("/"), logged))
            .collect()
    }
}

/// The names of a path, without that of the root.
fn below(path: &[Vec<u8>]) -> Vec<String> {
    let names = path.iter().skip(1);
    names
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect()
}

/// The node at these names below the root.
fn find_node(tree: &Tree, names: &[Vec<u8>]) -> Option<NodeId> {
    names.iter().try_fold(tree.root(), |parent, name| {
        let mut children = tree.children(parent);
        children.find(|&child| tree.name(child) == name)
    })
}

/// What `tree` must be told after reading again each of `paths`, as `fresh` has them.
fn read_again(tree: &Tree, fresh: &Tree, paths: &[Vec<Vec<u8>>]) -> Vec<Change> {
    let mut changes = Vec::new();
    // Ids for what the tree did not have.
    let mut unused = 1 << 62;
    for path in paths {
        let names = &path[1..];
        let (_, above) = names.split_last().expect("a path below the root");
        let parent = find_node(tree, above).expect("the folder of what is read again");
        let old = find_node(tree, names);
        let mut gone: Vec<NodeId> = old.into_iter().collect();
        while let Some(node) = gone.pop() {
            gone.extend(tree.children(node));
            changes.push(Change::Remove {
                file_id: tree.file_id(node),
            });
        }
        let new = find_node(fresh, names);
        let mut found: Vec<_> = new
            .into_iter()
            .map(|node| (node, tree.file_id(parent), old))
            .collect();
        while let Some((node, parent_id, old)) = found.pop() {
            let file_id = old.map_or_else(
                || {
                    unused += 1;
                    unused
                },
                |old| tree.file_id(old),
            );
            let own = fresh.own(node);
            changes.push(Change::Set(OwnedRecord {
                file_id,
                links: vec![OwnedLink {
                    parent_id,
                    name: fresh.name(node).to_vec(),
                }],
                logical: own.logical,
                allocated: own.allocated,
                modified: own.modified,
                flags: fresh.flags(node),
            }));
            found.extend(fresh.children(node).map(|child| (child, file_id, None)));
        }
    }
    changes
}

/// Of every entry below the root its flags, and of a file its size and date.
fn listing(tree: &Tree) -> BTreeMap<Vec<String>, (u16, u64, i64)> {
    let mut found = BTreeMap::new();
    let mut to_visit = vec![tree.root()];
    while let Some(node) = to_visit.pop() {
        to_visit.extend(tree.children(node));
        let path: Vec<Vec<u8>> = tree.path(node).iter().map(|name| name.to_vec()).collect();
        if node == tree.root() {
            continue;
        }
        let flags = tree.flags(node);
        let own = tree.own(node);
        let file = match flags.contains(Flags::DIRECTORY) {
            true => (0, 0),
            false => (own.logical, own.modified),
        };
        found.insert(below(&path), (flags.0, file.0, file.1));
    }
    found
}

/// Of what is at a path and below it, by the rest of the path: content, and when it was made and
/// last written.
pub(super) fn snapshot(path: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime, SystemTime)> {
    let mut found = BTreeMap::new();
    let mut to_do = vec![PathBuf::new()];
    while let Some(below) = to_do.pop() {
        let path = match below.as_os_str().is_empty() {
            true => path.to_path_buf(),
            false => path.join(&below),
        };
        let data = fs::symlink_metadata(&path).unwrap();
        let mut bytes = Vec::new();
        if data.is_dir() {
            let entries = fs::read_dir(&path).unwrap();
            to_do.extend(entries.map(|entry| below.join(entry.unwrap().file_name())));
        } else {
            bytes = fs::read(&path).unwrap();
        }
        let times = (data.created().unwrap(), data.modified().unwrap());
        found.insert(below, (bytes, times.0, times.1));
    }
    found
}

/// The Bin, by path: the content of each file.
fn bin_now(disk: &Disk) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut to_do = vec![disk.bin()];
    while let Some(path) = to_do.pop() {
        if path.is_dir() {
            let entries = fs::read_dir(&path).unwrap();
            to_do.extend(entries.map(|entry| entry.unwrap().path()));
            found.insert(path, Vec::new());
        } else {
            let bytes = fs::read(&path).unwrap();
            found.insert(path, bytes);
        }
    }
    found
}

/// Writes a file of `size` bytes made of its own name, written an hour ago.
pub(super) fn written(path: PathBuf, size: usize) -> PathBuf {
    let name = path.file_name().unwrap().to_str().unwrap();
    let bytes: Vec<u8> = name.bytes().cycle().take(size).collect();
    fs::write(&path, bytes).unwrap();
    make_old(&path);
    path
}

/// The files and folders of a mixed selection.
fn selection(folder: &Path) {
    written(folder.join("single.txt"), 100_000);
    let full = directory(folder.join("folder"));
    written(full.join("one.txt"), 100_000);
    written(directory(full.join("inner")).join("two.txt"), 20);
    let zipped = directory(folder.join("zipped"));
    written(zipped.join("three.txt"), 100_000);
    written(directory(zipped.join("inner")).join("four.txt"), 40);
    // Two pairs of files with one content each.
    for (pair, size) in [(b'a', 70_000), (b'b', 80_000)] {
        for number in [1, 2] {
            let file = folder.join(format!("{}{number}.bin", char::from(pair)));
            fs::write(&file, vec![pair; size]).unwrap();
            make_old(&file);
        }
    }
}

fn status<'o>(plan: &Plan<'_>, outcome: &'o Outcome<Receipt>, node: NodeId) -> &'o Status {
    let index = plan.items().iter().position(|item| item.node == node);
    &outcome.results[index.expect("not in the plan")].status
}

/// How the log says an item ended.
fn recorded(ending: &Ending) -> &'static str {
    match ending {
        Ending::InBin => "in the Bin",
        Ending::Deleted => "deleted",
        Ending::Skipped(Skip::Changed) => "changed",
        Ending::Skipped(Skip::Refused(_)) => "refused",
        Ending::Skipped(Skip::NoReceipt) => "no receipt",
        Ending::SetAside(_) => "set aside",
        _ => panic!("{ending:?}"),
    }
}

/// Of each entry of the log, the path, what was to be done and how it ended.
fn entries_of(logged: &[(String, Logged)]) -> Vec<(String, Action, &'static str)> {
    let entries = logged.iter().map(|(path, logged)| {
        assert!(logged.ended.is_some(), "{path}");
        let ending = logged.ending.as_ref().expect("an ending");
        (path.clone(), logged.action, recorded(ending))
    });
    entries.collect()
}

#[track_caller]
fn withheld(status: &Status) -> &Withheld {
    let Status::Skipped(Skip::Refused(error)) = status else {
        panic!("{status:?}");
    };
    error.downcast_ref().expect("a reason of the check")
}

/// File, folder, folder to zip, duplicates, a protected place and items changed since the scan:
/// what is carried out, the tree, the log, and what is then freed. exFAT keeps no time of the
/// last change and no lasting ids: nothing is zipped there and nothing freed.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_mixed_selection_is_carried_out_logged_and_freed() {
    let disk = Disk::new();
    let folder = disk.folder();
    selection(&folder);
    let locked = directory(folder.join("locked"));
    written(locked.join("kept.txt"), 10);
    written(folder.join("changed.txt"), 30);
    written(folder.join("neighbour.txt"), 25);
    // One of the Bin that is not of this operation.
    let older = written(folder.join("older.txt"), 50);
    recycle(&older, USUAL, "refuse");
    assert!(!there(&older));

    let mut scanned = Scanned::new(&disk, &folder);
    let groups = scanned.groups();
    let (a_kept, a) = scanned.kept_and_other(&groups, ["a1.bin", "a2.bin"]);
    let (b_kept, b) = scanned.kept_and_other(&groups, ["b1.bin", "b2.bin"]);
    fs::write(scanned.at("changed.txt"), "another length altogether").unwrap();
    // Same length and date: only reading it tells.
    let copy = scanned.at(b_kept);
    let date = fs::metadata(&copy).unwrap().modified().unwrap();
    fs::write(&copy, vec![b'x'; 80_000]).unwrap();
    let writable = OpenOptions::new().write(true).open(&copy).unwrap();
    writable.set_modified(date).unwrap();
    drop(writable);

    let chosen = [
        "single.txt",
        "folder",
        "zipped",
        a,
        b,
        "locked",
        "changed.txt",
    ];
    let requests: Vec<_> = chosen
        .iter()
        .map(|&path| Request {
            node: scanned.node(path),
            choice: match path {
                "zipped" => Choice::Zip { archive: 1_000 },
                _ => Choice::Recycle,
            },
        })
        .collect();
    let place = Place {
        node: scanned.node("locked"),
        kind: PlaceKind::Locked,
    };
    let guard = Guard::new(&scanned.tree, &[place]).unwrap();
    let plan = Plan::new(&guard, &requests);
    let refused: Vec<_> = plan.refused().iter().map(|refused| refused.node).collect();
    assert_eq!(refused, [scanned.node("locked")]);
    assert!(matches!(plan.refused()[0].reason, Reason::Guard(_)));
    assert_eq!(plan.items().len(), 6);
    assert!(
        left_without_copy(&scanned.platform, &plan, &groups)
            .unwrap()
            .is_empty()
    );

    let before: BTreeMap<_, _> = chosen
        .map(|path| (path, snapshot(&scanned.at(path))))
        .into();
    // What is not to be touched: the copies that stay, a neighbour, and the older entry of the
    // Bin.
    let entry = disk.entries().into_iter();
    let mut entry = entry.filter(|entry| entry.original == older.to_str().unwrap());
    let entry = entry.next().expect("the older entry");
    let untouched: Vec<_> = [
        scanned.at(a_kept),
        scanned.at(b_kept),
        scanned.at("neighbour.txt"),
        entry.card,
        entry.content,
    ]
    .map(|path| (snapshot(&path), path))
    .into();
    let assert_untouched = || {
        for (before, path) in &untouched {
            assert!(snapshot(path) == *before, "{}", path.display());
        }
    };

    let operated = operate(&scanned.platform, &plan, &groups, &Progress::default()).unwrap();
    let outcome = operated.outcome();

    let exfat = disk.file_system == "exFAT";
    assert!(outcome.stopped.is_none());
    let moved = |path| matches!(status(&plan, outcome, scanned.node(path)), Status::InBin);
    for path in ["single.txt", "folder", a] {
        assert!(moved(path), "{path}: {:?}", outcome.results);
        assert!(!there(&scanned.at(path)), "{path}");
    }
    let changed = status(&plan, outcome, scanned.node("changed.txt"));
    assert!(
        matches!(changed, Status::Skipped(Skip::Changed)),
        "{changed:?}"
    );
    let copy_differs = withheld(status(&plan, outcome, scanned.node(b)));
    assert!(
        matches!(copy_differs, Withheld::Kept(_)),
        "{copy_differs:?}"
    );
    let archive = operated.archive(&scanned.tree.path(scanned.node("zipped")));
    let zipped = scanned.at("zipped.zip");
    if exfat {
        let why = withheld(status(&plan, outcome, scanned.node("zipped")));
        assert!(matches!(why, Withheld::Unverifiable(_)), "{why:?}");
        assert!(snapshot(&scanned.at("zipped")) == before["zipped"]);
        assert_eq!((archive, there(&zipped)), (None, false));
    } else {
        assert!(moved("zipped"), "{:?}", outcome.results);
        assert_eq!(archive.as_ref(), Some(&zipped));
        assert!(there(&zipped) && !there(&scanned.at("zipped")));
    }
    let archived = (!exfat).then(|| snapshot(&zipped));
    let assert_left = || {
        for path in [b, "locked", "changed.txt"] {
            assert!(snapshot(&scanned.at(path)) == before[path], "{path}");
        }
        assert!((!exfat).then(|| snapshot(&zipped)) == archived);
        assert_untouched();
    };
    assert_left();

    // Every item of the plan, and how it ended.
    let ran: Vec<_> = plan
        .items()
        .iter()
        .map(|item| {
            let names = scanned.tree.path(item.node);
            let names: Vec<_> = names.iter().map(|name| name.to_vec()).collect();
            let path = below(&names).join("/");
            let ending = match path.as_str() {
                "changed.txt" => "changed",
                "zipped" if exfat => "refused",
                other if other == b => "refused",
                _ => "in the Bin",
            };
            (path, item.action, ending)
        })
        .collect();
    assert_eq!(entries_of(&scanned.logged()), ran);

    let receipts = outcome.bin.items().iter();
    let found_again: Vec<_> = receipts.map(|item| item.receipt().is_some()).collect();
    let in_bin = if exfat { 3 } else { 4 };
    assert_eq!(found_again, vec![!exfat; in_bin]);
    let after = bin_now(&disk);

    // By a platform of another folder nothing is freed.
    let other = disk.folder();
    written(other.join("other.txt"), 10);
    let other = Scanned::new(&disk, &other);
    let consent = Irrevocable::confirmed_by_user();
    let refused = free(&other.platform, operated, consent, &Progress::default());
    let Some(Stop::Ledger { error, .. }) = &refused.stopped else {
        panic!("{:?}", refused.stopped);
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    assert_eq!(refused.freed, 0);
    assert!(bin_now(&disk) == after);
    assert_eq!(scanned.logged().len(), ran.len());

    let consent = Irrevocable::confirmed_by_user();
    let released = free(
        &scanned.platform,
        refused.left,
        consent,
        &Progress::default(),
    );

    assert_eq!(released.results.len(), in_bin);
    assert!(released.stopped.is_none());
    assert!(released.lacking.is_empty(), "{:?}", released.lacking);
    let outcome = released.left.outcome();
    if exfat {
        for freeing in &released.results {
            assert!(
                matches!(freeing.status, Status::Skipped(Skip::NoReceipt)),
                "{freeing:?}"
            );
        }
        assert_eq!(released.freed, 0);
        assert!(bin_now(&disk) == after);
        assert_eq!(outcome.bin.items().len(), in_bin);
        assert!(outcome.in_bin >= 270_000, "{}", outcome.in_bin);
    } else {
        for freeing in &released.results {
            assert!(matches!(freeing.status, Status::Deleted), "{freeing:?}");
        }
        assert!(released.freed >= 300_000, "{}", released.freed);
        assert!(outcome.bin.items().is_empty());
        assert_eq!(outcome.in_bin, 0);
        // Only the older entry is there.
        let originals: Vec<_> = disk
            .entries()
            .into_iter()
            .map(|entry| entry.original)
            .collect();
        assert_eq!(originals, [older.to_str().unwrap()]);
    }
    assert_left();
    for path in ["single.txt", "folder", a] {
        assert!(!there(&scanned.at(path)), "{path}");
    }
    // One entry for each item that was in the Bin, after those of the operation.
    let ending = if exfat { "no receipt" } else { "deleted" };
    let freed: Vec<_> = ran
        .iter()
        .filter(|(_, _, ran)| *ran == "in the Bin")
        .map(|(path, _, _)| (path.clone(), Action::DeleteFromBin, ending))
        .collect();
    let logged = scanned.logged();
    assert_eq!(entries_of(&logged[..ran.len()]), ran);
    assert_eq!(entries_of(&logged[ran.len()..]), freed);
    drop((plan, guard));
    let unsure: &[&str] = match exfat {
        true => &[b_kept, "changed.txt"],
        false => &[b_kept, "changed.txt", "zipped.zip"],
    };
    scanned.assert_agrees(outcome, unsure);
}

/// What a file system still writes of an archive after it was noted would keep its folder in the
/// Bin.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn an_archive_is_known_again_when_its_folder_is_freed() {
    const FOLDERS: usize = 20;
    const ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let disk = Disk::new();
    if disk.file_system == "exFAT" {
        // No archive is made there.
        return;
    }
    let folder = disk.folder();
    let mut moved = [0; 3];
    for number in 0..FOLDERS {
        let from = folder.join(format!("{number}.partial"));
        let writer = OpenOptions::new()
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .create_new(true)
            .open(&from);
        let mut writer = writer.unwrap();
        writer.write_all(&[7; 100_000]).unwrap();
        writer.sync_all().unwrap();
        drop(writer);
        let renaming = hold(&from, GENERIC_READ | DELETE, FILE_SHARE_READ).unwrap();
        let to = folder.join(format!("{number}.named"));
        let platform = gigasift_win::act::ArchivePlatform;
        gigasift_archive::Platform::rename_new(&platform, &renaming, &from, &to).unwrap();
        let dates = |file: &File| {
            let mut info = FILE_BASIC_INFO::default();
            let size = size_of_val(&info) as u32;
            // SAFETY: the handle is open, and the class fills this type.
            let told = unsafe {
                GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileBasicInfo,
                    (&raw mut info).cast(),
                    size,
                )
            };
            assert_ne!(told, 0, "{}", io::Error::last_os_error());
            (info.LastWriteTime, info.ChangeTime)
        };
        let by_renaming = dates(&renaming);
        let beside = hold(&to, FILE_READ_ATTRIBUTES, ALL).unwrap();
        let by_another = dates(&beside);
        drop(renaming);
        let once_closed = dates(&beside);
        drop(beside);
        let opened_again = dates(&hold(&to, FILE_READ_ATTRIBUTES, ALL).unwrap());
        let seen = [by_renaming, by_another, once_closed, opened_again];
        for (count, pair) in moved.iter_mut().zip(seen.windows(2)) {
            *count += usize::from(pair[0] != pair[1]);
        }
    }
    disk.fact(format!(
        "dates of a renamed file, of {FOLDERS} told differently by another handle, once the \
         renaming one is closed, when opened again: {moved:?}"
    ));

    let folder = disk.folder();
    let names: Vec<_> = (0..FOLDERS).map(|number| number.to_string()).collect();
    for name in &names {
        written(directory(folder.join(name)).join("a.txt"), 10_000);
    }
    let scanned = Scanned::new(&disk, &folder);
    let request = |name: &String| Request {
        node: scanned.node(name),
        choice: Choice::Zip { archive: 1_000 },
    };
    let requests: Vec<_> = names.iter().map(request).collect();
    let guard = Guard::new(&scanned.tree, &[]).unwrap();
    let plan = Plan::new(&guard, &requests);
    let progress = Progress::default();
    let operated = operate(&scanned.platform, &plan, &[], &progress).unwrap();
    assert_eq!(operated.outcome().bin.items().len(), FOLDERS);

    let consent = Irrevocable::confirmed_by_user();
    let released = free(&scanned.platform, operated, consent, &progress);

    let stayed: Vec<_> = released
        .results
        .iter()
        .filter(|freeing| !matches!(freeing.status, Status::Deleted))
        .collect();
    assert!(
        stayed.is_empty(),
        "{} of {FOLDERS}: {stayed:?}",
        stayed.len()
    );
}

/// One item of each kind, moved by `operate` and restored by Windows, is as it was.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_is_restored_is_as_it_was() {
    let disk = Disk::new();
    let folder = disk.folder();
    selection(&folder);
    let scanned = Scanned::new(&disk, &folder);
    let groups = scanned.groups();
    let (_, a) = scanned.kept_and_other(&groups, ["a1.bin", "a2.bin"]);
    let mut chosen = vec!["single.txt", "folder", a];
    // Nothing is zipped where the disk keeps no time of the last change.
    if disk.file_system != "exFAT" {
        chosen.push("zipped");
    }
    let requests: Vec<_> = chosen
        .iter()
        .map(|&path| Request {
            node: scanned.node(path),
            choice: match path {
                "zipped" => Choice::Zip { archive: 1_000 },
                _ => Choice::Recycle,
            },
        })
        .collect();
    let guard = Guard::new(&scanned.tree, &[]).unwrap();
    let plan = Plan::new(&guard, &requests);
    let before: Vec<_> = chosen
        .iter()
        .map(|path| snapshot(&scanned.at(path)))
        .collect();

    let operated = operate(&scanned.platform, &plan, &groups, &Progress::default()).unwrap();

    for (path, before) in chosen.iter().zip(&before) {
        let item = scanned.at(path);
        assert!(!there(&item), "{path}: {:?}", operated.outcome().results);
        let mut entries = disk.entries().into_iter();
        let entry = entries
            .find(|entry| entry.original == item.to_str().unwrap())
            .expect("no entry");
        assert!(restore(&entry.content), "{path}");
        assert!(snapshot(&item) == *before, "{path}");
    }
}

/// Cancelled while the first item is on its way to the Bin: that one is moved, no other.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn cancelled_halfway_the_rest_stays() {
    let disk = Disk::new();
    let folder = disk.folder();
    selection(&folder);
    let mut scanned = Scanned::new(&disk, &folder);
    let chosen = ["single.txt", "folder", "a1.bin"];
    let requests = chosen.map(|path| Request {
        node: scanned.node(path),
        choice: Choice::Recycle,
    });
    let guard = Guard::new(&scanned.tree, &[]).unwrap();
    let plan = Plan::new(&guard, &requests);
    let before = chosen.map(|path| snapshot(&scanned.at(path)));
    let progress = Arc::new(Progress::default());
    let cancel = Arc::clone(&progress);
    at(Step::CardWritten, move || cancel.cancel());

    let operated = operate(&scanned.platform, &plan, &[], &progress).unwrap();

    let outcome = operated.outcome();
    let mut moved = 0;
    for (path, before) in chosen.iter().zip(&before) {
        match status(&plan, outcome, scanned.node(path)) {
            Status::InBin => {
                moved += 1;
                assert!(!there(&scanned.at(path)), "{path}");
            }
            Status::NotReached | Status::Skipped(Skip::Cancelled) => {
                assert!(snapshot(&scanned.at(path)) == *before, "{path}");
            }
            other => panic!("{path}: {other:?}"),
        }
    }
    assert_eq!(moved, 1, "{:?}", outcome.results);
    assert!(
        matches!(outcome.stopped, Some(Stop::Cancelled)),
        "{:?}",
        outcome.stopped
    );
    assert!(matches!(outcome.results[0].status, Status::InBin));
    for done in &outcome.results[1..] {
        assert!(matches!(done.status, Status::NotReached), "{done:?}");
    }
    assert_eq!(disk.entries().len(), 1);
    // Only the item that was begun is written down.
    let first = scanned.tree.path(plan.items()[0].node);
    let first: Vec<_> = first.iter().map(|name| name.to_vec()).collect();
    let entry = (below(&first).join("/"), Action::Recycle, "in the Bin");
    assert_eq!(entries_of(&scanned.logged()), [entry]);
    drop((plan, guard));
    scanned.assert_agrees(outcome, &[]);
}

/// A file in use and one to which access is denied are told so only while they are where they
/// were.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_move_that_was_carried_out_is_never_told_as_in_use_or_denied() {
    let disk = Disk::new();
    let refusals = [
        (ERROR_ACCESS_DENIED, Failure::Denied),
        (ERROR_SHARING_VIOLATION, Failure::InUse),
    ];
    for (code, told) in refusals {
        for carried_out in [false, true] {
            let folder = disk.folder();
            selection(&folder);
            let scanned = Scanned::new(&disk, &folder);
            let request = Request {
                node: scanned.node("a1.bin"),
                choice: Choice::Recycle,
            };
            let guard = Guard::new(&scanned.tree, &[]).unwrap();
            let plan = Plan::new(&guard, &[request]);
            let refused = match carried_out {
                true => misreport(Asked::Move, 1, code),
                false => refuse_with(Asked::Move, 1, code),
            };

            let progress = Progress::default();
            let operated = operate(&scanned.platform, &plan, &[], &progress).unwrap();
            drop(refused);

            let status = &operated.outcome().results[0].status;
            match carried_out {
                true => assert!(matches!(status, Status::InBin), "{code}: {status:?}"),
                false => assert!(
                    matches!(status, Status::Failed(why) if *why == told),
                    "{code}: {status:?}"
                ),
            }
            assert_eq!(there(&scanned.at("a1.bin")), !carried_out, "{code}");
        }
    }
}

/// Every file and folder of the raw folder of the Bin, whether or not Windows would show it.
fn bin_raw(disk: &Disk) -> BTreeMap<PathBuf, Vec<u8>> {
    match disk.bin().is_dir() {
        true => bin_now(disk),
        false => BTreeMap::new(),
    }
}

/// The path of each item below the root, in the order of the items.
fn paths(tree: &Tree, items: &[Item]) -> Vec<String> {
    let path = |item: &Item| {
        let names = tree.path(item.node);
        let names: Vec<_> = names.iter().map(|name| name.to_vec()).collect();
        below(&names).join("/")
    };
    items.iter().map(path).collect()
}

/// What the log is to say of each path, one way and the other.
fn entries(
    paths: &[String],
    action: Action,
    ending: &'static str,
) -> Vec<(String, Action, &'static str)> {
    let entry = |path: &String| (path.clone(), action, ending);
    paths.iter().map(entry).collect()
}

/// With the Bin of the volume off, a file, a folder and a duplicate are set aside whole,
/// reviewed again and deleted for good, beside what is protected and what was not chosen.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_the_bin_is_off_for_is_set_aside_and_deleted_for_good() {
    let disk = Disk::new();
    let folder = disk.folder();
    selection(&folder);
    let locked = directory(folder.join("locked"));
    written(locked.join("kept.txt"), 10);
    written(folder.join("neighbour.txt"), 25);
    set_volume("NukeOnDelete", 1);
    let mut scanned = Scanned::new(&disk, &folder);
    let groups = scanned.groups();
    let (a_kept, a) = scanned.kept_and_other(&groups, ["a1.bin", "a2.bin"]);

    let chosen = ["single.txt", "folder", a];
    let requests: Vec<_> = chosen
        .iter()
        .chain(&["locked"])
        .map(|&path| Request {
            node: scanned.node(path),
            choice: Choice::Recycle,
        })
        .collect();
    let place = Place {
        node: scanned.node("locked"),
        kind: PlaceKind::Locked,
    };
    let guard = Guard::new(&scanned.tree, &[place]).unwrap();
    let plan = Plan::new(&guard, &requests);
    assert_eq!(plan.refused().len(), 1);
    let untouched: Vec<_> = [a_kept, "locked", "neighbour.txt"]
        .map(|path| (snapshot(&scanned.at(path)), scanned.at(path)))
        .into();
    let assert_untouched = || {
        for (before, path) in &untouched {
            assert!(snapshot(path) == *before, "{}", path.display());
        }
    };
    let before: BTreeMap<_, _> = chosen
        .map(|path| (path, snapshot(&scanned.at(path))))
        .into();

    let bin = bin_raw(&disk);

    let first = operate(&scanned.platform, &plan, &groups, &Progress::default()).unwrap();

    for done in &first.outcome().results {
        assert!(
            matches!(done.status, Status::SetAside(NoBin::Disabled)),
            "{done:?}"
        );
    }
    for path in chosen {
        assert!(snapshot(&scanned.at(path)) == before[path], "{path}");
    }
    assert!(disk.entries().is_empty());
    assert!(first.outcome().changes.is_empty() && first.outcome().rescan.is_empty());
    let moved = paths(&scanned.tree, plan.items());
    drop((plan, guard));

    let place = Place {
        node: scanned.node("locked"),
        kind: PlaceKind::Locked,
    };
    let guard = Guard::new(&scanned.tree, &[place]).unwrap();
    let all: Vec<usize> = (0..first.outcome().set_aside.len()).collect();
    let second = first
        .review_again(&guard, &scanned.platform, &all, &Progress::default())
        .unwrap();
    assert!(second.plan().lost().is_empty() && second.plan().refused().is_empty());
    assert!(second.left_without_copy().is_empty());
    let deleted = paths(&scanned.tree, second.plan().items());
    let mut listed = deleted.clone();
    listed.sort();
    let mut expected = chosen.map(str::to_owned);
    expected.sort();
    assert_eq!(listed, expected);

    let consent = Irrevocable::confirmed_by_user();
    let progress = Progress::default();
    let done = delete_for_good(&scanned.platform, second, consent, &progress).unwrap();

    assert!(done.stopped.is_none(), "{:?}", done.stopped);
    for item in &done.results {
        assert!(matches!(item.status, Status::Deleted), "{item:?}");
    }
    for path in chosen {
        assert!(!there(&scanned.at(path)), "{path}");
    }
    assert_untouched();
    assert!(disk.entries().is_empty());
    assert_eq!(
        bin_raw(&disk).keys().collect::<Vec<_>>(),
        bin.keys().collect::<Vec<_>>()
    );
    assert!(bin_raw(&disk) == bin, "the Bin was written to");
    assert!(done.freed >= 270_000, "{}", done.freed);
    let mut logged = entries(&moved, Action::Recycle, "set aside");
    logged.extend(entries(&deleted, Action::DeleteForGood, "deleted"));
    assert_eq!(entries_of(&scanned.logged()), logged);
    drop(guard);
    scanned.assert_agrees(&done, &[]);
}

/// Two folders with the only two copies of a file, each set aside by an operation of its own and
/// reviewed before either is deleted: the second to go stays.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn of_two_operations_the_second_does_not_delete_the_last_copy() {
    let disk = Disk::new();
    let folder = disk.folder();
    for name in ["p", "q"] {
        let inside = directory(folder.join(name));
        written(inside.join("copy.bin"), 5_000);
        fs::write(inside.join("own.txt"), format!("only in {name}")).unwrap();
    }
    set_volume("NukeOnDelete", 1);
    let scanned = Scanned::new(&disk, &folder);
    let groups = scanned.groups();
    let copies = ["p/copy.bin", "q/copy.bin"].map(|path| scanned.node(path));
    assert!(
        groups
            .iter()
            .any(|group| copies.iter().all(|copy| group.members.contains(copy)))
    );
    let guard = Guard::new(&scanned.tree, &[]).unwrap();
    let progress = Progress::default();
    let bin = bin_raw(&disk);
    let operations = ["p", "q"].map(|name| {
        let request = Request {
            node: scanned.node(name),
            choice: Choice::Recycle,
        };
        let plan = Plan::new(&guard, &[request]);
        assert!(
            left_without_copy(&scanned.platform, &plan, &groups)
                .unwrap()
                .is_empty()
        );
        let operated = operate(&scanned.platform, &plan, &groups, &progress).unwrap();
        let status = &operated.outcome().results[0].status;
        assert!(
            matches!(status, Status::SetAside(NoBin::Disabled)),
            "{status:?}"
        );
        operated
    });
    let before = snapshot(&scanned.at("q"));

    let reviews = operations.each_ref().map(|operated| {
        let review = operated.review_again(&guard, &scanned.platform, &[0], &Progress::default());
        let review = review.unwrap();
        assert!(review.left_without_copy().is_empty());
        review
    });
    let [first, second] = reviews.map(|review| {
        let consent = Irrevocable::confirmed_by_user();
        delete_for_good(&scanned.platform, review, consent, &progress).unwrap()
    });

    let status = &first.results[0].status;
    assert!(matches!(status, Status::Deleted), "{status:?}");
    let why = withheld(&second.results[0].status);
    assert!(matches!(why, Withheld::CopyGone), "{why:?}");
    assert!(!there(&scanned.at("p")));
    assert!(snapshot(&scanned.at("q")) == before, "q was touched");
    let rescan: BTreeSet<_> = second
        .rescan
        .iter()
        .map(|path| below(path).join("/"))
        .collect();
    assert!(rescan.contains("p/copy.bin") && rescan.contains("q"));
    assert!(bin_raw(&disk) == bin, "the Bin was written to");
}

/// The item the Bin is too small for is deleted for good, and the one it took stays in it.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn too_large_for_the_bin_is_deleted_and_the_rest_stays_in_it() {
    let disk = Disk::new();
    let folder = disk.folder();
    let small = written(folder.join("small.txt"), 1_000);
    let big = file(folder.join("big.bin"), 30 * MB);
    make_old(&big);
    // In megabytes: with the margin that is left free, the small file fits and the big one is
    // larger than the Bin takes even when empty.
    set_volume("MaxCapacity", 80);
    set_volume("NukeOnDelete", 0);
    let mut scanned = Scanned::new(&disk, &folder);
    let requests = ["small.txt", "big.bin"].map(|path| Request {
        node: scanned.node(path),
        choice: Choice::Recycle,
    });
    let guard = Guard::new(&scanned.tree, &[]).unwrap();
    let plan = Plan::new(&guard, &requests);

    let empty = bin_raw(&disk);

    let first = operate(&scanned.platform, &plan, &[], &Progress::default()).unwrap();

    let outcome = first.outcome();
    let small_done = status(&plan, outcome, scanned.node("small.txt"));
    assert!(matches!(small_done, Status::InBin), "{small_done:?}");
    let big_done = status(&plan, outcome, scanned.node("big.bin"));
    assert!(
        matches!(big_done, Status::SetAside(NoBin::TooLarge)),
        "{big_done:?}"
    );
    assert!(outcome.rescan.is_empty(), "{:?}", outcome.rescan);
    let moved = paths(&scanned.tree, plan.items());
    drop((plan, guard));
    scanned.tree.apply(&outcome.changes);
    let in_the_bin = disk.entries();
    assert_eq!(in_the_bin.len(), 1);
    assert_eq!(in_the_bin[0].original, small.to_str().unwrap());
    let stays = [&in_the_bin[0].card, &in_the_bin[0].content].map(|path| (snapshot(path), path));
    let bin = bin_raw(&disk);
    let moved_in: Vec<_> = bin
        .keys()
        .filter(|path| !empty.contains_key(*path))
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            // The folder of the Bin itself can be new too.
            name != "$RECYCLE.BIN" && (name.starts_with("$I") || name.starts_with("$R"))
        })
        .collect();
    let mut expected = [&in_the_bin[0].card, &in_the_bin[0].content];
    expected.sort();
    assert_eq!(moved_in, expected);

    let guard = Guard::new(&scanned.tree, &[]).unwrap();
    let second = first
        .review_again(&guard, &scanned.platform, &[0], &Progress::default())
        .unwrap();
    assert_eq!(paths(&scanned.tree, second.plan().items()), ["big.bin"]);
    let consent = Irrevocable::confirmed_by_user();
    let progress = Progress::default();
    let done = delete_for_good(&scanned.platform, second, consent, &progress).unwrap();

    assert!(
        matches!(done.results[0].status, Status::Deleted),
        "{done:?}"
    );
    assert!(!there(&big));
    assert!(done.freed >= 30 * MB, "{}", done.freed);
    assert_eq!(disk.entries().len(), 1);
    assert_eq!(
        bin_raw(&disk).keys().collect::<Vec<_>>(),
        bin.keys().collect::<Vec<_>>()
    );
    assert!(bin_raw(&disk) == bin, "the Bin was written to");
    for (before, path) in &stays {
        assert!(snapshot(path) == *before, "{}", path.display());
    }
    let mut logged: Vec<_> = moved
        .iter()
        .map(|path| {
            let ending = match path.as_str() {
                "small.txt" => "in the Bin",
                _ => "set aside",
            };
            (path.clone(), Action::Recycle, ending)
        })
        .collect();
    logged.push(("big.bin".to_owned(), Action::DeleteForGood, "deleted"));
    assert_eq!(entries_of(&scanned.logged()), logged);
    drop(guard);
    scanned.assert_agrees(&done, &[]);
}
