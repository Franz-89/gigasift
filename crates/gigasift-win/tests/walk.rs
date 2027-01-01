//! Folder scans of temporary folders, which these tests expect to be on NTFS.

#![cfg(windows)]

#[path = "support/junction.rs"]
mod junction;
#[path = "support/setup.rs"]
mod setup;

use junction::junction;
use std::ffi::OsString;
use std::fs::File;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gigasift_core::record::Flags;
use gigasift_core::scan::{
    FullScanReason, Method, Progress, Refresh, ScanError, ScanOutcome, Scanner,
};
use gigasift_core::tree::{NodeId, Tree};
use gigasift_win::volume::{DriveKind, Volume, volume_of};
use gigasift_win::walk::{WalkScanner, default_threads};
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    GetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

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
    assert!(outcome.unreadable_folders.is_empty());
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
    let verbatim = setup::verbatim(folder.path());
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
            // Written past the capture of the test runner, which would hide it.
            let _ = writeln!(
                std::io::stderr(),
                "skipped: this process can list folders it has no right to list"
            );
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
    let closed = child(tree, tree.root(), "closed");
    assert_eq!(outcome.unreadable_folders, [closed]);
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

/// Gives a directory a reparse point of the given tag.
fn set_reparse_tag(directory: &Path, tag: u32) {
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(directory)
        .unwrap();
    // Tag, data length, reserved, the GUID that only third-party tags carry, data.
    let mut point = Vec::new();
    point.extend(tag.to_le_bytes());
    point.extend(8u16.to_le_bytes());
    point.extend(0u16.to_le_bytes());
    if tag & 0x8000_0000 == 0 {
        point.extend([0x5a; 16]);
    }
    point.extend(*b"\x02\0\0\0/tmp");
    let mut returned = 0;
    // SAFETY: the handle is open, `point` is readable for its length and nothing is returned.
    let set = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            point.as_ptr().cast(),
            point.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(set, 0, "{}", std::io::Error::last_os_error());
}

/// A symbolic link made under WSL: a name surrogate that is neither a junction nor a Windows
/// symbolic link.
const LX_SYMLINK: u32 = 0xA000_001D;
/// A third-party tag whose directories may hold entries.
const PLAIN_WITH_ENTRIES: u32 = 0x1000_0042;

#[test]
fn any_name_surrogate_is_a_link_and_is_not_entered() {
    let folder = TempDir::new().unwrap();
    let elsewhere = folder.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    set_reparse_tag(&elsewhere, LX_SYMLINK);

    let outcome = scan(folder.path());
    let tree = &outcome.tree;
    let link = child(tree, tree.root(), "elsewhere");

    assert!(tree.flags(link).contains(Flags::LINK));
    assert_eq!(tree.children(link).count(), 0);
    assert_eq!(outcome.unreadable, 0);
}

#[test]
fn a_directory_with_another_tag_is_listed_as_it_is_on_disk() {
    let folder = TempDir::new().unwrap();
    let tagged = folder.path().join("tagged");
    fs::create_dir(&tagged).unwrap();
    write(&tagged.join("file"), 9);
    set_reparse_tag(&tagged, PLAIN_WITH_ENTRIES);

    let outcome = scan(folder.path());
    let tree = &outcome.tree;
    let tagged = child(tree, tree.root(), "tagged");

    assert!(!tree.flags(tagged).contains(Flags::LINK));
    assert_eq!(tree.totals(tagged).logical, 9);
    assert_eq!(outcome.unreadable, 0);
}

#[test]
fn the_size_of_a_shared_file_goes_to_the_smallest_path() {
    let folder = TempDir::new().unwrap();
    let root = folder.path();
    // Many files, so that the order in which the folders are listed varies.
    for directory in ["b", "a"] {
        fs::create_dir(root.join(directory)).unwrap();
    }
    for i in 0..50 {
        write(&root.join("b").join(format!("{i}")), 1_000);
        fs::hard_link(
            root.join("b").join(format!("{i}")),
            root.join("a").join(format!("{i}")),
        )
        .unwrap();
    }

    for threads in [1, 2, 8, 8, 8] {
        let outcome = WalkScanner {
            root: root.to_path_buf(),
            threads,
        }
        .scan(&Progress::default())
        .unwrap();
        let tree = &outcome.tree;

        assert_eq!(tree.totals(child(tree, tree.root(), "a")).logical, 50_000);
        assert_eq!(tree.totals(child(tree, tree.root(), "b")).logical, 0);
    }
}

#[test]
fn file_ids_are_those_of_the_file_system() {
    let folder = TempDir::new().unwrap();
    write(&folder.path().join("file"), 1);
    let file = fs::File::open(folder.path().join("file")).unwrap();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `info` is writable.
    let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    assert_ne!(read, 0);

    let outcome = scan(folder.path());
    let tree = &outcome.tree;

    assert_eq!(
        tree.file_id(child(tree, tree.root(), "file")),
        u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)
    );
}

#[test]
fn cancelling_in_the_middle_stops_the_workers() {
    const FOLDERS: u64 = 3_000;
    let folder = TempDir::new().unwrap();
    for i in 0..FOLDERS {
        let directory = folder.path().join(format!("{i}"));
        fs::create_dir(&directory).unwrap();
        write(&directory.join("file"), 1);
    }
    let progress = Progress::default();

    let error = std::thread::scope(|scope| {
        scope.spawn(|| {
            while progress.items() == 0 {
                std::thread::yield_now();
            }
            progress.cancel();
        });
        WalkScanner {
            root: folder.path().to_path_buf(),
            threads: 2,
        }
        .scan(&progress)
        .unwrap_err()
    });

    assert!(matches!(error, ScanError::Cancelled), "{error:?}");
    assert!(progress.items() < 2 * FOLDERS, "{}", progress.items());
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

/// Makes one file with a name in each folder, grows or shrinks it through one of them, and
/// expects the new size whichever that was. NTFS brings only that name's entry up to date.
fn resize_through_one_name(folders: &[&str], before: usize, after: usize) {
    for through in folders {
        let folder = TempDir::new().unwrap();
        let root = folder.path();
        let path = |directory: &str| root.join(directory).join("file");
        for directory in folders {
            fs::create_dir(root.join(directory)).unwrap();
        }
        write(&path(folders[0]), before);
        for directory in &folders[1..] {
            fs::hard_link(path(folders[0]), path(directory)).unwrap();
        }
        write(&path(through), after);
        // Far from the times of the folders, so that it is the newest in each.
        let later = SystemTime::now() + Duration::from_secs(1000);
        let file = File::options().write(true).open(path(through)).unwrap();
        file.set_modified(later).unwrap();
        drop(file);
        let later = later.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;

        let progress = Progress::default();
        let outcome = scanner(root).scan(&progress).unwrap();
        let tree = &outcome.tree;
        let totals = tree.totals(tree.root());
        let case = format!("{folders:?}, through {through}, {before} to {after}");

        assert_eq!(totals.logical, after as u64, "{case}");
        assert_eq!(totals.allocated, after as u64, "{case}");
        assert_eq!(totals.files, 1, "{case}");
        // The size is that of the smallest path, as for names that agree.
        let first = folders.iter().min().unwrap();
        let first = child(tree, child(tree, tree.root(), first), "file");
        assert_eq!(tree.own(first).logical, after as u64, "{case}");
        // The progress counts every name, each as large as the file is.
        let counted = totals.allocated * folders.len() as u64;
        assert_eq!(progress.bytes_done(), counted, "{case}");
        for directory in folders {
            let held = tree.totals(child(tree, tree.root(), directory));
            assert_eq!(held.newest, later, "{case}, in {directory}");
        }
        assert_eq!(outcome.unreadable, 0, "{case}");
    }
}

#[test]
fn a_file_grown_through_one_name_has_its_new_size() {
    resize_through_one_name(&["a", "b"], 4096, 1 << 20);
}

#[test]
fn a_file_shrunk_through_one_name_has_its_new_size() {
    resize_through_one_name(&["a", "b"], 1 << 20, 4096);
}

#[test]
fn a_file_with_many_names_is_as_large_as_it_is_now() {
    resize_through_one_name(&["c", "a", "d", "b"], 8192, 1 << 20);
}
