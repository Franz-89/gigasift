//! Deleting for good. Everything that is deleted here, and everything a link leads to, is made by
//! the test in a temporary folder of its own, which these tests expect to be on NTFS.

#![cfg(windows)]

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::mem;
use std::ops::ControlFlow;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use gigasift_actions::{Deletion, Entry, Failure, Kind, State};
use gigasift_core::scan::{Progress, Scanner};
use gigasift_win::act::{
    Change, Held, OldDisk, Step, WinPlatform, at, forget, forget_ids, freeze_clock, list_as,
    misreport, no_journal, old_disk, refuse,
};
use gigasift_win::walk::WalkScanner;
use tempfile::TempDir;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_GEN_FAILURE, ERROR_INVALID_PARAMETER, ERROR_PRIVILEGE_NOT_HELD,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
    FileBasicInfo, GetFileInformationByHandleEx, SetFileAttributesW, SetFileInformationByHandle,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

#[path = "support/junction.rs"]
mod junction;
#[path = "support/setup.rs"]
mod setup;
#[path = "support/view.rs"]
mod view;

use junction::junction;
use junction::turn_into_junction;
use setup::{Closed, dates, make_old, new_folder, plain_name, put_back, verbatim};
use view::View;

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const WHOLE: Result<Deletion, Failure> = Ok(Deletion::Whole);

fn partial(left: u64) -> Result<Deletion, Failure> {
    Ok(Deletion::Partial { left })
}

/// A temporary folder, scanned as it was when this was made, and what acts on it.
struct Disk {
    folder: TempDir,
    root_name: Vec<u8>,
    platform: WinPlatform,
}

impl Disk {
    /// `make` fills the folder first.
    fn new(make: impl FnOnce(&Path)) -> Self {
        let folder = TempDir::new().unwrap();
        make(folder.path());
        let scanner = WalkScanner {
            root: folder.path().to_path_buf(),
            threads: 1,
        };
        let scan = scanner.scan(&Progress::default()).unwrap();
        let (id, method) = (scan.meta.volume_id, scan.method);
        Self {
            platform: WinPlatform::new(folder.path(), &scan.tree, id, method).unwrap(),
            root_name: folder.path().as_os_str().as_encoded_bytes().to_vec(),
            folder,
        }
    }

    /// `below` is always relative: a path or a drive in it would lead out of the folder.
    fn path(&self, below: &str) -> PathBuf {
        within(self.folder.path(), below)
    }

    fn open(&self, below: &str) -> Held {
        let mut path = vec![self.root_name.as_slice()];
        path.extend(below.split('\\').map(str::as_bytes));
        self.platform.open(&path).unwrap()
    }

    /// Opened and looked at as before a deletion.
    fn checked(&self, below: &str) -> Held {
        let held = self.open(below);
        let state = self.platform.state(&held).unwrap();
        if state.kind == Kind::Directory && !state.cloud {
            let mut ignore = |_: &Entry<'_>| ControlFlow::Continue(());
            self.platform.contents(&held, &mut ignore).unwrap();
        }
        held
    }

    /// Everything below a folder with its state, by path.
    fn contents(&self, below: &str) -> BTreeMap<String, State> {
        let mut log = Log::default();
        let listing = self.platform.contents(&self.open(below), &mut |entry| {
            log.take(entry);
            ControlFlow::Continue(())
        });
        assert_eq!(listing, Ok(()));
        log.calls.into_iter().collect()
    }

    /// Deletes a checked item, asking `approve` with the path of each entry below it. A file is
    /// made an old one first: where there is no journal, one just written is not deleted.
    fn delete_if(
        &self,
        below: &str,
        approve: impl FnMut(&str) -> bool,
    ) -> (Result<Deletion, Failure>, Log) {
        self.delete_after(below, || {}, approve)
    }

    /// [`delete_if`](Self::delete_if), with something that happens once the item is checked.
    fn delete_after(
        &self,
        below: &str,
        happens: impl FnOnce(),
        mut approve: impl FnMut(&str) -> bool,
    ) -> (Result<Deletion, Failure>, Log) {
        let mut log = Log::default();
        if fs::symlink_metadata(self.path(below)).unwrap().is_file() {
            make_old(&self.path(below));
        }
        let held = self.checked(below);
        happens();
        let deletion = self.platform.delete(held, &mut |entry| {
            let path = log.take(entry);
            approve(&path)
        });
        (deletion, log)
    }

    fn delete(&self, below: &str) -> Result<Deletion, Failure> {
        self.delete_if(below, |_| true).0
    }

    /// What there is below a folder, as the standard library sees it.
    fn left(&self, below: &str) -> BTreeSet<String> {
        on_disk(&self.path(below))
    }

    fn is_there(&self, below: &str) -> bool {
        fs::symlink_metadata(self.path(below)).is_ok()
    }
}

/// `below` in `folder`, refusing what `join` would take as a place of its own.
fn within(folder: &Path, below: &str) -> PathBuf {
    let path = folder.join(below);
    assert!(path.starts_with(folder) && !below.contains([':', '/']) && !below.contains(".."));
    path
}

/// The calls of `approve`, or the entries of a listing.
#[derive(Default)]
struct Log {
    calls: Vec<(String, State)>,
}

impl Log {
    /// The path of the entry below the item, from the numbers alone.
    fn take(&mut self, entry: &Entry<'_>) -> String {
        let name = plain_name(entry.name);
        let path = match entry.folder {
            0 => name.to_string(),
            number => {
                let (folder, state) = &self.calls[number as usize - 1];
                assert_eq!(state.kind, Kind::Directory, "{name} in {folder}");
                format!(r"{folder}\{name}")
            }
        };
        self.calls.push((path.clone(), entry.state));
        path
    }

    fn paths(&self) -> BTreeSet<String> {
        let paths: BTreeSet<_> = self.calls.iter().map(|(path, _)| path.clone()).collect();
        assert_eq!(paths.len(), self.calls.len(), "asked twice");
        paths
    }
}

fn on_disk(folder: &Path) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut pending = vec![(verbatim(folder), String::new())];
    while let Some((folder, above)) = pending.pop() {
        for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
            let name = entry.file_name().into_string().unwrap();
            let path = format!("{above}{name}");
            // Links are no folders here.
            if entry.file_type().unwrap().is_dir() {
                pending.push((entry.path(), format!(r"{path}\")));
            }
            found.insert(path);
        }
    }
    found
}

fn set(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(ToString::to_string).collect()
}

/// `item` with `a`, `b`, `sub\c`, `sub\deep\d`, `sub\deep\e` and `z`, and `beside`.
fn some_items(root: &Path) {
    fs::create_dir_all(within(root, r"item\sub\deep")).unwrap();
    for name in ["a", "b", r"sub\c", r"sub\deep\d", r"sub\deep\e", "z"] {
        fs::write(within(root, r"item").join(name), name).unwrap();
    }
    fs::write(within(root, "beside"), "beside").unwrap();
}

const ALL: [&str; 8] = [
    "a",
    "b",
    "sub",
    r"sub\c",
    r"sub\deep",
    r"sub\deep\d",
    r"sub\deep\e",
    "z",
];

/// Both ways to delete: with flags, and as on a disk that does not know them.
fn both_ways(test: impl Fn(&str)) {
    test("with flags");
    let _old: OldDisk = old_disk();
    test("without flags");
}

fn set_read_only(path: &Path) {
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions).unwrap();
}

fn is_read_only(path: &Path) -> bool {
    fs::metadata(path).unwrap().file_attributes() & FILE_ATTRIBUTE_READONLY != 0
}

fn open_as(path: &Path, access: u32, share: u32) -> File {
    OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap()
}

/// Does `act` once the third entry from now on has been listed.
fn at_third_entry(act: impl FnOnce() + 'static) {
    at(Step::EntryListed, || {});
    at(Step::EntryListed, || {});
    at(Step::EntryListed, act);
}

/// Whether its folder lists it, even if it can no longer be opened.
fn is_listed(path: &Path) -> bool {
    let mut entries = fs::read_dir(path.parent().unwrap()).unwrap();
    entries.any(|entry| entry.unwrap().path() == path)
}

#[track_caller]
fn assert_other(result: Result<Deletion, Failure>) {
    assert!(matches!(result, Err(Failure::Other(_))), "{result:?}");
}

#[test]
fn a_file_goes_alone_and_nobody_is_asked() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let (deletion, log) = disk.delete_if(r"item\a", |_| panic!("asked about a file"));
        assert_eq!(deletion, WHOLE, "{way}");
        assert!(log.calls.is_empty());
        assert_eq!(disk.left("item"), set(&ALL[1..]), "{way}");
        assert_eq!(fs::read(disk.path("beside")).unwrap(), b"beside");
    });
}

#[test]
fn a_folder_goes_with_all_it_holds() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let expected = disk.contents("item");
        let (deletion, log) = disk.delete_if("item", |_| true);
        assert_eq!(deletion, WHOLE, "{way}");
        // Each once, after its folder and under its number, with the state it has.
        assert_eq!(log.paths(), set(&ALL));
        assert_eq!(log.calls.into_iter().collect::<BTreeMap<_, _>>(), expected);
        assert_eq!(disk.left("."), set(&["beside"]), "{way}");
    });
}

#[test]
fn an_empty_folder_goes() {
    both_ways(|way| {
        let disk = Disk::new(|root| fs::create_dir(root.join("item")).unwrap());
        assert_eq!(disk.delete("item"), WHOLE, "{way}");
        assert!(!disk.is_there("item"));
    });
}

/// The numbers count what is refused too, and nothing below a refused folder is asked about.
#[test]
fn what_is_refused_stays_with_its_folders_and_all_it_holds() {
    both_ways(|way| {
        for (refused, stays) in [
            ("a", &["a"][..]),
            ("z", &["z"]),
            (r"sub\c", &["sub", r"sub\c"]),
            (
                r"sub\deep",
                &["sub", r"sub\deep", r"sub\deep\d", r"sub\deep\e"],
            ),
            (r"sub\deep\d", &["sub", r"sub\deep", r"sub\deep\d"]),
            (
                "sub",
                &["sub", r"sub\c", r"sub\deep", r"sub\deep\d", r"sub\deep\e"],
            ),
        ] {
            let disk = Disk::new(some_items);
            let (deletion, log) = disk.delete_if("item", |path| path != refused);
            assert_eq!(
                deletion,
                partial(1 + stays.len() as u64),
                "{way}: {refused}"
            );
            assert_eq!(disk.left("item"), set(stays), "{way}: {refused}");
            let below = format!(r"{refused}\");
            let asked = ALL.iter().filter(|path| !path.starts_with(&below));
            assert_eq!(log.paths(), asked.map(ToString::to_string).collect());
            assert!(disk.is_there("beside"));
        }
    });
}

#[test]
fn when_all_is_refused_all_is_left() {
    let disk = Disk::new(some_items);
    let (deletion, log) = disk.delete_if("item", |_| false);
    assert_eq!(deletion, partial(9));
    assert_eq!(log.paths(), set(&["a", "b", "sub", "z"]));
    assert_eq!(disk.left("item"), set(&ALL));
}

#[test]
fn what_appears_meanwhile_stays() {
    both_ways(|way| {
        // While the listing goes on: whether it is asked about or never seen, it stays.
        let disk = Disk::new(some_items);
        let new = [r"item\0 new", r"item\zz new", r"item\sub\new"];
        let (deletion, _) = disk.delete_if("item", |path| {
            if path == "b" {
                for new in new {
                    fs::write(disk.path(new), "new").unwrap();
                }
                fs::create_dir(disk.path(r"item\sub\new folder")).unwrap();
                fs::write(disk.path(r"item\sub\new folder\inner"), "new").unwrap();
            }
            ALL.contains(&path)
        });
        let stays = set(&[
            "0 new",
            "sub",
            r"sub\new",
            r"sub\new folder",
            r"sub\new folder\inner",
            "zz new",
        ]);
        assert_eq!(disk.left("item"), stays, "{way}");
        assert_eq!(deletion, partial(7), "{way}");
        assert_eq!(fs::read(disk.path(new[2])).unwrap(), b"new");

        // After the last look at a folder.
        let disk = Disk::new(some_items);
        let path = disk.path(r"item\sub\deep\late");
        at(Step::FolderEmptied, move || fs::write(path, "new").unwrap());
        assert_eq!(disk.delete("item"), partial(4), "{way}");
        let stays = set(&["sub", r"sub\deep", r"sub\deep\late"]);
        assert_eq!(disk.left("item"), stays, "{way}");

        // The same in the item itself, which was all gone but for that.
        let disk = Disk::new(|root| {
            fs::create_dir(root.join("item")).unwrap();
            fs::write(root.join(r"item\only"), "").unwrap();
        });
        let path = disk.path(r"item\late");
        at(Step::FolderEmptied, move || fs::write(path, "new").unwrap());
        assert_eq!(disk.delete("item"), partial(2), "{way}");
        assert_eq!(disk.left("item"), set(&["late"]), "{way}");
    });
}

fn set_offline(path: &Path) {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `name` is null-terminated.
    let set = unsafe { SetFileAttributesW(name.as_ptr(), FILE_ATTRIBUTE_OFFLINE) };
    assert_ne!(set, 0, "{}", std::io::Error::last_os_error());
}

#[test]
fn a_file_that_went_offline_since_the_review_is_told_as_in_the_cloud() {
    let disk = Disk::new(|root| fs::write(root.join("file"), "text").unwrap());
    assert!(!disk.platform.state(&disk.open("file")).unwrap().cloud);

    set_offline(&disk.path("file"));

    // What a deletion for good compares with what was reviewed before it goes on.
    assert!(disk.platform.state(&disk.open("file")).unwrap().cloud);
}

#[test]
fn what_went_offline_since_the_check_is_told_as_it_is_now() {
    let disk = Disk::new(some_items);

    let happens = || set_offline(&disk.path(r"item\sub\deep\d"));
    let (_, log) = disk.delete_after("item", happens, |_| true);

    let told = log.calls.iter().find(|(path, _)| path.ends_with(r"\d"));
    assert!(told.unwrap().1.cloud, "{:?}", log.calls);
}

/// Old storage software and anybody can mark what no cloud has.
#[test]
fn a_folder_marked_offline_is_not_blamed_on_the_cloud() {
    let disk = Disk::new(some_items);
    set_offline(&disk.path("item"));

    let deletion = disk.delete("item");

    let Err(Failure::Other(why)) = deletion else {
        panic!("{deletion:?}");
    };
    assert!(why.contains("offline"), "{why}");
}

/// The state is that of the moment, not of the listing before.
#[test]
fn what_changed_since_the_check_is_told_as_it_is_now() {
    let disk = Disk::new(some_items);
    let before = disk.contents("item");
    let held = disk.checked("item");
    fs::write(disk.path(r"item\b"), "longer than before").unwrap();
    fs::remove_file(disk.path(r"item\sub\c")).unwrap();
    fs::write(disk.path(r"item\sub\c"), r"sub\c").unwrap();
    fs::remove_file(disk.path(r"item\z")).unwrap();
    fs::create_dir(disk.path(r"item\z")).unwrap();

    let mut log = Log::default();
    let deletion = disk.platform.delete(held, &mut |entry| {
        let path = log.take(entry);
        before[&path].file_id == entry.state.file_id && before[&path].logical == entry.state.logical
    });

    assert_eq!(deletion, partial(5));
    assert_eq!(disk.left("item"), set(&["b", "sub", r"sub\c", "z"]));
    let now: BTreeMap<_, _> = log.calls.into_iter().collect();
    assert_eq!(now["b"].logical, 18);
    assert_eq!(now["z"].kind, Kind::Directory);
}

/// What takes the place of an entry between its listing and its opening is not that entry.
#[test]
fn an_entry_exchanged_after_it_was_listed_stays() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let (a, away) = (disk.path(r"item\a"), disk.path("away"));
        let exchange = move || {
            fs::rename(&a, away).unwrap();
            fs::write(a, "a").unwrap();
        };
        let happens = || at(Step::EntryListed, exchange);
        let (deletion, log) = disk.delete_after("item", happens, |_| true);
        assert_eq!(deletion, partial(2), "{way}");
        assert_eq!(disk.left("item"), set(&["a"]), "{way}");
        assert!(disk.is_there("away"));
        // It has no number, and those after it are right without.
        assert_eq!(log.paths(), set(&ALL[1..]));
    });
}

/// The name it is approved by would no longer be its own. While a folder is held to be emptied
/// nobody can rename anything in it, but one in which a program works is only listed.
#[test]
fn an_entry_that_gets_another_spelling_after_it_was_listed_stays() {
    let disk = Disk::new(|root| {
        fs::create_dir_all(root.join(r"item\sub")).unwrap();
        fs::write(root.join(r"item\sub\a"), "a").unwrap();
    });
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let _program = open_as(&disk.path(r"item\sub"), FILE_LIST_DIRECTORY, share);
    let a = disk.path(r"item\sub\a");
    let respell = move || fs::rename(&a, a.with_file_name("A")).unwrap();
    let happens = || {
        at(Step::EntryListed, || {});
        at(Step::EntryListed, respell);
    };
    let (deletion, log) = disk.delete_after("item", happens, |_| true);
    assert_eq!(log.paths(), set(&["sub"]));
    assert_eq!(disk.left("item"), set(&["sub", r"sub\A"]));
    assert_other(deletion);
}

#[test]
fn an_entry_that_is_gone_when_its_turn_comes_is_not_left() {
    let disk = Disk::new(some_items);
    let a = disk.path(r"item\a");
    let happens = || at(Step::EntryListed, move || fs::remove_file(a).unwrap());
    let (deletion, log) = disk.delete_after("item", happens, |_| true);
    assert_eq!(deletion, WHOLE);
    assert_eq!(log.paths(), set(&ALL[1..]));
}

#[test]
fn an_entry_that_cannot_be_read_has_no_number_and_stays_with_all_it_holds() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let happens = || at(Step::EntryListed, || forget_ids(1));
        let (deletion, log) = disk.delete_after("item", happens, |_| true);
        assert_eq!(deletion, partial(2), "{way}");
        assert_eq!(disk.left("item"), set(&["a"]), "{way}");
        assert_eq!(log.paths(), set(&ALL[1..]));

        // A folder: `a` and `b` are listed before it.
        let disk = Disk::new(some_items);
        let happens = || at_third_entry(|| forget_ids(1));
        let (deletion, log) = disk.delete_after("item", happens, |_| true);
        assert_eq!(deletion, partial(6), "{way}");
        assert_eq!(disk.left("item"), set(&ALL[2..7]), "{way}");
        assert_eq!(log.paths(), set(&["a", "b", "z"]));
    });
}

#[test]
fn a_folder_that_cannot_be_listed_stays_and_is_never_the_whole() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let held = disk.checked("item");
        let closed = Closed::new(disk.path(r"item\sub\deep"));
        let mut log = Log::default();
        let deletion = disk.platform.delete(held, &mut |entry| {
            log.take(entry);
            true
        });
        drop(closed);
        // At least those that are known.
        assert_eq!(deletion, partial(3), "{way}");
        assert_eq!(
            disk.left("item"),
            set(&ALL[2..7])
                .into_iter()
                .filter(|p| p != r"sub\c")
                .collect()
        );
        assert!(log.paths().contains(r"sub\deep"));

        let disk = Disk::new(some_items);
        let held = disk.checked("item");
        let closed = Closed::new(disk.path("item"));
        let deletion = disk.platform.delete(held, &mut |_| true);
        drop(closed);
        assert_eq!(deletion, Err(Failure::Denied), "{way}");
        assert_eq!(disk.left("item"), set(&ALL));
    });
}

#[test]
fn what_may_not_be_deleted_is_asked_about_and_stays() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let deep = disk.path(r"item\sub\deep");
        // Either the entry itself or its folder can allow it.
        let closed = [
            Closed::to(deep.join("d"), "(DE)"),
            Closed::to(deep, "(DC,DE)"),
            Closed::to(disk.path(r"item\sub"), "(DC)"),
        ];
        let alone = disk.delete(r"item\sub\deep\d");
        assert_eq!(alone, Err(Failure::Denied), "{way}");
        let (deletion, log) = disk.delete_if("item", |_| true);
        drop(closed);
        assert_eq!(deletion, partial(4), "{way}");
        assert_eq!(log.paths(), set(&ALL), "{way}");
        let stays = set(&["sub", r"sub\deep", r"sub\deep\d"]);
        assert_eq!(disk.left("item"), stays, "{way}");
    });
}

/// Keeps a file in use until what it returns is dropped.
type Use = fn(&Path) -> Box<dyn Any>;

/// Ways for a program to have a file open, all of which leave it readable afterwards.
fn uses() -> [(&'static str, Use); 6] {
    [
        ("read", |path| {
            Box::new(open_as(path, FILE_READ_DATA, FILE_SHARE_READ))
        }),
        ("read, sharing all", |path| {
            Box::new(open_as(path, FILE_READ_DATA, SHARE_ALL))
        }),
        ("written", |path| {
            Box::new(open_as(path, FILE_WRITE_DATA, FILE_SHARE_READ))
        }),
        ("written, sharing all", |path| {
            Box::new(open_as(path, FILE_WRITE_DATA, SHARE_ALL))
        }),
        ("about to be deleted", |path| {
            Box::new(open_as(path, DELETE, SHARE_ALL))
        }),
        ("mapped", |path| Box::new(View::of(path))),
    ]
}

#[test]
fn a_file_in_use_stays_as_it_is() {
    both_ways(|way| {
        for (how, open) in uses() {
            let disk = Disk::new(some_items);
            let program = open(&disk.path(r"item\b"));
            let deletion = disk.delete(r"item\b");
            assert_eq!(deletion, Err(Failure::InUse), "{way}: {how}");
            // Not half deleted: it can be opened anew, and is there when the program ends.
            drop(program);
            assert_eq!(
                fs::read(disk.path(r"item\b")).unwrap(),
                b"b",
                "{way}: {how}"
            );

            let program = open(&disk.path(r"item\sub\deep\d"));
            let (deletion, log) = disk.delete_if("item", |_| true);
            assert_eq!(deletion, partial(4), "{way}: {how}");
            assert_eq!(log.paths(), set(&ALL), "{way}: {how}");
            drop(program);
            let stays = set(&["sub", r"sub\deep", r"sub\deep\d"]);
            assert_eq!(disk.left("item"), stays, "{way}: {how}");
            assert_eq!(
                fs::read(disk.path(r"item\sub\deep\d")).unwrap(),
                br"sub\deep\d"
            );
            assert_eq!(disk.delete("item"), WHOLE, "{way}: {how}");
        }
    });
}

/// A program that waits until this is dropped, from a file made for it.
struct Running(Child);

impl Running {
    fn new(path: &Path, current: &Path) -> Self {
        fs::copy(r"C:\Windows\System32\cmd.exe", path).unwrap();
        let mut program = Command::new(path);
        program
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir(current);
        Self(program.spawn().unwrap())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // It may have ended by itself.
        _ = self.0.kill();
        _ = self.0.wait();
    }
}

#[test]
fn a_running_program_stays() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let path = disk.path(r"item\sub\program.exe");
        let running = Running::new(&path, disk.folder.path());
        let content = fs::read(&path).unwrap();
        set_read_only(&path);

        let deletion = disk.delete(r"item\sub\program.exe");
        assert_eq!(deletion, Err(Failure::InUse), "{way}");
        assert_eq!(disk.delete("item"), partial(3), "{way}");

        assert_eq!(disk.left("item"), set(&["sub", r"sub\program.exe"]));
        assert_eq!(fs::read(&path).unwrap(), content);
        assert!(is_read_only(&path), "{way}");
        drop(running);
        // Windows lets go of a program a moment after its end.
        let ended = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            disk.delete("item") == WHOLE
        });
        assert!(ended, "{way}");
    });
}

#[test]
fn a_file_in_use_alone_in_a_folder_is_an_error_and_not_a_part() {
    let disk = Disk::new(|root| {
        fs::create_dir(root.join("item")).unwrap();
        fs::write(root.join(r"item\only"), "text").unwrap();
    });
    let _program = open_as(&disk.path(r"item\only"), FILE_READ_DATA, SHARE_ALL);
    assert_eq!(disk.delete("item"), Err(Failure::InUse));
    assert_eq!(disk.left("item"), set(&["only"]));
}

#[test]
fn a_folder_in_which_a_program_works_stays_without_its_content() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        // As Windows opens the current folder of a program.
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let program = open_as(&disk.path(r"item\sub"), FILE_LIST_DIRECTORY, share);
        let (deletion, log) = disk.delete_if("item", |_| true);
        assert_eq!(deletion, partial(2), "{way}");
        assert_eq!(disk.left("item"), set(&["sub"]), "{way}");
        assert_eq!(log.paths(), set(&ALL));
        drop(program);

        let disk = Disk::new(some_items);
        let _program = open_as(&disk.path("item"), FILE_LIST_DIRECTORY, share);
        assert_eq!(disk.delete("item"), Err(Failure::InUse), "{way}");
        assert_eq!(disk.left("item"), set(&ALL));
    });
}

#[test]
fn a_folder_that_a_program_only_watches_goes() {
    let disk = Disk::new(some_items);
    // As Explorer does with the folder it shows.
    let _item = open_as(&disk.path("item"), FILE_LIST_DIRECTORY, SHARE_ALL);
    let _sub = open_as(&disk.path(r"item\sub"), FILE_LIST_DIRECTORY, SHARE_ALL);
    assert_eq!(disk.delete("item"), WHOLE);
    assert_eq!(disk.left("."), set(&["beside"]));
}

/// A handle that only asks is not a file in use, and Windows does not tell that it is there.
#[test]
fn the_whole_is_gone_when_it_is_said_so() {
    for item in ["item", r"item\a"] {
        let disk = Disk::new(some_items);
        let asking = open_as(&disk.path(item), FILE_READ_ATTRIBUTES, SHARE_ALL);
        assert_eq!(disk.delete(item), WHOLE);
        assert!(!is_listed(&disk.path(item)));
        fs::write(disk.path("item 2"), "the disk still works").unwrap();
        drop(asking);

        // Without flags the name stays until the last handle is closed.
        let _old = old_disk();
        let disk = Disk::new(some_items);
        let asking = open_as(&disk.path(item), FILE_READ_ATTRIBUTES, SHARE_ALL);
        assert_eq!(disk.delete(item), partial(1));
        assert!(is_listed(&disk.path(item)));
        drop(asking);
        assert!(!is_listed(&disk.path(item)));
    }

    let _old = old_disk();
    let disk = Disk::new(some_items);
    let asking = open_as(&disk.path(r"item\sub\c"), FILE_READ_ATTRIBUTES, SHARE_ALL);
    assert_eq!(disk.delete("item"), partial(3));
    assert_eq!(disk.left("item"), set(&["sub", r"sub\c"]));
    drop(asking);
}

#[test]
fn read_only_does_not_stop_it_and_stays_on_other_names() {
    both_ways(|way| {
        let disk = Disk::new(|root| {
            some_items(root);
            for (name, other) in [("a", "other a"), (r"sub\deep\d", "other d")] {
                fs::hard_link(root.join("item").join(name), root.join(other)).unwrap();
            }
            for name in ["a", r"sub\c", r"sub\deep\d", r"sub\deep", "sub", ""] {
                set_read_only(&root.join("item").join(name));
            }
            fs::write(root.join("file"), "file").unwrap();
            fs::hard_link(root.join("file"), root.join("other file")).unwrap();
            set_read_only(&root.join("file"));
        });
        assert_eq!(disk.delete("file"), WHOLE, "{way}");
        assert_eq!(disk.delete("item"), WHOLE, "{way}");
        let stays = set(&["beside", "other a", "other d", "other file"]);
        assert_eq!(disk.left("."), stays, "{way}");
        for (name, content) in [
            ("other a", "a"),
            ("other d", r"sub\deep\d"),
            ("other file", "file"),
        ] {
            assert!(is_read_only(&disk.path(name)), "{way}: {name}");
            assert_eq!(fs::read(disk.path(name)).unwrap(), content.as_bytes());
        }
    });
}

#[test]
fn read_only_is_as_before_where_the_deletion_fails() {
    both_ways(|way| {
        let disk = Disk::new(|root| {
            some_items(root);
            set_read_only(&root.join(r"item\a"));
            set_read_only(&root.join(r"item\sub"));
        });
        // One that is found only by the deletion itself, after the attribute is lifted.
        let view = View::of(&disk.path(r"item\a"));
        let late = disk.path(r"item\sub\late");
        at(Step::FolderEmptied, || {});
        at(Step::FolderEmptied, move || fs::write(late, "new").unwrap());
        assert_eq!(disk.delete("item"), partial(4), "{way}");
        assert_eq!(disk.left("item"), set(&["a", "sub", r"sub\late"]));
        assert!(is_read_only(&disk.path(r"item\a")), "{way}");
        assert!(is_read_only(&disk.path(r"item\sub")), "{way}");
        assert_eq!(disk.delete(r"item\a"), Err(Failure::InUse), "{way}");
        assert!(is_read_only(&disk.path(r"item\a")), "{way}");
        drop(view);
    });
}

/// Where the disk can delete what is read-only, nothing is lifted, not even for a moment.
#[test]
fn read_only_is_lifted_only_where_it_must_be() {
    let lifted = |old: bool| {
        let _old = old.then(old_disk);
        let disk = Disk::new(|root| {
            some_items(root);
            set_read_only(&root.join(r"item\a"));
        });
        at(Step::ReadOnlyLifted, || {});
        assert_eq!(disk.delete("item"), WHOLE);
        !forget(Step::ReadOnlyLifted)
    };
    assert!(!lifted(false));
    assert!(lifted(true));
}

#[test]
fn a_link_goes_and_what_it_leads_to_stays() {
    both_ways(|way| {
        let disk = Disk::new(|root| {
            some_items(root);
            fs::create_dir_all(root.join(r"target\inner")).unwrap();
            fs::write(root.join(r"target\inner\file"), "kept").unwrap();
            junction(&root.join("link"), &root.join("target"));
            junction(&root.join(r"item\link"), &root.join("target"));
            junction(&root.join(r"item\sub\up"), root);
            junction(&root.join(r"item\nowhere"), &root.join("gone"));
            // Not everyone may make these.
            for (link, target) in [(r"item\to file", "beside"), (r"item\to folder", "target")] {
                let (link, target) = (root.join(link), root.join(target));
                let made = if target.is_dir() {
                    std::os::windows::fs::symlink_dir(target, link)
                } else {
                    std::os::windows::fs::symlink_file(target, link)
                };
                if let Err(error) = made {
                    let denied = error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32);
                    let in_ci = std::env::var_os("GITHUB_ACTIONS").is_some();
                    assert!(denied && !in_ci, "no symbolic link: {error}");
                    let _ = writeln!(std::io::stderr(), "skipped: no symbolic link: {error}");
                }
            }
        });
        let (deletion, log) = disk.delete_if("link", |_| panic!("asked about a link"));
        assert_eq!((deletion, log.calls.len()), (WHOLE, 0), "{way}");
        let (deletion, log) = disk.delete_if("item", |_| true);
        assert_eq!(deletion, WHOLE, "{way}");
        for (path, state) in &log.calls {
            assert!(!path.contains("inner"), "{path}");
            let link = ["link", "up", "nowhere", "to file", "to folder"];
            let is_link = link.contains(&path.rsplit('\\').next().unwrap());
            assert_eq!(state.kind == Kind::Link, is_link, "{path}");
        }
        let stays = set(&["beside", "target", r"target\inner", r"target\inner\file"]);
        assert_eq!(disk.left("."), stays, "{way}");
        assert_eq!(fs::read(disk.path(r"target\inner\file")).unwrap(), b"kept");
        assert_eq!(fs::read(disk.path("beside")).unwrap(), b"beside");
    });
}

/// The folder becomes a link to one where the same file has the same name, so that neither the
/// name nor the id tells them apart.
#[test]
fn nothing_is_deleted_through_a_folder_that_becomes_a_link_meanwhile() {
    both_ways(|way| {
        let disk = Disk::new(|root| {
            fs::create_dir_all(root.join(r"item\sub")).unwrap();
            fs::create_dir(root.join("elsewhere")).unwrap();
            fs::write(root.join(r"item\sub\one"), "one").unwrap();
            fs::write(root.join(r"item\sub\two"), "two").unwrap();
            fs::hard_link(root.join(r"item\sub\two"), root.join(r"elsewhere\two")).unwrap();
        });
        let (sub, elsewhere) = (disk.path(r"item\sub"), disk.path("elsewhere"));
        // The folder, its first file, and then the second.
        let becomes = move || {
            fs::remove_file(sub.join("two")).unwrap();
            turn_into_junction(&sub, &elsewhere);
        };
        let happens = || at_third_entry(becomes);
        let (deletion, log) = disk.delete_after("item", happens, |_| true);
        assert_eq!(log.paths(), set(&["sub", r"sub\one"]), "{way}");
        assert_eq!(fs::read(disk.path(r"elsewhere\two")).unwrap(), b"two");
        assert_eq!(deletion, partial(2), "{way}");
        assert_eq!(disk.left("item"), set(&["sub"]), "{way}");
    });
}

/// What was approved is a folder, and that is no longer there.
#[test]
fn a_folder_that_becomes_a_link_once_it_is_empty_stays() {
    let disk = Disk::new(some_items);
    let (deep, item) = (disk.path(r"item\sub\deep"), disk.path("beside folder"));
    fs::create_dir(&item).unwrap();
    fs::write(item.join("kept"), "kept").unwrap();
    at(Step::FolderEmptied, move || {
        turn_into_junction(&deep, &item)
    });
    assert_eq!(disk.delete("item"), partial(3));
    assert_eq!(disk.left("item"), set(&["sub", r"sub\deep"]));
    assert!(disk.is_there(r"beside folder\kept"));
}

#[test]
fn a_file_with_several_names_loses_only_those_in_the_item() {
    both_ways(|way| {
        let disk = Disk::new(|root| {
            some_items(root);
            for other in [r"item\a too", r"item\sub\a too", "outside"] {
                fs::hard_link(root.join(r"item\a"), root.join(other)).unwrap();
            }
        });
        assert_eq!(disk.delete(r"item\a too"), WHOLE, "{way}");
        assert_eq!(fs::read(disk.path(r"item\a")).unwrap(), b"a");
        assert_eq!(disk.delete("item"), WHOLE, "{way}");
        assert_eq!(disk.left("."), set(&["beside", "outside"]), "{way}");
        assert_eq!(fs::read(disk.path("outside")).unwrap(), b"a");
    });
}

/// Longer than Windows takes to move its clock on, and than a file counts as just written.
fn next_instant() {
    std::thread::sleep(Duration::from_millis(150));
}

/// What was agreed to is what `state` said last.
#[test]
fn an_item_that_changed_since_it_was_looked_at_is_not_deleted() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let path = disk.path(r"item\a");
        let none = &mut |_: &Entry<'_>| -> bool { panic!("asked about a file") };

        // In the same second, with the same size.
        let held = disk.checked(r"item\a");
        next_instant();
        fs::write(&path, "b").unwrap();
        assert_other(disk.platform.delete(held, none));
        assert_eq!(fs::read(&path).unwrap(), b"b", "{way}");

        // With the date put back, too.
        next_instant();
        let held = disk.checked(r"item\a");
        let date = fs::metadata(&path).unwrap().modified().unwrap();
        next_instant();
        fs::write(&path, "c").unwrap();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(date).unwrap();
        drop(file);
        assert_other(disk.platform.delete(held, none));
        assert_eq!(fs::read(&path).unwrap(), b"c", "{way}");

        // Nobody has looked at all.
        assert_other(disk.platform.delete(disk.open(r"item\a"), none));
        let mut yes = |_: &Entry<'_>| true;
        assert_other(disk.platform.delete(disk.open("item"), &mut yes));

        // Moved: what was asked for is no longer there, and what is there was not asked for.
        for item in ["item", r"item\a"] {
            let held = disk.checked(item);
            fs::rename(disk.path(item), disk.path("moved")).unwrap();
            fs::write(disk.path(item), "another").unwrap();
            assert_other(disk.platform.delete(held, &mut yes));
            assert_eq!(fs::read(disk.path(item)).unwrap(), b"another");
            fs::remove_file(disk.path(item)).unwrap();
            fs::rename(disk.path("moved"), disk.path(item)).unwrap();
        }
        assert_eq!(disk.left("item"), set(&ALL), "{way}");
        // One with nothing in it whose place would tell.
        fs::create_dir(disk.path("empty")).unwrap();
        let held = disk.checked("empty");
        fs::rename(disk.path("empty"), disk.path("moved")).unwrap();
        assert_other(disk.platform.delete(held, &mut yes));
        assert!(disk.is_there("moved"));

        // A folder in which a link took the place of the item.
        let held = disk.checked(r"item\sub\deep");
        for name in ["d", "e"] {
            fs::remove_file(disk.path(r"item\sub\deep").join(name)).unwrap();
        }
        fs::create_dir(disk.path("target")).unwrap();
        fs::write(disk.path(r"target\file"), "kept").unwrap();
        turn_into_junction(&disk.path(r"item\sub\deep"), &disk.path("target"));
        assert_other(disk.platform.delete(held, &mut yes));
        assert_eq!(disk.left("target"), set(&["file"]), "{way}");
        assert!(disk.is_there(r"item\sub\deep"));
    });
}

/// Dates do not tell two writes of the same instant: only the journal of the volume does, where
/// there is one.
#[test]
fn an_item_written_twice_in_an_instant_is_not_deleted() {
    let disk = Disk::new(some_items);
    write_twice(&disk, "it was changed since it was looked at");
    make_old(&disk.path(r"item\a"));
    let held = disk.checked(r"item\a");
    assert_eq!(disk.platform.delete(held, &mut |_| true), WHOLE);
}

/// Writes `item\a` twice with the same dates, with a look at it between the two, and asks to
/// delete it: it is refused for `why`.
fn write_twice(disk: &Disk, why: &str) {
    let path = disk.path(r"item\a");
    fs::write(&path, "1").unwrap();
    let first = dates(&path);
    // The clock stands where the file was written, however long all this takes.
    let _now = freeze_clock(first.written);
    let held = disk.checked(r"item\a");
    fs::write(&path, "2").unwrap();
    put_back(&path, first);
    assert_eq!(dates(&path), first);
    let mut none = |_: &Entry<'_>| -> bool { panic!("asked about a file") };
    let refused = disk.platform.delete(held, &mut none);
    assert!(
        matches!(&refused, Err(Failure::Other(said)) if said.starts_with(why)),
        "{refused:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"2");
}

/// Nothing tells it from one written again right after it was looked at.
#[test]
fn without_a_journal_a_file_just_written_is_not_deleted() {
    let _none = no_journal();
    let disk = Disk::new(some_items);
    write_twice(&disk, "it was written a moment ago");
    let path = disk.path(r"item\a");
    let mut yes = |_: &Entry<'_>| true;
    fs::write(&path, "3").unwrap();
    let written = dates(&path).written;
    let now = freeze_clock(written);
    assert_other(disk.platform.delete(disk.checked(r"item\a"), &mut yes));
    assert_eq!(fs::read(&path).unwrap(), b"3");
    drop(now);
    // Longer after it than a file counts as just written.
    let _later = freeze_clock(written + 10_000_000);
    let deletion = disk.platform.delete(disk.checked(r"item\a"), &mut yes);
    assert_eq!(deletion, WHOLE);
    // What is in a folder is held from the moment its state is read.
    fs::write(disk.path(r"item\b"), "new").unwrap();
    assert_eq!(disk.delete("item"), WHOLE);
}

#[test]
fn an_item_that_somebody_deleted_meanwhile_is_missing() {
    let disk = Disk::new(some_items);
    for item in [r"item\a", "item"] {
        let held = disk.checked(item);
        if item == "item" {
            fs::remove_dir_all(disk.path(item)).unwrap();
        } else {
            fs::remove_file(disk.path(item)).unwrap();
        }
        let deletion = disk.platform.delete(held, &mut |_| true);
        assert_eq!(deletion, Err(Failure::Missing), "{item}");
    }
}

/// From the reading of its state on, an entry is as it was told.
#[test]
fn nobody_reaches_an_entry_between_its_state_and_its_deletion() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let (deletion, log) = disk.delete_if("item", |path| {
            let path = disk.path(&format!(r"item\{path}"));
            if path.is_dir() {
                assert!(fs::rename(&path, disk.path("away")).is_err(), "{way}");
            } else {
                let write = OpenOptions::new().append(true).open(&path);
                assert_eq!(write.unwrap_err().raw_os_error(), Some(32), "{way}");
                assert!(fs::rename(&path, disk.path("away")).is_err(), "{way}");
                assert!(fs::remove_file(&path).is_err(), "{way}");
            }
            true
        });
        assert_eq!((deletion, log.calls.len()), (WHOLE, 8), "{way}");
    });
}

/// Only a provider can make such entries, so here the listing alone says that they are.
#[test]
fn what_is_only_in_the_cloud_is_told_and_never_fetched() {
    for attribute in [
        FILE_ATTRIBUTE_RECALL_ON_OPEN,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    ] {
        let disk = Disk::new(some_items);
        let _listed = list_as("a", attribute);
        let (deletion, log) = disk.delete_if("item", |_| true);
        assert_eq!(deletion, WHOLE);
        assert!(
            log.calls
                .iter()
                .all(|(path, state)| state.cloud == (path == "a"))
        );
        drop(_listed);

        // Listing it would ask the provider for what is in it.
        let disk = Disk::new(some_items);
        let held = disk.checked("item");
        let _listed = list_as("deep", attribute);
        let mut log = Log::default();
        let deletion = disk.platform.delete(held, &mut |entry| {
            log.take(entry);
            true
        });
        assert_eq!(deletion, partial(3));
        assert_eq!(
            log.paths(),
            set(&["a", "b", "sub", r"sub\c", r"sub\deep", "z"])
        );
        assert_eq!(disk.left("item").len(), 4);

        let deletion = disk
            .platform
            .delete(disk.checked(r"item\sub\deep"), &mut |_| true);
        assert_other(deletion);
        assert_eq!(disk.left("item").len(), 4);
        drop(_listed);
    }
}

#[test]
fn paths_longer_than_260_are_deleted() {
    both_ways(|way| {
        let names: Vec<String> = (0..7).map(|n| format!("{n}{}", "x".repeat(200))).collect();
        let disk = Disk::new(|root| {
            let mut path = verbatim(root).join("item");
            fs::create_dir(&path).unwrap();
            for name in &names {
                path.push(name);
                fs::create_dir(&path).unwrap();
                fs::write(path.join("file"), "text").unwrap();
            }
        });
        let below = format!(r"item\{}", names.join(r"\"));
        assert_eq!(disk.delete(&format!(r"{below}\file")), WHOLE, "{way}");
        assert_eq!(disk.delete(&below), WHOLE, "{way}");
        assert_eq!(disk.left("item").len(), 6 + 6);
        assert_eq!(disk.delete("item"), WHOLE, "{way}");
        assert!(!disk.is_there("item"));
    });
}

#[test]
fn a_thousand_folders_deep_is_deleted() {
    const DEPTH: usize = 1_000;
    let make = |root: &Path| {
        let mut path = verbatim(root).join("item").into_os_string();
        fs::create_dir(&path).unwrap();
        for _ in 0..DEPTH {
            for beside in [r"\a", r"\z"] {
                let mut file = path.clone();
                file.push(beside);
                fs::write(file, "text").unwrap();
            }
            path.push(r"\d");
            fs::create_dir(&path).unwrap();
        }
        path.push(r"\last");
        fs::write(&path, "deep").unwrap();
    };
    // On a stack that recursion over so many folders would not fit.
    let deleting = std::thread::Builder::new().stack_size(256 * 1024);
    let deleting = deleting.spawn(move || {
        let disk = Disk::new(make);
        // The deepest file stays with every folder around it.
        let (deletion, log) = disk.delete_if("item", |path| !path.ends_with("last"));
        assert_eq!(log.calls.len(), 3 * DEPTH + 1);
        assert_eq!(deletion, partial(DEPTH as u64 + 2));
        assert_eq!(disk.delete("item"), WHOLE);
        assert_eq!(disk.left("."), set(&[]));
    });
    deleting.unwrap().join().unwrap();
}

fn open_handles() -> u32 {
    let mut count = 0;
    // SAFETY: the handle stands for this process and `count` is writable.
    let read = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    assert_ne!(read, 0);
    count
}

#[test]
fn a_hundred_thousand_files_are_deleted_without_holding_them() {
    const FILES: usize = 100_000;
    let disk = Disk::new(|root| {
        for folder in 0..10 {
            let folder = root.join(format!(r"item\{folder}"));
            fs::create_dir_all(&folder).unwrap();
            for file in 0..FILES / 10 {
                File::create(folder.join(file.to_string())).unwrap();
            }
        }
    });
    let (mut calls, mut handles) = (0, 0);
    let deletion = disk.platform.delete(disk.checked("item"), &mut |_| {
        calls += 1;
        if calls % 1_000 == 0 {
            handles = open_handles().max(handles);
        }
        true
    });
    assert_eq!((deletion, calls), (WHOLE, FILES + 10));
    assert!(!disk.is_there("item"));
    // Other tests of this process hold some too.
    assert!(handles < 10_000, "{handles}");
}

/// Where the content is that a junction leads to, as Windows says it.
fn target_of(link: &Path) -> PathBuf {
    fs::read_link(link).unwrap()
}

/// Lets `act` change what is at `path` without a trace in any of its dates.
fn keeping_dates(path: &Path, act: impl FnOnce()) {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap();
    let size = mem::size_of::<FILE_BASIC_INFO>() as u32;
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: the handle is open and `info` is writable for the size passed.
    let read = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut info).cast(),
            size,
        )
    };
    assert_ne!(read, 0);
    act();
    // SAFETY: the handle is open and `info` is readable for the size passed.
    let set = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw const info).cast(),
            size,
        )
    };
    assert_ne!(set, 0);
}

#[test]
fn a_link_that_leads_elsewhere_by_now_stays() {
    both_ways(|way| {
        let disk = Disk::new(|root| {
            some_items(root);
            for folder in ["target", "other"] {
                fs::create_dir(root.join(folder)).unwrap();
                fs::write(root.join(folder).join("file"), "kept").unwrap();
            }
            junction(&root.join("link"), &root.join("target"));
            junction(&root.join(r"item\link"), &root.join("target"));
        });
        let other = disk.path("other");
        // While the caller makes up its mind.
        let (deletion, _) = disk.delete_if("item", |path| {
            if path == "link" {
                turn_into_junction(&disk.path(r"item\link"), &other);
            }
            true
        });
        assert_eq!(deletion, partial(2), "{way}");
        assert_eq!(disk.left("item"), set(&["link"]), "{way}");
        assert_eq!(target_of(&disk.path(r"item\link")), other);

        // After it was looked at, in the same instant.
        let _none = no_journal();
        let held = disk.checked("link");
        let link = disk.path("link");
        keeping_dates(&link, || turn_into_junction(&link, &other));
        assert_other(disk.platform.delete(held, &mut |_| true));
        assert_eq!(target_of(&link), other, "{way}");
        assert_eq!(disk.delete("link"), WHOLE, "{way}");
        for folder in ["target", "other"] {
            assert_eq!(disk.left(folder), set(&["file"]), "{way}");
        }
    });
}

/// `item` with only a read-only file in it, and one beside it.
fn read_only_items(root: &Path) {
    fs::create_dir(root.join("item")).unwrap();
    for name in [r"item\only", "file"] {
        fs::write(root.join(name), "text").unwrap();
        set_read_only(&root.join(name));
    }
}

/// The file then goes or not, as Windows likes: what is said is what its folder lists.
#[test]
fn a_mark_that_cannot_be_taken_back_is_no_error() {
    let _old = old_disk();
    let _no_unmark = refuse(Change::Unmark, u32::MAX);
    let _no_again = refuse(Change::ReadOnlyAgain, u32::MAX);
    let disk = Disk::new(read_only_items);
    assert_eq!(disk.delete("file"), WHOLE);
    assert_eq!(disk.delete("item"), WHOLE);
    assert_eq!(disk.left("."), set(&[]));

    let disk = Disk::new(read_only_items);
    for (name, item, left) in [("file", "file", 1), (r"item\only", "item", 2)] {
        let asking = open_as(&disk.path(name), FILE_READ_ATTRIBUTES, SHARE_ALL);
        assert_eq!(disk.delete(item), partial(left), "{item}");
        assert!(is_listed(&disk.path(name)), "{item}");
        drop(asking);
        assert!(!is_listed(&disk.path(name)), "{item}");
    }
}

#[test]
fn a_file_that_stays_and_is_no_longer_read_only_is_told() {
    let _old = old_disk();
    let disk = Disk::new(read_only_items);
    let file = disk.path("file");
    let told = |item: &str| match disk.delete(item) {
        Err(Failure::Other(why)) => why.contains("no longer read-only"),
        other => panic!("{other:?}"),
    };

    // The second try works.
    let once = refuse(Change::ReadOnlyAgain, 1);
    assert!(!told("file"));
    assert!(is_read_only(&file));
    drop(once);

    let _never = refuse(Change::ReadOnlyAgain, u32::MAX);
    assert!(told("file"));
    assert!(!is_read_only(&file));
    assert!(told("item"));

    // Nor is it hidden by what stopped the deletion.
    set_read_only(&file);
    let view = View::of(&file);
    assert!(told("file"));
    drop(view);
    assert_eq!(disk.left("."), set(&["file", "item", r"item\only"]));
}

/// A filter can fail after the disk has done what it was asked.
#[test]
fn a_mark_that_was_made_and_reported_as_an_error_is_taken_back() {
    both_ways(|way| {
        for error in [
            ERROR_GEN_FAILURE,
            ERROR_ACCESS_DENIED,
            ERROR_INVALID_PARAMETER,
        ] {
            for once_writable in [false, true] {
                let way = format!("{way}, {error}, {once_writable}");
                let disk = Disk::new(read_only_items);
                let _marked = misreport(Change::Mark, u32::MAX, error);
                for (name, item) in [("file", "file"), (r"item\only", "item")] {
                    let _again = once_writable.then(|| refuse(Change::ReadOnlyAgain, 1));
                    let deletion = disk.delete(item);
                    assert!(deletion.is_err(), "{way}: {deletion:?}");
                    let path = disk.path(name);
                    assert_eq!(fs::read(&path).unwrap(), b"text", "{way}");
                    assert!(is_read_only(&path), "{way}");
                }
            }
        }

        // As a disk that does not know the flags would answer, which is then asked without.
        let disk = Disk::new(read_only_items);
        let once = misreport(Change::Mark, 1, ERROR_INVALID_PARAMETER);
        let deletion = disk.delete("file");
        assert_eq!(deletion.is_ok(), way == "with flags", "{deletion:?}");
        assert_eq!(disk.is_there("file"), deletion.is_err());
        drop(once);
    });
}

/// Neither error tells whether the file goes.
#[test]
fn where_a_mark_may_be_left_the_folder_tells_what_became_of_it() {
    both_ways(|way| {
        let _no_unmark = refuse(Change::Unmark, u32::MAX);
        for error in [ERROR_GEN_FAILURE, ERROR_INVALID_PARAMETER] {
            let _marked = misreport(Change::Mark, u32::MAX, error);
            let disk = Disk::new(read_only_items);
            assert_eq!(disk.delete("file"), WHOLE, "{way}, {error}");
            assert_eq!(disk.delete("item"), WHOLE, "{way}, {error}");
            assert_eq!(disk.left("."), set(&[]), "{way}, {error}");
        }

        let _never = refuse(Change::Mark, u32::MAX);
        let disk = Disk::new(read_only_items);
        assert_eq!(disk.delete("file"), partial(1), "{way}");
        assert_eq!(disk.delete("item"), partial(2), "{way}");
        assert_eq!(disk.left("."), set(&["file", "item", r"item\only"]));
        for name in ["file", r"item\only"] {
            assert!(is_read_only(&disk.path(name)), "{way}: {name}");
        }
    });
}

/// What is in it by then was never shown to anybody.
#[test]
fn a_folder_that_only_the_cloud_can_list_by_now_stays() {
    both_ways(|way| {
        for (name, stays, left) in [("deep", &["sub", r"sub\deep"][..], 3), ("item", &[], 1)] {
            let disk = Disk::new(some_items);
            let happens = || {
                // Once all is gone from the item itself, and before that from the deepest.
                let skipped = if name == "item" { 2 } else { 0 };
                for _ in 0..skipped {
                    at(Step::FolderEmptied, || {});
                }
                at(Step::FolderEmptied, move || {
                    mem::forget(list_as(name, FILE_ATTRIBUTE_RECALL_ON_OPEN));
                });
            };
            let (deletion, _) = disk.delete_after("item", happens, |_| true);
            drop(list_as(name, 0));
            assert_eq!(deletion, partial(left), "{way}: {name}");
            assert_eq!(disk.left("item"), set(stays), "{way}: {name}");
        }
    });
}

/// Nothing in it is asked for: listing it would bring it here.
#[test]
fn a_folder_that_only_the_cloud_can_list_once_approved_is_not_entered() {
    both_ways(|way| {
        for name in ["sub", "deep"] {
            let disk = Disk::new(some_items);
            let (deletion, log) = disk.delete_if("item", |path| {
                if path.ends_with(name) {
                    mem::forget(list_as(name, FILE_ATTRIBUTE_RECALL_ON_OPEN));
                }
                true
            });
            drop(list_as(name, 0));
            let (stays, left): (&[_], _) = match name {
                "sub" => (&ALL[2..7], 2),
                _ => (&["sub", r"sub\deep", r"sub\deep\d", r"sub\deep\e"], 3),
            };
            assert_eq!(deletion, partial(left), "{way}: {name}");
            assert_eq!(disk.left("item"), set(stays), "{way}: {name}");
            let inside = format!(r"{name}\");
            assert!(!log.paths().iter().any(|path| path.contains(&inside)));
        }
    });
}

#[test]
fn a_folder_only_in_the_cloud_that_somebody_deleted_is_missing() {
    let disk = Disk::new(some_items);
    let _listed = list_as("item", FILE_ATTRIBUTE_RECALL_ON_OPEN);
    let held = disk.checked("item");
    fs::remove_dir_all(disk.path("item")).unwrap();
    let deletion = disk.platform.delete(held, &mut |_| true);
    assert_eq!(deletion, Err(Failure::Missing));
}

#[test]
fn a_folder_only_in_the_cloud_is_refused_as_such_even_if_in_use() {
    let disk = Disk::new(some_items);
    let _listed = list_as("item", FILE_ATTRIBUTE_RECALL_ON_OPEN);
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let _program = open_as(&disk.path("item"), FILE_LIST_DIRECTORY, share);
    let deletion = disk.delete("item");
    let Err(Failure::Other(why)) = deletion else {
        panic!("{deletion:?}");
    };
    assert!(why.contains("cloud"), "{why}");
}

/// The folder was opened while it could be.
#[test]
fn what_is_left_is_counted_in_a_folder_that_can_no_longer_be_opened() {
    both_ways(|way| {
        let disk = Disk::new(some_items);
        let mut closed = None;
        let (deletion, _) = disk.delete_if("item", |path| {
            closed.get_or_insert_with(|| Closed::new(disk.path("item")));
            path == "a"
        });
        drop(closed);
        assert_eq!(deletion, partial(8), "{way}");
        assert_eq!(disk.left("item"), set(&ALL[1..]), "{way}");
    });
}

/// These tests delete: no name that the code under test gives them may lead out of their folder.
#[test]
fn no_path_is_made_from_what_is_not_a_plain_name() {
    let state = State {
        file_id: 1,
        kind: Kind::File,
        logical: 0,
        modified: 0,
        cloud: false,
    };
    let take = |name: &str| {
        let entry = Entry {
            folder: 0,
            name: name.as_bytes(),
            state,
        };
        catch_unwind(AssertUnwindSafe(|| Log::default().take(&entry)))
    };
    for name in [
        "", ".", "..", r"..\a", r"a\b", r"\a", "/a", "C:", r"C:\a", "a:b", "a\0", "a.", "a ",
        "a. .", "...", " ", "a\n", "a?", "NUL", "nul", "NUL.txt", "nul .a.b", "CON", "con.a",
        "PRN", "Aux.h", "COM1", "com1.txt", "COM0", "LPT9", "COM¹", "lpt³.a", "CONIN$", "conout$",
    ] {
        assert!(take(name).is_err(), "{name:?}");
    }
    for name in ["...a b", "a.NUL", "nul1", "COM", "COM10", "console", "COMa"] {
        assert_eq!(take(name).unwrap(), name);
    }
}

#[test]
fn a_folder_of_a_test_is_never_one_that_was_there() {
    let folder = TempDir::new().unwrap();
    let (link, target) = (folder.path().join("link"), folder.path().join("target"));
    new_folder(&target);
    junction(&link, &target);
    for path in [&link, &target, &link.join("a").join("b")] {
        let made = catch_unwind(AssertUnwindSafe(|| new_folder(path)));
        assert!(made.is_err(), "{}", path.display());
    }
    assert_eq!(on_disk(&target), set(&[]));
}
