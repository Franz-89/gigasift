//! Opening what was scanned and reading what it is, in temporary folders, which these tests
//! expect to be on NTFS.

#![cfg(windows)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::ops::ControlFlow;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use gigasift_actions::{Failure, Kind, State};
use gigasift_core::scan::{Method, Progress, ScanOutcome, Scanner};
use gigasift_core::tree::{NodeId, Tree};
use gigasift_win::act::{Held, WinPlatform, list_as};
use gigasift_win::walk::WalkScanner;
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_FLAG_BACKUP_SEMANTICS, GetShortPathNameW,
};

#[path = "support/junction.rs"]
mod junction;
#[path = "support/scanned.rs"]
mod scanned;
#[path = "support/setup.rs"]
mod setup;

use junction::junction;
use junction::turn_into_junction;
use scanned::scanned_state;
use setup::{Closed, verbatim};

/// A path below the root, one name per component.
type Key = Vec<Vec<u8>>;

fn scan(root: &Path) -> ScanOutcome {
    let scanner = WalkScanner {
        root: root.to_path_buf(),
        threads: 2,
    };
    scanner.scan(&Progress::default()).unwrap()
}

fn platform_for(root: &Path, scan: &ScanOutcome) -> WinPlatform {
    WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method).unwrap()
}

/// A scanned folder and what acts on it.
struct Scanned {
    root: PathBuf,
    tree: Tree,
    platform: WinPlatform,
}

impl Scanned {
    fn new(root: &Path) -> Self {
        let outcome = scan(root);
        Self {
            root: root.to_path_buf(),
            platform: platform_for(root, &outcome),
            tree: outcome.tree,
        }
    }

    fn open_bytes(&self, below: &[&[u8]]) -> Result<Held, Failure> {
        let mut path = vec![self.root.as_os_str().as_encoded_bytes()];
        path.extend(below);
        self.platform.open(&path)
    }

    fn open(&self, below: &[&str]) -> Result<Held, Failure> {
        let below: Vec<&[u8]> = below.iter().map(|name| name.as_bytes()).collect();
        self.open_bytes(&below)
    }

    fn state(&self, below: &[&str]) -> State {
        self.platform.state(&self.open(below).unwrap()).unwrap()
    }

    fn contents(&self, below: &[&str]) -> Result<BTreeMap<Key, State>, Failure> {
        contents(&self.platform, &self.open(below).unwrap())
    }

    fn node(&self, below: &[&str]) -> NodeId {
        below.iter().fold(self.tree.root(), |node, name| {
            self.tree
                .children(node)
                .find(|&child| self.tree.name(child) == name.as_bytes())
                .unwrap_or_else(|| panic!("the scan has no {name}"))
        })
    }
}

/// What a folder holds, by path, checking that each entry comes once and after its folder.
fn contents(platform: &WinPlatform, held: &Held) -> Result<BTreeMap<Key, State>, Failure> {
    let mut found = BTreeMap::new();
    let mut folders: Vec<Option<Key>> = vec![Some(Vec::new())];
    platform.contents(held, &mut |entry| {
        let folder = &folders[entry.folder as usize];
        let mut path = folder.clone().expect("an entry in something not a folder");
        path.push(entry.name.to_vec());
        folders.push((entry.state.kind == Kind::Directory).then(|| path.clone()));
        assert!(found.insert(path, entry.state).is_none(), "listed twice");
        ControlFlow::Continue(())
    })?;
    Ok(found)
}

/// Everything a scan has below a node, by path.
fn scanned_below(tree: &Tree, top: NodeId) -> BTreeMap<Key, State> {
    let mut found = BTreeMap::new();
    let mut pending = vec![(top, Vec::new())];
    while let Some((folder, path)) = pending.pop() {
        for child in tree.children(folder) {
            let mut key: Key = path.clone();
            key.push(tree.name(child).to_vec());
            found.insert(key.clone(), scanned_state(tree, child));
            pending.push((child, key));
        }
    }
    found
}

/// What the actions compare of a state: the id where it lasts, and the size and date of files.
fn compared(platform: &WinPlatform, scanned: &State, state: &State) -> impl PartialEq + use<> {
    let file = state.kind == Kind::File;
    (
        platform
            .lasting_id(scanned.file_id)
            .then_some(state.file_id),
        state.kind,
        state.logical,
        file.then_some(state.modified),
        state.cloud,
    )
}

fn write(path: &Path, size: usize) {
    fs::write(path, vec![b'a'; size]).unwrap();
}

/// Written past the capture of the test runner, which would hide it.
fn skipped(why: &str) {
    let _ = writeln!(std::io::stderr(), "skipped: {why}");
}

#[track_caller]
fn assert_other<T: std::fmt::Debug>(result: Result<T, Failure>, what: &dyn std::fmt::Debug) {
    assert!(
        matches!(result, Err(Failure::Other(_))),
        "{what:?}: {result:?}"
    );
}

/// `sub\file` of 5 bytes, `sub\deeper\other`, and `top`.
fn some_files() -> TempDir {
    let folder = TempDir::new().unwrap();
    let root = folder.path();
    fs::create_dir_all(root.join(r"sub\deeper")).unwrap();
    write(&root.join(r"sub\file"), 5);
    write(&root.join(r"sub\deeper\other"), 700);
    write(&root.join("top"), 0);
    folder
}

#[test]
fn an_item_is_what_the_scan_saw() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());

    let file = disk.state(&["sub", "file"]);
    let written = fs::metadata(folder.path().join(r"sub\file")).unwrap();
    let written = written.modified().unwrap();
    let written = written.duration_since(std::time::UNIX_EPOCH).unwrap();
    assert_eq!(file, scanned_state(&disk.tree, disk.node(&["sub", "file"])));
    assert_eq!((file.kind, file.logical), (Kind::File, 5));
    assert_eq!(file.modified, written.as_secs() as i64);
    assert!(!file.cloud);

    let sub = disk.state(&["sub"]);
    assert_eq!((sub.kind, sub.logical), (Kind::Directory, 0));
}

#[test]
fn a_name_that_is_not_exactly_that_of_the_disk_is_refused() {
    let folder = some_files();
    // Real names, which only paths taken as they are can lead to.
    let dot = verbatim(folder.path()).join("dot.");
    fs::create_dir(&dot).unwrap();
    write(&dot.join("file"), 1);
    write(&verbatim(folder.path()).join("space "), 1);
    let root = folder.path();
    fs::create_dir(root.join("Größe")).unwrap();
    write(&root.join(r"Größe\file"), 1);
    write(&root.join("sub:stream"), 3);
    let disk = Scanned::new(root);
    assert!(disk.open(&["sub", "file"]).is_ok());

    for name in [
        "Sub",
        "SUB",
        "sub.",
        "sub ",
        "sub..",
        ".",
        "..",
        "",
        r"sub\",
        "sub/",
        r".\sub",
        "sub:",
        "sub:stream",
        "sub::$DATA",
        "sub:$I30:$INDEX_ALLOCATION",
        "sub\0",
        "GRÖßE",
        "gRÖße",
        "dot.",
        "s?b",
        "*",
    ] {
        assert_other(disk.open(&[name]), &name);
        assert_other(disk.open(&[name, "file"]), &name);
    }
    for name in [
        "FILE",
        "file.",
        "file ",
        "file:",
        "file::$DATA",
        r"deeper\other",
        "deeper/other",
        "..",
        r"..\top",
    ] {
        assert_other(disk.open(&["sub", name]), &name);
    }
    assert_other(disk.open(&["space "]), &"space ");
    // The root as an item, no path at all and another root.
    assert_other(disk.open(&[]), &"the root");
    assert_other(disk.platform.open(&[]), &"nothing");
    assert_other(disk.platform.open(&[b"C:\\other", b"sub"]), &"another root");
}

#[test]
fn a_short_name_is_refused() {
    let folder = TempDir::new().unwrap();
    let root = verbatim(folder.path());
    fs::create_dir(root.join("a rather long folder name")).unwrap();
    write(
        &root.join(r"a rather long folder name\and a long file name.text"),
        9,
    );
    let long = root.join(r"a rather long folder name\and a long file name.text");
    let wide: Vec<u16> = long.as_os_str().encode_wide().chain([0]).collect();
    let mut short = [0u16; 1024];
    // SAFETY: the path is null-terminated and `short` is writable for the length passed.
    let length = unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), 1024) } as usize;
    assert!(length > 0 && length < short.len());
    let short = PathBuf::from(OsString::from_wide(&short[..length]));
    let file = short.file_name().unwrap().to_str().unwrap();
    let sub = short.parent().unwrap().file_name().unwrap();
    let sub = sub.to_str().unwrap();
    if !file.contains('~') || !sub.contains('~') {
        skipped("this volume gives no short names");
        return;
    }
    let disk = Scanned::new(folder.path());

    assert!(short.exists());
    assert_other(disk.open(&[sub]), &sub);
    assert_other(disk.open(&[sub, "and a long file name.text"]), &sub);
    assert_other(disk.open(&["a rather long folder name", file]), &file);
}

#[test]
fn bytes_that_are_no_name_are_refused() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());

    for bytes in [
        &b"\xff"[..],
        b"sub\xff",
        b"\x80",
        b"\xc3",
        b"s\xc0\xb5b",
        b"\xf5\x80\x80\x80",
        // One character as two halves, which is not how its name comes from the disk.
        b"\xed\xa0\xbd\xed\xb8\x80",
    ] {
        assert_other(disk.open_bytes(&[bytes]), &bytes);
        assert_other(disk.open_bytes(&[bytes, b"file"]), &bytes);
    }
}

#[test]
fn a_name_that_is_not_unicode_is_opened() {
    let folder = TempDir::new().unwrap();
    let name = OsString::from_wide(&[0x61, 0xD800, 0x62]);
    fs::create_dir(folder.path().join(&name)).unwrap();
    write(&folder.path().join(&name).join(&name), 321);
    let disk = Scanned::new(folder.path());
    let name = name.as_encoded_bytes();

    let held = disk.open_bytes(&[name, name]).unwrap();
    let above = disk.open_bytes(&[name]).unwrap();

    assert_eq!(disk.platform.state(&held).unwrap().logical, 321);
    let below = contents(&disk.platform, &above).unwrap();
    assert_eq!(below.into_keys().collect::<Vec<_>>(), [[name.to_vec()]]);
}

#[test]
fn a_link_is_opened_itself_and_never_gone_through() {
    let folder = some_files();
    let root = folder.path();
    junction(&root.join("junction"), &root.join("sub"));
    let disk = Scanned::new(root);

    let link = disk.state(&["junction"]);
    assert_eq!((link.kind, link.logical), (Kind::Link, 0));
    let below = disk.open(&["junction", "file"]);
    assert_eq!(below.unwrap_err(), Failure::Missing);
    let below = disk.open(&["junction", "deeper", "other"]);
    assert_eq!(below.unwrap_err(), Failure::Missing);
    // Not a folder that can be listed either.
    assert_other(disk.contents(&["junction"]), &"junction");
    // The name still counts first.
    assert_other(disk.open(&["Junction", "file"]), &"Junction");
}

#[test]
fn a_link_closed_to_everyone_is_still_nothing_to_go_through() {
    let folder = some_files();
    let link = folder.path().join("closed");
    junction(&link, &folder.path().join("sub"));
    // As Windows does with the junctions it keeps for old programs.
    let _closed = Closed::new(link);
    let disk = Scanned::new(folder.path());

    let below = disk.open(&["closed", "file"]);
    assert_eq!(below.unwrap_err(), Failure::Missing);
    assert_eq!(disk.state(&["closed"]).kind, Kind::Link);
}

#[test]
fn nothing_there_or_a_file_for_a_folder_is_missing() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());

    for path in [
        &["gone"][..],
        &["sub", "gone"],
        &["gone", "file"],
        &["top", "file"],
        &["sub", "file", "file"],
    ] {
        assert_eq!(disk.open(path).unwrap_err(), Failure::Missing, "{path:?}");
    }
    fs::remove_file(folder.path().join("top")).unwrap();
    assert_eq!(disk.open(&["top"]).unwrap_err(), Failure::Missing);
}

#[test]
fn another_folder_in_place_of_the_root_is_refused() {
    let folder = TempDir::new().unwrap();
    let root = folder.path().join("root");
    fs::create_dir(&root).unwrap();
    write(&root.join("file"), 5);
    let disk = Scanned::new(&root);

    fs::rename(&root, folder.path().join("away")).unwrap();
    assert_other(disk.open(&["file"]), &"no root");
    fs::create_dir(&root).unwrap();
    write(&root.join("file"), 5);
    assert_other(disk.open(&["file"]), &"another root");

    fs::remove_dir_all(&root).unwrap();
    junction(&root, &folder.path().join("away"));
    assert!(disk.open(&["file"]).is_ok(), "the same folder, elsewhere");
    fs::remove_dir(&root).unwrap();
    fs::create_dir(folder.path().join("other")).unwrap();
    junction(&root, &folder.path().join("other"));
    assert_other(disk.open(&["file"]), &"a link to another");
}

#[test]
fn only_the_scanned_root_makes_a_platform() {
    let folder = some_files();
    let root = folder.path();
    let outcome = scan(root);
    let id = outcome.meta.volume_id;
    let new = |root: &Path, id, method| WinPlatform::new(root, &outcome.tree, id, method);

    assert!(new(root, id, Method::Walk).is_ok());
    assert!(new(root, id.wrapping_add(1), Method::Walk).is_err());
    assert!(new(root, 0, Method::Walk).is_err());
    assert!(new(&root.join("sub"), id, Method::Walk).is_err());
    // The index has the id of the root, and this tree has not.
    assert!(new(root, id, Method::FileIndex).is_err());

    let file = scan(root);
    fs::remove_dir_all(root).unwrap();
    let gone = WinPlatform::new(root, &file.tree, id, Method::Walk);
    assert_eq!(gone.err().unwrap().kind(), ErrorKind::NotFound);
    write(root, 3);
    assert!(WinPlatform::new(root, &file.tree, id, Method::Walk).is_err());
    fs::remove_file(root).unwrap();
}

#[test]
fn a_path_longer_than_260_is_opened() {
    let folder = TempDir::new().unwrap();
    let mut path = verbatim(folder.path());
    let names: Vec<String> = (0..7).map(|n| format!("{n}{}", "x".repeat(59))).collect();
    for name in &names {
        path.push(name);
        fs::create_dir(&path).unwrap();
    }
    write(&path.join("file"), 1_234);
    let disk = Scanned::new(folder.path());
    let mut below: Vec<&str> = names.iter().map(String::as_str).collect();
    below.push("file");

    assert_eq!(disk.state(&below).logical, 1_234);
    assert_eq!(disk.contents(&below[..1]).unwrap().len(), 7);
}

#[test]
fn the_folders_around_stay_where_they_are_while_held() {
    let folder = TempDir::new().unwrap();
    let above = folder.path().join("above");
    let root = above.join("root");
    fs::create_dir_all(root.join(r"sub\deeper")).unwrap();
    write(&root.join(r"sub\deeper\file"), 5);
    let disk = Scanned::new(&root);
    let around = [
        above.clone(),
        root.clone(),
        root.join("sub"),
        root.join(r"sub\deeper"),
    ];

    let held = disk.open(&["sub", "deeper", "file"]).unwrap();
    for path in &around {
        let error = fs::rename(path, folder.path().join("moved")).unwrap_err();
        let code = error.raw_os_error();
        // Access denied or a sharing violation.
        assert!(matches!(code, Some(5 | 32)), "{}: {error}", path.display());
    }
    // Who uses the files does not notice.
    let deeper = root.join(r"sub\deeper");
    write(&deeper.join("new"), 9);
    fs::rename(deeper.join("new"), root.join(r"sub\newer")).unwrap();
    fs::remove_file(root.join(r"sub\newer")).unwrap();
    fs::create_dir(deeper.join("folder")).unwrap();
    fs::remove_dir(deeper.join("folder")).unwrap();
    assert_eq!(fs::read(deeper.join("file")).unwrap().len(), 5);
    write(&deeper.join("file"), 6);
    assert_eq!(disk.platform.state(&held).unwrap().logical, 6);

    drop(held);
    for path in around.iter().rev() {
        fs::rename(path, folder.path().join("moved")).unwrap();
        fs::rename(folder.path().join("moved"), path).unwrap();
    }
}

#[test]
fn the_item_can_be_renamed_and_is_still_the_one_opened() {
    let folder = some_files();
    let root = folder.path();
    let disk = Scanned::new(root);
    let before = disk.state(&["sub", "file"]);

    let held = disk.open(&["sub", "file"]).unwrap();
    fs::rename(root.join(r"sub\file"), root.join("elsewhere")).unwrap();
    write(&root.join(r"sub\file"), 5_000);

    assert_eq!(disk.platform.state(&held).unwrap(), before);
}

/// A folder with one of each kind of entry.
fn mixed() -> TempDir {
    let folder = some_files();
    let sub = folder.path().join("sub");
    fs::create_dir(sub.join("empty folder")).unwrap();
    fs::create_dir(folder.path().join("away")).unwrap();
    write(&folder.path().join(r"away\far"), 1);
    junction(&sub.join("junction"), &folder.path().join("away"));
    write(&sub.join("large"), 1 << 20);
    // Shown by Windows as if it were not compressed, as it does its own programs.
    write(&sub.join("program.exe"), 1 << 20);
    let mut compact = Command::new("compact");
    let compact = compact
        .args(["/c", "/exe:lzx"])
        .arg(sub.join("program.exe"));
    assert!(compact.output().unwrap().status.success());
    for number in 0..700 {
        write(
            &sub.join(format!("deeper\\{}{number}", "n".repeat(90))),
            number,
        );
    }
    fs::hard_link(sub.join("large"), sub.join(r"deeper\large too")).unwrap();
    fs::hard_link(sub.join("large"), folder.path().join("outside")).unwrap();
    fs::write(sub.join(OsString::from_wide(&[0xDC00, 0x20AC])), "x").unwrap();
    write(&verbatim(&sub).join("file."), 3);
    folder
}

#[test]
fn what_a_folder_holds_is_what_the_scan_found() {
    let folder = mixed();
    let disk = Scanned::new(folder.path());

    let found = disk.contents(&["sub"]).unwrap();
    let expected = scanned_below(&disk.tree, disk.node(&["sub"]));

    assert_eq!(found.len(), 8 + 2 + 700);
    let paths = |all: &BTreeMap<Key, State>| all.keys().cloned().collect::<Vec<_>>();
    assert_eq!(paths(&found), paths(&expected));
    for (path, state) in &found {
        let scanned = &expected[path];
        assert!(
            compared(&disk.platform, scanned, state) == compared(&disk.platform, scanned, scanned),
            "{path:?}: {state:?} for {scanned:?}"
        );
    }
    // Listed as itself, and what it leads to is not here.
    let junction = &found[&vec![b"junction".to_vec()]];
    assert_eq!(junction.kind, Kind::Link);
    // A second listing starts over, and one through another handle is the same.
    let held = disk.open(&["sub"]).unwrap();
    assert_eq!(contents(&disk.platform, &held).unwrap(), found);
    assert_eq!(contents(&disk.platform, &held).unwrap(), found);
}

#[test]
fn a_listed_entry_and_the_same_item_opened_agree() {
    let folder = mixed();
    let disk = Scanned::new(folder.path());

    for (path, listed) in disk.contents(&["sub"]).unwrap() {
        // The one name in the folder that is refused as the name of an item.
        if path == [b"file.".to_vec()] {
            continue;
        }
        let mut below: Vec<&[u8]> = vec![b"sub"];
        below.extend(path.iter().map(Vec::as_slice));
        let held = disk.open_bytes(&below).unwrap();
        assert_eq!(disk.platform.state(&held).unwrap(), listed, "{path:?}");
    }
}

#[test]
fn a_file_written_through_another_name_has_its_real_size() {
    let folder = some_files();
    let sub = folder.path().join("sub");
    fs::create_dir(folder.path().join("away")).unwrap();
    fs::hard_link(sub.join("file"), folder.path().join(r"away\name")).unwrap();
    write(&folder.path().join(r"away\name"), 90_000);
    // Windows does not tell the folder of the other name until someone opens the file by it.
    let listed = fs::read_dir(&sub).unwrap().map(Result::unwrap);
    let listed = listed.filter(|entry| entry.file_name() == "file");
    let listed: Vec<_> = listed.map(|e| e.metadata().unwrap().len()).collect();
    assert_eq!(listed, [5]);
    let disk = Scanned::new(folder.path());

    let file = &disk.contents(&["sub"]).unwrap()[&vec![b"file".to_vec()]];
    assert_eq!(file.logical, 90_000);
    assert_eq!(
        *file,
        scanned_state(&disk.tree, disk.node(&["sub", "file"]))
    );
    assert_eq!(disk.state(&["sub", "file"]), *file);
}

#[test]
fn a_file_still_open_for_writing_has_the_size_it_has_now() {
    let folder = some_files();
    let path = folder.path().join(r"sub\file");
    let disk = Scanned::new(folder.path());

    let mut writer = OpenOptions::new().append(true).open(path).unwrap();
    writer.write_all(&[7; 3_000]).unwrap();

    assert_eq!(disk.state(&["sub", "file"]).logical, 3_005);
    let listed = &disk.contents(&["sub"]).unwrap()[&vec![b"file".to_vec()]];
    assert_eq!(listed.logical, 3_005);
}

#[test]
fn a_file_that_nobody_may_open_is_still_told_about() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());
    let path = folder.path().join(r"sub\file");
    let alone = OpenOptions::new().read(true).share_mode(0).open(&path);
    let _alone = alone.unwrap();
    assert!(fs::File::open(&path).is_err());

    assert_eq!(disk.state(&["sub", "file"]).logical, 5);
    assert_eq!(disk.contents(&["sub"]).unwrap().len(), 3);
}

#[test]
fn a_folder_that_cannot_be_listed_is_an_error_not_a_part() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());
    let _closed = Closed::new(folder.path().join(r"sub\deeper"));

    assert_eq!(disk.contents(&["sub"]).unwrap_err(), Failure::Denied);
    let itself = disk.contents(&["sub", "deeper"]);
    assert_eq!(itself.unwrap_err(), Failure::Denied);
    let inside = disk.open(&["sub", "deeper", "other"]);
    assert_eq!(inside.unwrap_err(), Failure::Denied);
}

#[test]
fn a_folder_in_the_hands_of_another_program_is_in_use() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());
    let _renaming = OpenOptions::new()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder.path().join("sub"))
        .unwrap();

    let inside = disk.open(&["sub", "file"]);

    assert_eq!(inside.unwrap_err(), Failure::InUse);
}

#[test]
fn the_listing_stops_when_told() {
    let folder = mixed();
    let disk = Scanned::new(folder.path());
    let held = disk.open(&["sub"]).unwrap();

    for limit in [1, 6, 300] {
        let mut calls = 0;
        let result = disk.platform.contents(&held, &mut |_| {
            calls += 1;
            if calls == limit {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        assert_eq!((result, calls), (Ok(()), limit));
    }
    let file = disk.open(&["top"]).unwrap();
    assert_other(contents(&disk.platform, &file), &"a file");
}

#[test]
fn a_thousand_folders_deep_is_listed_and_opened() {
    const DEPTH: usize = 1_000;
    let folder = TempDir::new().unwrap();
    let mut path = verbatim(folder.path()).into_os_string();
    for _ in 0..DEPTH {
        path.push(r"\d");
        fs::create_dir(&path).unwrap();
        // So that each folder of the way has something left to list.
        let mut beside = path.clone();
        beside.push(r"\e");
        fs::create_dir(beside).unwrap();
    }
    path.push(r"\file");
    fs::write(&path, "deep").unwrap();
    let disk = Scanned::new(folder.path());

    // On a stack that recursion over so many folders would not fit.
    let checked = std::thread::Builder::new().stack_size(256 * 1024);
    let checked = checked.spawn(move || {
        let found = disk.contents(&["d"]).unwrap();
        let mut deepest = vec!["d"; DEPTH];
        deepest.push("file");
        (found.len(), disk.state(&deepest).logical)
    });
    assert_eq!(checked.unwrap().join().unwrap(), (2 * DEPTH, 4));
}

#[test]
fn only_ids_of_the_file_system_last() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());
    let lasting = |below: &[&str]| {
        let id = disk.tree.file_id(disk.node(below));
        disk.platform.lasting_id(id)
    };

    assert!(lasting(&["sub", "file"]));
    // A folder scan numbers folders itself.
    assert!(!lasting(&["sub"]));
    assert!(
        !disk
            .platform
            .lasting_id(disk.tree.file_id(disk.tree.root()))
    );
    assert!(!disk.platform.lasting_id(u64::MAX));

    // The disk does give them one, which they keep when they move.
    let before = disk.state(&["sub"]).file_id;
    assert!(disk.platform.lasting_id(before));
    fs::rename(folder.path().join("sub"), folder.path().join("moved")).unwrap();
    assert_eq!(disk.state(&["moved"]).file_id, before);
}

#[test]
fn a_replaced_file_has_another_id() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());
    let before = disk.state(&["sub", "file"]).file_id;
    let path = folder.path().join(r"sub\file");
    fs::rename(&path, folder.path().join("old")).unwrap();
    write(&path, 5);

    assert_ne!(disk.state(&["sub", "file"]).file_id, before);
}

#[test]
fn a_refused_name_is_refused_behind_one_that_is_missing() {
    let folder = some_files();
    junction(&folder.path().join("junction"), &folder.path().join("sub"));
    let disk = Scanned::new(folder.path());

    for name in [r"a\b", "a/b", "x:stream", "a\0b", "", ".", "..", "a.", "a "] {
        for before in ["gone", "top", "junction", "sub"] {
            assert_other(disk.open(&[before, name]), &(before, name));
            assert_other(disk.open(&[before, name, "file"]), &(before, name));
        }
    }
    assert_eq!(disk.open(&["gone", "file"]).unwrap_err(), Failure::Missing);
}

#[test]
fn a_name_that_a_listing_would_take_for_a_pattern_is_refused() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());

    // Those that match an entry, and those that match none.
    for name in [
        "*", "f*", "fil?", "<", "fil>", "file\"", "none*", "none?", "none<", "none>", "none\"",
    ] {
        for before in ["sub", "gone"] {
            assert_other(disk.open(&[before, name]), &(before, name));
            assert_other(disk.open(&[before, name, "file"]), &(before, name));
        }
        assert_other(disk.open(&[name]), &name);
    }
    assert!(disk.open(&["sub", "file"]).is_ok());
}

#[test]
fn a_folder_that_gets_another_name_while_it_is_listed_is_an_error() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());
    let held = disk.open(&["sub"]).unwrap();
    let mut seen = Vec::new();

    let listing = disk.platform.contents(&held, &mut |entry| {
        seen.push(entry.name.to_vec());
        if entry.name == b"deeper" {
            let sub = folder.path().join("sub");
            fs::rename(sub.join("deeper"), sub.join("DEEPER")).unwrap();
        }
        ControlFlow::Continue(())
    });

    assert_other(listing, &seen);
    assert!(!seen.contains(&b"other".to_vec()));
}

/// Only a provider can make such entries, so here the listing alone says that they are.
#[test]
fn what_only_the_listing_says_of_the_cloud_is_told() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());
    assert!(!disk.state(&["sub", "file"]).cloud);

    for attributes in [
        FILE_ATTRIBUTE_RECALL_ON_OPEN,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    ] {
        let _listed = list_as("file", attributes);
        assert!(disk.state(&["sub", "file"]).cloud);
        assert!(!disk.state(&["top"]).cloud);
        // A file is not entered, and its folder is listed as a whole.
        let below = disk.contents(&["sub"]).unwrap();
        assert!(below[&vec![b"file".to_vec()]].cloud);
        assert_eq!(below.len(), 3);
    }
}

#[test]
fn a_folder_that_only_the_cloud_can_list_is_never_listed() {
    let folder = some_files();
    let disk = Scanned::new(folder.path());

    for attributes in [
        FILE_ATTRIBUTE_RECALL_ON_OPEN,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    ] {
        let _listed = list_as("deeper", attributes);
        // By itself, within another one, and on the way to an item.
        let held = disk.open(&["sub", "deeper"]).unwrap();
        assert!(disk.platform.state(&held).unwrap().cloud);
        assert_other(contents(&disk.platform, &held), &attributes);
        let mut seen = Vec::new();
        let around = disk.open(&["sub"]).unwrap();
        let listing = disk.platform.contents(&around, &mut |entry| {
            seen.push(entry.name.to_vec());
            ControlFlow::Continue(())
        });
        assert_other(listing, &seen);
        assert!(!seen.contains(&b"other".to_vec()));
        assert_other(disk.open(&["sub", "deeper", "other"]), &attributes);
    }
}

/// The server is this PC and has no such share: nothing would leave it even if it were asked.
#[test]
fn a_local_path_never_leads_to_a_server() {
    let folder = some_files();
    let root = folder.path().join("way").join("root");
    fs::create_dir_all(&root).unwrap();
    write(&root.join("file"), 3);
    let outcome = scan(&root);
    let platform = platform_for(&root, &outcome);
    let path = [root.as_os_str().as_encoded_bytes(), b"file"];
    assert!(platform.open(&path).is_ok());

    let way = folder.path().join("way");
    fs::remove_dir_all(&way).unwrap();
    let volume_id = outcome.meta.volume_id;
    let refused = |link: &str| {
        let refusal = platform.open(&path).unwrap_err();
        assert!(
            matches!(&refusal, Failure::Other(why) if why.contains("network")),
            "{link}: {refusal:?}"
        );
        let new = WinPlatform::new(&root, &outcome.tree, volume_id, outcome.method);
        let why = new.err().unwrap().to_string();
        assert!(why.contains("network"), "{link}: {why}");
    };

    fs::create_dir(&way).unwrap();
    turn_into_junction(&way, Path::new(r"UNC\localhost\gigasift-no-such-share\"));
    refused("a junction");
    fs::remove_dir(&way).unwrap();
    // Windows itself follows only this one to a server, and lets not everyone make it.
    match std::os::windows::fs::symlink_dir(r"\\localhost\gigasift-no-such-share", &way) {
        Ok(()) => refused("a symbolic link"),
        Err(error) => skipped(&format!("no symbolic link to a server: {error}")),
    }
}

/// A name of NTFS need not be text, and a junction keeps it all the same.
#[test]
fn a_junction_of_the_tests_leads_to_a_name_that_is_not_text() {
    let folder = some_files();
    let name = OsString::from_wide(&[0xd800, u16::from(b'o')]);
    let target = verbatim(folder.path()).join(name);
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inside"), "text").unwrap();
    let link = folder.path().join("to it");
    junction(&link, &target);
    assert_eq!(fs::read_to_string(link.join("inside")).unwrap(), "text");
}

/// In a folder that tells names apart by their case, as those that WSL and many tools make,
/// Windows matches each name exactly, whatever is asked of it.
#[test]
fn names_that_differ_only_in_case_are_two_items() {
    let folder = TempDir::new().unwrap();
    let cs = folder.path().join("cs");
    fs::create_dir(&cs).unwrap();
    let told = Command::new("fsutil")
        .args(["file", "setCaseSensitiveInfo"])
        .arg(&cs)
        .arg("enable")
        .output()
        .unwrap();
    if !told.status.success() {
        assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "{told:?}");
        return skipped("this PC makes no folder that tells case apart");
    }
    write(&cs.join("Makefile"), 3);
    write(&cs.join("makefile"), 7);
    fs::create_dir(cs.join("Sub")).unwrap();
    fs::create_dir(cs.join("sub")).unwrap();
    write(&cs.join(r"sub\file"), 1);
    let disk = Scanned::new(folder.path());

    for (name, size) in [("Makefile", 3), ("makefile", 7)] {
        assert_eq!(disk.state(&["cs", name]).logical, size, "{name}");
    }
    assert_ne!(
        disk.state(&["cs", "Sub"]).file_id,
        disk.state(&["cs", "sub"]).file_id
    );
    assert_eq!(disk.contents(&["cs", "Sub"]), Ok(BTreeMap::new()));
    let node = disk.node(&["cs"]);
    let listed = disk.contents(&["cs"]).unwrap();
    let scanned = scanned_below(&disk.tree, node);
    assert!(listed.keys().eq(scanned.keys()), "{listed:?}");
    assert_eq!(listed.len(), 5);
    for (path, state) in &listed {
        let scanned = &scanned[path];
        assert!(
            compared(&disk.platform, scanned, state) == compared(&disk.platform, scanned, scanned),
            "{path:?}"
        );
    }
}
