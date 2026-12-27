//! Folder scans of temporary folders, which these tests expect to be on NTFS.

#![cfg(windows)]

use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;
use unhoard_core::record::Flags;
use unhoard_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_win::volume::{DriveKind, Volume, volume_of};
use unhoard_win::walk::{WalkScanner, default_threads};

fn scanner(root: &Path) -> WalkScanner {
    WalkScanner {
        root: root.to_path_buf(),
        threads: 4,
    }
}

fn scan(root: &Path) -> ScanOutcome {
    scanner(root).scan(&Progress::default()).unwrap()
}

fn write(path: &Path, size: usize) {
    fs::write(path, vec![b'a'; size]).unwrap();
}

fn child(tree: &Tree, parent: NodeId, name: &str) -> NodeId {
    tree.children(parent)
        .find(|&id| tree.name(id) == name.as_bytes())
        .unwrap_or_else(|| panic!("no entry called {name}"))
}

fn run(program: &str, args: &[&str], path: &Path) {
    let output = Command::new(program).args(args).arg(path).output().unwrap();
    assert!(
        output.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn junction(link: &Path, target: &Path) {
    let output = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(output.status.success(), "mklink /J failed");
}

#[test]
fn sizes_match_the_files_created() {
    let folder = TempDir::new().unwrap();
    let root = folder.path();
    write(&root.join("small"), 100);
    fs::create_dir(root.join("sub")).unwrap();
    write(&root.join("sub").join("medium"), 5_000);
    fs::create_dir(root.join("sub").join("deeper")).unwrap();
    write(&root.join("sub").join("deeper").join("large"), 1 << 20);
    write(&root.join("sub").join("empty"), 0);

    let progress = Progress::default();
    let outcome = scanner(root).scan(&progress).unwrap();
    let tree = &outcome.tree;
    let totals = tree.totals(tree.root());

    assert_eq!(outcome.method, Method::Walk);
    assert_eq!(outcome.unreadable, 0);
    assert_eq!(totals.logical, 100 + 5_000 + (1 << 20));
    assert_eq!((totals.files, totals.dirs), (4, 3));
    assert_eq!(progress.items(), 6);
    assert_eq!(progress.bytes_done(), totals.allocated);
    assert_eq!(tree.name(tree.root()), root.as_os_str().as_encoded_bytes());

    let sub = child(tree, tree.root(), "sub");
    let medium = child(tree, sub, "medium");
    let large = child(tree, child(tree, sub, "deeper"), "large");
    assert_eq!(tree.own(medium).logical, 5_000);
    // Whole clusters, of at most 64 KiB.
    assert!((5_000..=1 << 16).contains(&tree.own(medium).allocated));
    assert_eq!(tree.own(large).logical, 1 << 20);
    assert_eq!(tree.own(large).allocated, 1 << 20);
    assert_eq!(tree.totals(sub).logical, 5_000 + (1 << 20));
    assert!(tree.flags(sub).contains(Flags::DIRECTORY));
    assert!(!tree.flags(medium).contains(Flags::DIRECTORY));

    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
    assert!((now - 600..=now + 600).contains(&tree.own(large).modified));
    assert!((now - 600..=now + 600).contains(&outcome.meta.taken_at));
    assert_eq!(outcome.meta.volume_id, volume_of(root).unwrap().volume_id);
}

#[test]
fn hard_link_counts_once() {
    let folder = TempDir::new().unwrap();
    let root = folder.path();
    fs::create_dir(root.join("a")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    write(&root.join("a").join("first"), 100_000);
    fs::hard_link(root.join("a").join("first"), root.join("b").join("second")).unwrap();

    let outcome = scan(root);
    let tree = &outcome.tree;
    let first = child(tree, child(tree, tree.root(), "a"), "first");
    let second = child(tree, child(tree, tree.root(), "b"), "second");

    assert_eq!(tree.totals(tree.root()).logical, 100_000);
    assert_eq!(tree.totals(tree.root()).files, 1);
    assert_eq!(tree.file_id(first), tree.file_id(second));
    assert_eq!(tree.own(first).logical + tree.own(second).logical, 100_000);
    let extra = [first, second]
        .into_iter()
        .filter(|&id| tree.flags(id).contains(Flags::EXTRA_NAME))
        .count();
    assert_eq!(extra, 1);
}

#[test]
fn junction_to_parent_is_not_followed() {
    let folder = TempDir::new().unwrap();
    let root = folder.path();
    fs::create_dir(root.join("sub")).unwrap();
    write(&root.join("sub").join("file"), 10);
    junction(&root.join("sub").join("loop"), root);

    let outcome = scan(root);
    let tree = &outcome.tree;
    let link = child(tree, child(tree, tree.root(), "sub"), "loop");

    assert!(tree.flags(link).contains(Flags::LINK));
    assert_eq!(tree.children(link).count(), 0);
    assert_eq!(tree.totals(tree.root()).files, 1);
    assert_eq!(tree.totals(tree.root()).logical, 10);
    assert_eq!(outcome.unreadable, 0);

    fs::remove_dir(root.join("sub").join("loop")).unwrap();
}

#[test]
fn a_junction_chosen_as_root_is_followed() {
    let folder = TempDir::new().unwrap();
    fs::create_dir(folder.path().join("target")).unwrap();
    write(&folder.path().join("target").join("file"), 10);
    junction(&folder.path().join("link"), &folder.path().join("target"));

    let outcome = scan(&folder.path().join("link"));

    assert_eq!(outcome.tree.totals(outcome.tree.root()).logical, 10);
    fs::remove_dir(folder.path().join("link")).unwrap();
}

#[test]
fn path_longer_than_260_is_counted() {
    let folder = TempDir::new().unwrap();
    let mut deepest: PathBuf = folder.path().to_path_buf();
    for level in 0..6 {
        deepest.push(format!("{level}").repeat(60));
    }
    fs::create_dir_all(&deepest).unwrap();
    write(&deepest.join("file"), 1_234);
    assert!(deepest.as_os_str().len() > 260);

    let outcome = scan(folder.path());
    let totals = outcome.tree.totals(outcome.tree.root());

    assert_eq!((totals.files, totals.dirs), (1, 7));
    assert_eq!(totals.logical, 1_234);
    assert_eq!(outcome.unreadable, 0);
}

#[test]
fn unpaired_surrogate_name_is_counted() {
    let folder = TempDir::new().unwrap();
    let name = OsString::from_wide(&[0x61, 0xD800, 0x62]);
    fs::create_dir(folder.path().join(&name)).unwrap();
    write(&folder.path().join(&name).join(&name), 321);

    let outcome = scan(folder.path());
    let tree = &outcome.tree;
    let directory = tree.children(tree.root()).next().unwrap();
    let file = tree.children(directory).next().unwrap();

    assert_eq!(tree.name(directory), name.as_encoded_bytes());
    assert_eq!(tree.name(file), name.as_encoded_bytes());
    assert_eq!(tree.own(file).logical, 321);
    assert_eq!(outcome.unreadable, 0);
}

#[test]
fn names_ending_in_a_dot_or_space_are_listed() {
    let folder = TempDir::new().unwrap();
    let verbatim = fs::canonicalize(folder.path()).unwrap();
    for name in ["dot.", "space "] {
        fs::create_dir(verbatim.join(name)).unwrap();
        write(&verbatim.join(name).join("file"), 7);
    }

    let outcome = scan(folder.path());

    assert_eq!(outcome.tree.totals(outcome.tree.root()).logical, 14);
    assert_eq!(outcome.unreadable, 0);
    for name in ["dot.", "space "] {
        fs::remove_dir_all(verbatim.join(name)).unwrap();
    }
}

#[test]
fn sparse_file_reports_allocated_below_logical() {
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("sparse");
    write(&path, 4 << 20);
    run("fsutil", &["sparse", "setflag"], &path);
    let output = Command::new("fsutil")
        .args(["sparse", "setrange"])
        .arg(&path)
        .args(["0", "3145728"])
        .output()
        .unwrap();
    assert!(output.status.success());

    let outcome = scan(folder.path());
    let own = outcome
        .tree
        .own(child(&outcome.tree, outcome.tree.root(), "sparse"));

    assert_eq!(own.logical, 4 << 20);
    assert!(own.allocated >= 1 << 20, "{}", own.allocated);
    assert!(own.allocated < 2 << 20, "{}", own.allocated);
}

#[test]
fn compressed_files_report_the_space_they_take() {
    let folder = TempDir::new().unwrap();
    for name in ["ntfs", "wof"] {
        write(&folder.path().join(name), 4 << 20);
    }
    run("compact", &["/c"], &folder.path().join("ntfs"));
    run(
        "compact",
        &["/c", "/exe:xpress4k"],
        &folder.path().join("wof"),
    );

    let outcome = scan(folder.path());
    let tree = &outcome.tree;

    for name in ["ntfs", "wof"] {
        let own = tree.own(child(tree, tree.root(), name));
        assert_eq!(own.logical, 4 << 20, "{name}");
        assert!(own.allocated > 0, "{name}");
        assert!(own.allocated < 2 << 20, "{name}: {}", own.allocated);
    }
}

/// Takes the right to list a folder away from everyone, until dropped.
struct Unlistable(PathBuf);

impl Unlistable {
    /// `None` if the folder can still be listed: a process with the backup privilege enabled,
    /// as under Git Bash run as administrator, is not held back by the list of rights.
    fn new(path: PathBuf) -> Option<Self> {
        Self::icacls(&path, &["/deny", "*S-1-1-0:(RD)"]);
        let folder = Self(path);
        if fs::read_dir(&folder.0).is_ok() {
            eprintln!("skipped: this process can list folders it has no right to list");
            return None;
        }
        Some(folder)
    }

    fn icacls(path: &Path, args: &[&str]) {
        let status = Command::new("icacls")
            .arg(path)
            .args(args)
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "icacls {args:?}");
    }
}

impl Drop for Unlistable {
    fn drop(&mut self) {
        Self::icacls(&self.0, &["/remove:d", "*S-1-1-0"]);
    }
}

#[test]
fn unreadable_directory_is_counted_not_fatal() {
    let folder = TempDir::new().unwrap();
    fs::create_dir(folder.path().join("closed")).unwrap();
    write(&folder.path().join("closed").join("hidden"), 50);
    write(&folder.path().join("open"), 20);
    let Some(_closed) = Unlistable::new(folder.path().join("closed")) else {
        return;
    };

    let outcome = scan(folder.path());
    let tree = &outcome.tree;

    assert_eq!(outcome.unreadable, 1);
    assert_eq!(tree.totals(tree.root()).logical, 20);
    assert_eq!(tree.children(child(tree, tree.root(), "closed")).count(), 0);
}

#[test]
fn unreadable_root_is_an_error() {
    let folder = TempDir::new().unwrap();
    fs::create_dir(folder.path().join("closed")).unwrap();
    let Some(closed) = Unlistable::new(folder.path().join("closed")) else {
        return;
    };

    let error = scanner(&closed.0).scan(&Progress::default()).unwrap_err();

    assert!(matches!(error, ScanError::AccessDenied), "{error:?}");
}

#[test]
fn missing_root_or_file_as_root_is_an_error() {
    let folder = TempDir::new().unwrap();
    let missing = folder.path().join("missing");
    let file = folder.path().join("file");
    write(&file, 1);

    let error = scanner(&missing).scan(&Progress::default()).unwrap_err();
    assert!(matches!(error, ScanError::NotFound), "{error:?}");
    let error = scanner(&file).scan(&Progress::default()).unwrap_err();
    assert!(matches!(error, ScanError::Unsupported(_)), "{error:?}");
}

/// Enough entries and folders to need several reads of a folder and all the workers.
#[test]
fn large_and_wide_trees_are_listed_in_full() {
    let folder = TempDir::new().unwrap();
    for i in 0..3_000 {
        write(&folder.path().join(format!("{i:0>100}")), 3);
    }
    for i in 0..200 {
        let directory = folder.path().join(format!("dir{i}")).join("inner");
        fs::create_dir_all(&directory).unwrap();
        write(&directory.join("file"), 5);
    }

    for threads in [0, 1, 16] {
        let outcome = WalkScanner {
            root: folder.path().to_path_buf(),
            threads,
        }
        .scan(&Progress::default())
        .unwrap();
        let totals = outcome.tree.totals(outcome.tree.root());

        assert_eq!((totals.files, totals.dirs), (3_200, 401), "{threads}");
        assert_eq!(totals.logical, 10_000, "{threads}");
        assert_eq!(outcome.tree.len(), 3_601, "{threads}");
    }
}

#[test]
fn cancel_stops_the_scan() {
    let folder = TempDir::new().unwrap();
    write(&folder.path().join("file"), 1);
    let progress = Progress::default();
    progress.cancel();

    let error = scanner(folder.path()).scan(&progress).unwrap_err();

    assert!(matches!(error, ScanError::Cancelled), "{error:?}");
    assert_eq!(progress.items(), 0);
}

#[test]
fn refresh_is_not_supported() {
    let folder = TempDir::new().unwrap();
    let scanner = scanner(folder.path());
    let mut outcome = scanner.scan(&Progress::default()).unwrap();

    let refresh = scanner
        .refresh(&mut outcome.tree, &mut outcome.meta, &Progress::default())
        .unwrap();

    assert_eq!(
        refresh,
        Refresh::FullScanNeeded(FullScanReason::NotSupported)
    );
}

#[test]
fn threads_depend_on_the_disk() {
    let volume = |kind, rotational| Volume {
        root: r"X:\".to_string(),
        label: String::new(),
        file_system: "NTFS".to_string(),
        volume_id: 1,
        total: 0,
        free: 0,
        kind,
        rotational,
    };
    let cores = std::thread::available_parallelism().unwrap().get();

    assert_eq!(default_threads(&volume(DriveKind::Fixed, Some(true))), 2);
    assert_eq!(default_threads(&volume(DriveKind::Removable, None)), 2);
    assert_eq!(default_threads(&volume(DriveKind::Network, None)), 4);
    for rotational in [Some(false), None] {
        assert_eq!(
            default_threads(&volume(DriveKind::Fixed, rotational)),
            (2 * cores).min(32)
        );
    }
}
