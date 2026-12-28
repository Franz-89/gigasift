//! [`WinPlatform`] itself on the Bin of the virtual disk. What Windows makes of it is asked of
//! Windows, and what is in the Bin is read here without it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::error::Error;
use std::ops::ControlFlow;
use std::os::windows::fs::FileTimesExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError};

use unhoard_actions::{
    Choice, Deletion, Ending, Failure, Guard, Intent, Irrevocable, Item, Ledger, NoBin, Plan,
    Prepared, RecycleError, Request, Size, Skip, Status, Ticket, free_now, run,
};
use unhoard_core::scan::{Progress, Scanner};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_win::act::{
    Change, Held, Receipt, Step, WinPlatform, at, forget, misreport, refuse, use_the_bin,
};
use unhoard_win::walk::WalkScanner;
use windows_sys::Win32::Foundation::ERROR_GEN_FAILURE;
use windows_sys::Win32::Security::{ImpersonateSelf, RevertToSelf, SecurityImpersonation};

use super::*;
use crate::setup::make_old;

/// Of this many MB, 64 are the margin.
const ROOM: u32 = 200;

/// Acts on what is in one folder of the disk.
struct Ours {
    platform: WinPlatform,
    tree: Tree,
    folder: PathBuf,
    /// Whether the disk gives ids by which an item is found again in the Bin.
    lasting: bool,
}

impl Ours {
    /// Whoever has a [`Disk`] knows that it is the virtual one.
    fn new(disk: &Disk, folder: &Path) -> Self {
        Self::of(folder, has_users(disk))
    }

    /// For another thread of a test that has the [`Disk`].
    fn of(folder: &Path, lasting: bool) -> Self {
        use_the_bin();
        let scanner = WalkScanner {
            root: folder.to_path_buf(),
            threads: 1,
        };
        let scan = scanner.scan(&Progress::default()).unwrap();
        let volume = scan.meta.volume_id;
        Self {
            platform: WinPlatform::new(folder, &scan.tree, volume, scan.method).unwrap(),
            tree: scan.tree,
            folder: folder.to_path_buf(),
            lasting,
        }
    }

    fn open(&self, item: &Path) -> Held {
        let below = item.strip_prefix(&self.folder).unwrap();
        let mut names = vec![self.folder.as_os_str().as_encoded_bytes()];
        names.extend(below.iter().map(OsStr::as_encoded_bytes));
        self.platform.open(&names).unwrap()
    }

    fn asks(&self, held: &Held, size: u64) -> Result<(), NoBin> {
        let size = Size {
            logical: size,
            entries: 1,
            longest: 0,
            cloud: false,
        };
        self.platform.bin_accepts(held, &size)
    }

    /// With a receipt wherever the item can be found again for certain, and nowhere else.
    fn put(&self, item: &Path) -> Result<Option<Receipt>, RecycleError> {
        let receipt = self.platform.recycle(self.open(item))?;
        assert_eq!(receipt.is_some(), self.lasting, "{}", item.display());
        Ok(receipt)
    }

    /// Refused as it should be, by both, and all is as it was.
    #[track_caller]
    fn refused(&self, disk: &Disk, item: &Path, size: u64, why: NoBin) {
        let before = (tree_of(item), in_bin(disk), volume_settings());
        assert_eq!(self.asks(&self.open(item), size), Err(why));
        let refused = self.put(item).unwrap_err();
        assert_eq!(refused, RecycleError::NoBin(why));
        assert!((tree_of(item), in_bin(disk), volume_settings()) == before);
    }
}

/// Of a file or folder its attributes, size and content, unless this is long.
type Thing = (u32, u64, Vec<u8>);

/// What is at a path and below it, by the rest of the path. No link is followed.
fn tree_of(path: &Path) -> BTreeMap<PathBuf, Thing> {
    let mut found = BTreeMap::new();
    let mut to_do = vec![PathBuf::new()];
    while let Some(below) = to_do.pop() {
        let path = match below.as_os_str().is_empty() {
            true => long(path),
            false => long(path).join(&below),
        };
        let data = fs::symlink_metadata(&path).unwrap();
        let kind = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
        let mut bytes = Vec::new();
        let mut size = 0;
        match data.file_attributes() & kind {
            0 => {
                size = data.len();
                if size < MB {
                    bytes = fs::read(&path).unwrap();
                }
            }
            FILE_ATTRIBUTE_DIRECTORY => {
                let entries = fs::read_dir(&path).unwrap();
                to_do.extend(entries.map(|entry| below.join(entry.unwrap().file_name())));
            }
            _ => {
                bytes = fs::read_link(&path)
                    .unwrap()
                    .as_os_str()
                    .as_encoded_bytes()
                    .to_vec()
            }
        }
        // Read-only, folder and link: Windows adds others by itself.
        let attributes = data.file_attributes() & (kind | 1);
        found.insert(below, (attributes, size, bytes));
    }
    found
}

/// All that is in the Bin of the disk, if it has one.
fn in_bin(disk: &Disk) -> Option<BTreeMap<PathBuf, Thing>> {
    there(&disk.bin()).then(|| tree_of(&disk.bin()))
}

/// Whether all that was in the Bin still is, as it was.
#[track_caller]
fn assert_kept(disk: &Disk, before: &Option<BTreeMap<PathBuf, Thing>>) {
    let now = in_bin(disk).unwrap_or_default();
    for (path, thing) in before.iter().flatten() {
        assert!(now.get(path) == Some(thing), "{}", path.display());
    }
}

/// The only entry of the Bin with a content that came from this place.
#[track_caller]
fn entry_of(entries: Vec<Entry>, item: &Path) -> Entry {
    let is = |entry: &Entry| entry.original == item.to_str().unwrap() && there(&entry.content);
    let mut found = entries.into_iter().filter(is);
    let entry = found.next().expect("no entry");
    assert!(found.next().is_none(), "two entries");
    entry
}

/// The entries of one folder of a Bin, however its volume is reached.
fn entries_in(folder: &Path) -> Vec<Entry> {
    let cards = names_in(folder, "$I").into_iter();
    let entries = cards.map(|name| {
        let content = name.replacen("$I", "$R", 1);
        Entry::read(folder.join(name), folder.join(content))
    });
    entries.flatten().collect()
}

fn names_in(folder: &Path, start: &str) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    names.filter(|name| name.starts_with(start)).collect()
}

/// The path of the card that was not there before, between it and the move.
fn new_card_in(user: &Path, before: &[String]) -> PathBuf {
    let mut names = names_in(user, "$I");
    names.retain(|name| !before.contains(name));
    assert_eq!(names.len(), 1, "{names:?}");
    user.join(names.remove(0))
}

/// An entry that Windows itself made.
fn older(disk: &Disk, folder: &Path, size: u64) -> PathBuf {
    let path = file(folder.join("older.bin"), size);
    recycle(&path, USUAL, "refuse");
    assert!(!there(&path));
    entry_of(disk.entries(), &path).content
}

fn has_users(disk: &Disk) -> bool {
    disk.file_system != "exFAT"
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn whatever_it_is_it_goes_and_comes_back() {
    let disk = Disk::new();
    let folder = disk.folder();
    older(&disk, &folder, 1_000);
    let outside = directory(folder.join("outside"));
    fs::write(outside.join("target.txt"), "outside").unwrap();
    let within = |name: &str| folder.join(name);
    let text = |name: &str| {
        fs::write(within(name), name).unwrap();
        (within(name), name.len() as u64)
    };
    let mut items = vec![
        text("a.txt"),
        text("no extension"),
        text(".hidden"),
        text("\u{e9} \u{1f600}.tar.gz"),
        text(&format!("long.{}", "e".repeat(101))),
        text("read-only.txt"),
        (file(within("empty.bin"), 0), 0),
        (directory(within("empty folder")), 0),
    ];
    attributes(&within("read-only.txt"), "+R");
    let full = small_folder(within("folder.d")).0;
    fs::write(directory(full.join("inner")).join("three"), "333").unwrap();
    if has_users(&disk) {
        junction(&full.join("junction"), &outside);
        link(&full.join("link"), &outside.join("target.txt"));
        junction(&within("junction"), &outside);
        link(&within("link.txt"), &outside.join("target.txt"));
        items.extend([(within("junction"), 0), (within("link.txt"), 0)]);
        // With another name, which stays.
        fs::write(outside.join("other name"), "both").unwrap();
        fs::hard_link(outside.join("other name"), within("one name")).unwrap();
        items.push((within("one name"), 4));
    }
    items.push((full, 23));

    let ours = Ours::new(&disk, &folder);
    let targets = tree_of(&outside);
    for (item, size) in items {
        let what = item.display();
        let was = tree_of(&item);
        let number = id(&item);
        let bin = in_bin(&disk);
        let [(count, bytes, 0)] = shell(&["query".into()]).query[..] else {
            panic!("{what}");
        };

        let held = ours.open(&item);
        let state = ours.platform.state(&held).unwrap();
        assert_eq!(ours.asks(&held, size), Ok(()), "{what}");
        assert_eq!(in_bin(&disk), bin, "{what}");
        // The clock that dates what is written goes in steps.
        let start = now() - 1_000_000;
        let receipt = ours.platform.recycle(held).unwrap();
        assert_eq!(receipt.is_some(), has_users(&disk), "{what}");
        assert!(!there(&item), "{what}");
        assert_kept(&disk, &bin);
        assert!(tree_of(&outside) == targets, "{what}");

        let entry = entry_of(disk.entries(), &item);
        assert_eq!((entry.version, entry.size), (2, size), "{what}");
        assert!((start..=now()).contains(&entry.deleted), "{what}");
        assert!(tree_of(&entry.content) == was, "{what}");
        assert_eq!(id(&entry.content) == number, has_users(&disk), "{what}");
        let asked = shell(&["query".into()]).query;
        assert_eq!(asked, [(count + 1, bytes + size, 0)], "{what}");
        let shown = listed().unwrap();
        let mut shown = shown
            .iter()
            .filter(|shown| *shown[0] == *entry.content.to_str().unwrap());
        assert_eq!(shown.next().unwrap()[1], folder.to_str().unwrap(), "{what}");

        if let Some(receipt) = &receipt {
            let again = ours.platform.open_recycled(receipt).unwrap();
            let mut found = ours.platform.state(&again).unwrap();
            if !ours.platform.lasting_id(state.file_id) {
                found.file_id = state.file_id;
            }
            assert_eq!(found, state, "{what}");
        }

        assert!(restore(&entry.content), "{what}");
        assert!(!has_users(&disk) || id(&item) == number, "{what}");
        assert!(tree_of(&item) == was, "{what}");
        assert_kept(&disk, &bin);
        if let Some(receipt) = &receipt {
            let missing = ours.platform.open_recycled(receipt).unwrap_err();
            assert_eq!(missing, Failure::Missing, "{what}");
        }
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_bin_is_made_if_it_is_not_there() {
    let disk = Disk::new();
    let folder = disk.folder();
    let single = file(folder.join("a.txt"), 10);
    let (full, _) = small_folder(folder.join("folder"));
    let ours = Ours::new(&disk, &folder);
    for whole in [false, true] {
        if !whole && !has_users(&disk) {
            continue;
        }
        for (item, size) in [(&single, 10), (&full, 20)] {
            disk.reset();
            if whole {
                remove_if_there(&disk.bin());
            } else {
                shell(&["query".into()]);
                remove(&disk.user_folder());
            }
            let before = in_bin(&disk);
            assert_eq!(ours.asks(&ours.open(item), size), Ok(()));
            assert!(in_bin(&disk) == before, "only asked");
            ours.put(item).unwrap();
            if has_users(&disk) {
                let list = format!("D:P{}", only_for_the_user("OICI"));
                assert_eq!(list_of(&access(&disk.user_folder())), list);
            }
            let entry = entry_of(disk.entries(), item);
            assert_eq!(listed().unwrap().len(), 1);
            assert!(!there(item) && restore(&entry.content) && there(item));
        }
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_the_bin_does_not_take_stays() {
    let disk = Disk::new();
    let folder = disk.folder();
    let sized = |name: &str, size: u64| file(folder.join(name), size * MB);
    let small = sized("small.bin", 1);
    let fits = sized("fits.bin", 36);
    let more = sized("more.bin", 37);
    let large = sized("large.bin", 137);
    let ours = Ours::new(&disk, &folder);

    // Nothing is made or written where the Bin is off.
    for what in ["policy", "off", "capacity 0"] {
        disk.reset();
        remove_if_there(&disk.bin());
        turn_off(what);
        ours.refused(&disk, &small, MB, NoBin::Disabled);
        assert!(!there(&disk.bin()), "{what}");
    }

    disk.reset();
    set_volume("MaxCapacity", ROOM);
    shell(&["query".into()]);
    ours.refused(&disk, &large, 137 * MB, NoBin::TooLarge);
    let before = older(&disk, &folder, 100 * MB);
    ours.refused(&disk, &more, 37 * MB, NoBin::Full);
    ours.refused(&disk, &large, 137 * MB, NoBin::TooLarge);
    let bin = in_bin(&disk);
    ours.put(&fits).unwrap();
    assert_kept(&disk, &bin);
    ours.refused(&disk, &small, MB, NoBin::Full);
    // Restoring makes room, though the card stays.
    assert!(restore(&before));
    ours.put(&small).unwrap();
    assert_eq!(listed().unwrap().len(), 2);

    // Cards that others made.
    let user = disk.user_folder();
    let huge = card(&fits, 150 * MB);
    let strange = card_of_version(3, &fits, 5);
    let small = sized("another.bin", 1);
    for (info, content, bytes, expected) in [
        ("$IUNH001.bin", "$RUNH001.BIN", &huge, NoBin::Full),
        ("$iUNH001.\u{e9}", "$rUNH001.\u{c9}", &huge, NoBin::Full),
        ("$IUNH001.bin", "$RUNH001.bin", &strange, NoBin::Unknown),
    ] {
        disk.wipe();
        fs::write(user.join(info), bytes).unwrap();
        file(user.join(content), 5);
        ours.refused(&disk, &small, MB, expected);
        // What is not known comes before what emptying the Bin would not change.
        let too_much = match expected {
            NoBin::Unknown => NoBin::Unknown,
            _ => NoBin::TooLarge,
        };
        ours.refused(&disk, &large, 137 * MB, too_much);
        remove(&user.join(content));
        ours.put(&small).unwrap();
        let entry = entry_of(disk.entries(), &small);
        assert!(restore(&entry.content) && there(&small));
    }

    disk.wipe();
    // One that can be opened where it is, but not in the Bin.
    let deep = directory(folder.join("deep"));
    let mut path = deep.clone();
    for _ in 0..130 {
        path = directory(path.join("d".repeat(250)));
    }
    let longest = 130 * 251 + 70;
    let deepest = file(path.join("f".repeat(70)), 1);
    let size = Size {
        logical: 1,
        entries: 132,
        longest,
        cloud: false,
    };
    let bin = in_bin(&disk);
    let asked = ours.platform.bin_accepts(&ours.open(&deep), &size);
    assert_eq!(asked, Err(NoBin::PathTooLong));
    let refused = ours.put(&deep).unwrap_err();
    assert_eq!(refused, RecycleError::NoBin(NoBin::PathTooLong));
    assert!(there(&deepest) && in_bin(&disk) == bin);

    // exFAT does not keep the mark.
    if has_users(&disk) {
        let (full, files) = small_folder(folder.join("cloud"));
        attributes(&small, "+O");
        ours.refused(&disk, &small, MB, NoBin::CloudOnly);
        attributes(&small, "-O");
        attributes(&files[1], "+O");
        // Whoever asks has gone through the folder first, and has seen no file of the cloud.
        let held = ours.open(&full);
        let mut cloud = false;
        let mut visit = |entry: &unhoard_actions::Entry<'_>| {
            cloud |= entry.state.cloud;
            ControlFlow::Continue(())
        };
        ours.platform.contents(&held, &mut visit).unwrap();
        assert!(!cloud);
        assert_eq!(ours.asks(&held, 20), Err(NoBin::CloudOnly));
        drop(held);
        let refused = ours.put(&full).unwrap_err();
        assert_eq!(refused, RecycleError::NoBin(NoBin::CloudOnly));
        attributes(&files[1], "-O");
        // Marked after its folder was listed.
        let late = files[1].clone();
        at(Step::EntryListed, move || attributes(&late, "+O"));
        let refused = ours.put(&full).unwrap_err();
        assert_eq!(refused, RecycleError::NoBin(NoBin::CloudOnly));
        assert!(files.iter().all(|file| there(file)) && in_bin(&disk) == bin);
    }

    // For another user, even if it is the same one.
    let bin = in_bin(&disk);
    // SAFETY: the thread goes back to the user of the process right after.
    done(unsafe { ImpersonateSelf(SecurityImpersonation) });
    let asked = ours.asks(&ours.open(&small), MB);
    let refused = ours.platform.recycle(ours.open(&small)).map(drop);
    // SAFETY: there is nothing to keep to.
    done(unsafe { RevertToSelf() });
    assert_eq!(asked, Err(NoBin::Unknown));
    assert_eq!(refused, Err(RecycleError::NoBin(NoBin::Unknown)));
    assert!(there(&small) && in_bin(&disk) == bin);

    // Through a share of a disk without ids nothing is acted on at all.
    if has_users(&disk) {
        let letter = &disk.root.to_str().unwrap()[..1];
        let share = PathBuf::from(format!(r"\\localhost\{letter}$"));
        let folder = disk.folder();
        let real = file(folder.join("shared.bin"), MB);
        let shared = share.join(folder.strip_prefix(&disk.root).unwrap());
        let ours = Ours::new(&disk, &shared);
        ours.refused(&disk, &shared.join("shared.bin"), MB, NoBin::Unsupported);
        // It is not even held for a moment.
        let writer = OpenOptions::new().append(true).open(&real).unwrap();
        ours.refused(&disk, &shared.join("shared.bin"), MB, NoBin::Unsupported);
        drop(writer);
        assert!(there(&real));
    }
}

fn turn_off(what: &str) {
    match what {
        "policy" => set(HKEY_CURRENT_USER, POLICIES, "NoRecycleFiles", 1),
        "off" => set_volume("NukeOnDelete", 1),
        _ => set_volume("MaxCapacity", 0),
    }
}

/// Everything here comes after the Bin said yes to this very item.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn what_changes_a_moment_before_is_noticed() {
    let disk = Disk::new();
    let folder = disk.folder();
    let item = file(folder.join("item.bin"), 40 * MB);
    let (full, files) = small_folder(folder.join("folder"));
    let ours = Ours::new(&disk, &folder);
    let accepted = |item: &Path, size: u64| {
        let held = ours.open(item);
        ours.platform.state(&held).unwrap();
        assert_eq!(ours.asks(&held, size), Ok(()));
        held
    };
    let start = || {
        disk.reset();
        set_volume("MaxCapacity", ROOM);
        older(&disk, &folder, 10 * MB);
    };
    let no_bin = |held, why| {
        let refused = ours.platform.recycle(held).unwrap_err();
        assert_eq!(refused, RecycleError::NoBin(why));
    };

    for what in ["policy", "off", "capacity 0"] {
        start();
        let held = accepted(&item, 40 * MB);
        let bin = in_bin(&disk);
        turn_off(what);
        no_bin(held, NoBin::Disabled);
        assert!(there(&item) && in_bin(&disk) == bin, "{what}");
    }
    start();
    let held = accepted(&item, 40 * MB);
    let bin = in_bin(&disk);
    set_volume("MaxCapacity", 113);
    no_bin(held, NoBin::Full);
    assert!(there(&item) && in_bin(&disk) == bin);

    // Filled, by Windows and by ours.
    start();
    let filler = file(folder.join("filler.bin"), 90 * MB);
    for by_windows in [true, false] {
        let held = accepted(&item, 40 * MB);
        if by_windows {
            recycle(&filler, USUAL, "refuse");
        } else {
            ours.put(&filler).unwrap();
        }
        let bin = in_bin(&disk);
        no_bin(held, NoBin::Full);
        assert!(there(&item) && in_bin(&disk) == bin);
        assert_eq!(listed().unwrap().len(), 2);
        let entry = entry_of(disk.entries(), &filler);
        assert!(restore(&entry.content) && there(&filler));
    }

    // The item grows, is opened, exchanged and deleted.
    let bin = in_bin(&disk);
    let held = accepted(&full, 20);
    let added = file(full.join("added.bin"), 137 * MB);
    no_bin(held, NoBin::TooLarge);
    assert!(there(&added) && files.iter().all(|file| there(file)));
    let held = accepted(&item, 40 * MB);
    let writer = OpenOptions::new().write(true).open(&item).unwrap();
    writer.set_len(137 * MB).unwrap();
    let failed = |held| match ours.platform.recycle(held).unwrap_err() {
        RecycleError::Failed(why) => why,
        no_bin => panic!("{no_bin:?}"),
    };
    assert_eq!(failed(held), Failure::InUse);
    drop(writer);
    no_bin(ours.open(&item), NoBin::TooLarge);

    let small = file(folder.join("small.txt"), 10);
    let away = folder.join("away.txt");
    let held = accepted(&small, 10);
    fs::rename(&small, &away).unwrap();
    file(&small, 20);
    assert!(matches!(failed(held), Failure::Other(_)));
    let sizes = [&small, &away].map(|path| fs::metadata(path).unwrap().len());
    assert_eq!(sizes, [20, 10]);
    let held = accepted(&small, 20);
    fs::remove_file(&small).unwrap();
    assert_eq!(failed(held), Failure::Missing);
    assert!(in_bin(&disk) == bin);
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn nobody_comes_between() {
    let disk = Disk::new();
    let folder = disk.folder();
    older(&disk, &folder, 100);
    let single = file(folder.join("a.txt"), 10);
    let (full, _) = small_folder(folder.join("folder"));
    let other = file(folder.join("other.txt"), 30);
    let ours = Ours::new(&disk, &folder);
    for item in [&single, &full] {
        for step in [Step::ItemCounted, Step::CardWritten] {
            let bin = in_bin(&disk);
            let (path, around, by_shell) = (item.clone(), folder.clone(), other.clone());
            at(step, move || {
                for access in [FILE_WRITE_DATA, DELETE] {
                    let refused = hold(&path, access, ALL).unwrap_err();
                    assert_eq!(code(&refused), ERROR_SHARING_VIOLATION);
                }
                assert!(fs::rename(&path, around.join("elsewhere")).is_err());
                assert!(fs::rename(&around, around.with_extension("away")).is_err());
                // The Bin goes on working for others.
                recycle(&by_shell, USUAL, "refuse");
                assert!(!there(&by_shell));
            });
            ours.put(item).unwrap();
            assert!(!forget(step) && !there(item));
            assert_kept(&disk, &bin);
            for path in [item, &other] {
                let entry = entry_of(disk.entries(), path);
                assert!(restore(&entry.content) && there(path));
            }
        }
    }

    // What is in a folder cannot be held: it goes with it, and comes back.
    let late = full.join("late.txt");
    let path = late.clone();
    at(Step::ItemCounted, move || _ = file(&path, 5));
    ours.put(&full).unwrap();
    let entry = entry_of(disk.entries(), &full);
    assert_eq!(entry.size, 20);
    assert!(there(&entry.content.join("late.txt")));
    assert!(restore(&entry.content) && there(&late));

    // The letter comes to stand for something else that has a Bin with the same folders.
    let user = disk.user_folder();
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let decoy = temporary
        .path()
        .join(user.strip_prefix(&disk.root).unwrap());
    fs::create_dir_all(&decoy).unwrap();
    let undo = Rc::new(RefCell::new(Vec::new()));
    let (kept, elsewhere) = (undo.clone(), temporary.path().to_path_buf());
    at(Step::CardWritten, move || {
        let letter = expected("UNHOARD_TEST_DRIVE");
        let volume = expected("UNHOARD_TEST_VOLUME");
        let hidden = until_dropped("mountvol", [&letter, "/D"], [&letter, &volume]);
        let elsewhere = elsewhere.to_str().unwrap();
        let given = until_dropped("subst", [&letter, elsewhere], [&letter, "/D"]);
        kept.borrow_mut().extend([given, hidden]);
    });
    let receipt = ours.put(&single).unwrap();
    // The other way leads there still.
    let found = receipt.map(|receipt| ours.platform.open_recycled(&receipt).map(drop));
    // In this order: the letter must be free first.
    for undo in undo.borrow_mut().drain(..) {
        drop(undo);
    }
    assert_eq!(found, has_users(&disk).then_some(Ok(())));
    assert_eq!(fs::read_dir(&decoy).unwrap().count(), 0);
    let entry = entry_of(disk.entries(), &single);
    assert!(restore(&entry.content) && there(&single));
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_failed_move_leaves_all_as_it_was() {
    let disk = Disk::new();
    let folder = disk.folder();
    let item = file(folder.join("a.txt"), 10);
    let (full, files) = small_folder(folder.join("folder"));
    let ours = Ours::new(&disk, &folder);
    let failed = |item: &Path| match ours.put(item) {
        Err(RecycleError::Failed(why)) => why,
        other => panic!("{:?}", other.map(drop)),
    };

    // The folder becomes a junction right before the card.
    if has_users(&disk) {
        shell(&["query".into()]);
        let user = disk.user_folder();
        remove_if_there(&user.join("desktop.ini"));
        let elsewhere = directory(folder.join("elsewhere"));
        let (from, to) = (user.clone(), elsewhere.clone());
        at(Step::ItemCounted, move || {
            let folder = hold(&from, FILE_WRITE_ATTRIBUTES, ALL).unwrap();
            set_junction(&folder, &to).unwrap();
        });
        assert!(matches!(failed(&item), Failure::Other(_)));
        assert!(there(&item) && !forget(Step::ItemCounted));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        remove(&disk.bin());
    }

    older(&disk, &folder, 100);
    let user = disk.user_folder();
    let bin = in_bin(&disk);
    // Somebody opens a file in the folder.
    let open = Rc::new(RefCell::new(None));
    let (kept, path) = (open.clone(), files[0].clone());
    at(Step::CardWritten, move || {
        *kept.borrow_mut() = Some(File::open(path).unwrap());
    });
    assert_eq!(failed(&full), Failure::InUse);
    assert!(open.borrow_mut().take().is_some() && files.iter().all(|file| there(file)));
    assert!(in_bin(&disk) == bin);
    for change in [Change::Write, Change::Move] {
        let refused = refuse(change, 1);
        assert!(matches!(failed(&item), Failure::Other(_)), "{change:?}");
        drop(refused);
        assert!(there(&item) && in_bin(&disk) == bin, "{change:?}");
    }
    // This thread ends there, and nobody else would take the card back.
    at(Step::CardWritten, || panic!("as a fault would"));
    let ended = catch_unwind(AssertUnwindSafe(|| ours.put(&item).map(drop)));
    assert!(ended.is_err() && there(&item) && in_bin(&disk) == bin);

    // It moved, whatever was answered: without its card it would be lost.
    let wrong = misreport(Change::Move, 1, ERROR_GEN_FAILURE);
    ours.put(&item).unwrap();
    drop(wrong);
    let entry = entry_of(disk.entries(), &item);
    assert!(restore(&entry.content) && there(&item));

    // Another content comes under the name after the card, which cannot be removed as usual.
    for mapped in [false, true] {
        disk.wipe();
        older(&disk, &folder, 100);
        let bin = in_bin(&disk);
        let before = names_in(&user, "$I");
        let made = Rc::new(RefCell::new(None));
        let (kept, bin_folder) = (made.clone(), user.clone());
        at(Step::CardWritten, move || {
            let info = new_card_in(&bin_folder, &before);
            let name = info.file_name().unwrap().to_str().unwrap();
            let content = info.with_file_name(name.replacen("$I", "$R", 1));
            file(&content, 3);
            attributes(&info, "+R");
            let view = mapped.then(|| View::of(&info));
            *kept.borrow_mut() = Some((info, content, view));
        });
        let result = ours.put(&item);
        let (info, content, view) = made.borrow_mut().take().unwrap();
        let stays = there(&info);
        disk.fact(format!("ours: mapped {mapped}, stays {stays}"));
        assert!(!stays || mapped);
        assert!(stays || !mapped || has_users(&disk));
        assert_eq!(fs::metadata(&content).unwrap().len(), 3);
        assert_kept(&disk, &bin);
        if stays {
            let Err(RecycleError::Failed(Failure::Other(why))) = result else {
                panic!("{:?}", result.map(drop));
            };
            let told = format!("empty: {}", info.display());
            assert!(why.contains(&told) && !why.contains("not empty"), "{why}");
            assert!(fs::read(&info).unwrap().iter().all(|byte| *byte == 0));
            assert!(there(&item) && names_in(&user, "$I").len() == 2);
            assert_eq!(listed().unwrap().len(), 1);
            let refused = ours.put(&item).unwrap_err();
            assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown));
            assert!(there(&item));
            drop(view);
        } else {
            // It went in under another name.
            result.unwrap();
            let entry = entry_of(disk.entries(), &item);
            assert!(entry.content != content && listed().unwrap().len() == 2);
            assert!(restore(&entry.content) && there(&item));
        }
    }
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn mounted_only_in_a_folder() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let user = user.strip_prefix(&disk.root).unwrap();
    let real = disk.folder();
    file(real.join("a.txt"), 10);
    let name = real.file_name().unwrap();
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let outer = directory(temporary.path().join("outer"));
    let mounted = directory(outer.join("mounted"));
    let mount = mounted.to_str().unwrap().to_owned();
    let volume = expected("UNHOARD_TEST_VOLUME");
    let letter = disk.root.to_str().unwrap();
    let mounting = until_dropped("mountvol", [&mount, &volume], [&mount, "/D"]);
    let hide = || until_dropped("mountvol", [letter, "/D"], [letter, &volume]);

    let hidden = hide();
    let folder = mounted.join(name);
    let item = folder.join("a.txt");
    let ours = Ours::new(&disk, &folder);
    until_mounted_for_a_while();
    // Windows makes it, with no letter to ask with.
    remove(&mounted.join("$RECYCLE.BIN"));
    let (path, around) = (mount.clone(), outer.clone());
    at(Step::CardWritten, move || {
        assert!(fs::rename(&around, around.with_extension("away")).is_err());
        let unmounted = Command::new("mountvol").args([&path, "/D"]).output();
        assert!(!unmounted.unwrap().status.success());
    });
    let receipt = ours.put(&item).unwrap();
    assert!(!there(&item) && !forget(Step::CardWritten));
    let entry = entry_of(entries_in(&mounted.join(user)), &item);
    assert_eq!(listed_on(&mount).unwrap().len(), 1);
    assert!(restore(&entry.content) && there(&item));
    if let Some(receipt) = &receipt {
        let missing = ours.platform.open_recycled(receipt).unwrap_err();
        assert_eq!(missing, Failure::Missing);
    }

    // Found again whatever way leads to the volume by then.
    make_old(&item);
    let receipt = ours.put(&item).unwrap();
    let entry = entry_of(entries_in(&mounted.join(user)), &item);
    drop(mounting);
    if let Some(receipt) = &receipt {
        let held = ours.platform.open_recycled(receipt).unwrap();
        assert_eq!(ours.platform.state(&held).unwrap().logical, 10);
        let deleted = ours.platform.delete(held, &mut |_| true);
        assert_eq!(deleted, Ok(Deletion::Whole));
    }
    drop(hidden);
    for path in [entry.card, entry.content] {
        let path = disk.root.join(path.strip_prefix(&mounted).unwrap());
        assert_eq!(there(&path), receipt.is_none());
        remove_if_there(&path);
    }

    // The volume gets its letter back once the item has told its path.
    let mounting = until_dropped("mountvol", [&mount, &volume], [&mount, "/D"]);
    let hidden = hide();
    file(&item, 20);
    at(Step::PathTold, move || drop(hidden));
    ours.put(&item).unwrap();
    let entry = entry_of(disk.entries(), &real.join("a.txt"));
    assert!(restore(&entry.content) && there(&real.join("a.txt")));

    // Below a folder whose name is no text, as NTFS allows.
    let hidden = hide();
    let strange = OsString::from_wide(&[0xd800, u16::from(b'o')]);
    let strange = temporary.path().join(strange);
    fs::rename(&outer, &strange).unwrap();
    let below = strange.join("mounted").join(name);
    // For a moment Windows may still tell the old name.
    let ours = Ours::new(&disk, &below);
    let mut told = Vec::new();
    let moved = loop {
        told.push(fs::canonicalize(below.join("a.txt")));
        let moved = ours.put(&below.join("a.txt")).map(drop);
        if moved.is_ok() || told.len() == 60 {
            break moved;
        }
        assert_eq!(moved, Err(RecycleError::NoBin(NoBin::Unknown)));
        assert!(fs::metadata(below.join("a.txt")).is_ok());
        thread::sleep(Duration::from_secs(1));
    };
    disk.fact(format!("ours: below a strange name, told as {told:?}"));
    fs::rename(&strange, &outer).unwrap();
    drop(hidden);
    assert_eq!(moved, Ok(()));
    file(&item, 20);

    // Nowhere: no path leads to the item, and it could not come back.
    drop(mounting);
    let hidden = hide();
    let folder = Path::new(&volume).join(name);
    let ours = Ours::new(&disk, &folder);
    let item = folder.join("a.txt");
    assert_eq!(ours.asks(&ours.open(&item), 20), Err(NoBin::Unknown));
    let refused = ours.put(&item).unwrap_err();
    assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown));
    drop(hidden);
    assert!(there(&real.join("a.txt")));
}

/// In the first half second after a volume was mounted in a folder and lost its letter, Windows
/// often says that it made the Bin and has made only its outer folder: it took up to 433 ms until
/// all was there. From 2 s after mounting the first call made all of it, 90 times of 90.
fn until_mounted_for_a_while() {
    thread::sleep(Duration::from_secs(2));
}

/// Mounts the disk in this folder and takes its letter away, until what is returned is dropped.
fn mounted_only_in(disk: &Disk, folder: &Path) -> (Undo, Undo) {
    let mount = folder.to_str().unwrap();
    let volume = expected("UNHOARD_TEST_VOLUME");
    let letter = disk.root.to_str().unwrap();
    let mounting = until_dropped("mountvol", [mount, &volume], [mount, "/D"]);
    let hidden = until_dropped("mountvol", [letter, "/D"], [letter, &volume]);
    // The letter comes back first.
    (hidden, mounting)
}

/// All or nothing, and nothing only for as long as the volume is new there.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn right_after_mounting_it_is_whole_or_refused() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let user = user.strip_prefix(&disk.root).unwrap();
    let real = disk.folder();
    file(real.join("a.txt"), 10);
    let name = real.file_name().unwrap();
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let mut refused = 0;
    for round in 0..10 {
        let mounted = directory(temporary.path().join(round.to_string()));
        let _changed = mounted_only_in(&disk, &mounted);
        let folder = mounted.join(name);
        let item = folder.join("a.txt");
        let bin = mounted.join("$RECYCLE.BIN");
        let ours = Ours::new(&disk, &folder);
        remove(&bin);
        let (root, around) = (names_in(&mounted, ""), tree_of(&folder));
        match ours.put(&item) {
            Ok(_) => {}
            Err(RecycleError::NoBin(NoBin::Unknown)) => {
                refused += 1;
                assert!(tree_of(&folder) == around, "{round}");
                let mut now = names_in(&mounted, "");
                now.retain(|name| name != "$RECYCLE.BIN");
                assert_eq!(now, root, "{round}");
                // Of Windows alone: folders, and what makes Explorer show one as the Bin.
                if there(&bin) {
                    for (path, (attributes, ..)) in tree_of(&bin) {
                        let folder = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                        assert!(
                            folder || path.ends_with("desktop.ini"),
                            "{}",
                            path.display()
                        );
                    }
                }
                until_mounted_for_a_while();
                ours.put(&item).unwrap();
            }
            Err(other) => panic!("{round}: {other:?}"),
        }
        let entry = entry_of(entries_in(&mounted.join(user)), &item);
        assert!(!there(&item) && fs::metadata(&entry.content).unwrap().len() == 10);
        assert!(restore(&entry.content), "{round}");
        assert!(tree_of(&folder) == around, "{round}");
    }
    disk.fact(format!(
        "ours: right after mounting, refused {refused} times in 10"
    ));
}

/// So that it is seen if Windows leaves half a Bin at other times too.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_bin_is_made_every_time() {
    let disk = Disk::new();
    shell(&["query".into()]);
    let user = disk.user_folder();
    let user = user.strip_prefix(&disk.root).unwrap();
    let real = disk.folder();
    file(real.join("a.txt"), 10);
    let name = real.file_name().unwrap();
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let list = format!("D:P{}", only_for_the_user("OICI"));
    // How many times it took a second call, and a third.
    let calls = Rc::new(Cell::new([0, 0]));
    for mounted_only in [true, false] {
        for round in 0..20 {
            let mounted = directory(temporary.path().join(format!("{mounted_only}{round}")));
            // As new to the Shell each time.
            let changed = mounted_only.then(|| mounted_only_in(&disk, &mounted));
            // The letter comes back before the first round with it.
            if mounted_only || round == 0 {
                until_mounted_for_a_while();
            }
            let root = if mounted_only { &mounted } else { &disk.root };
            let folder = root.join(name);
            let item = folder.join("a.txt");
            let ours = Ours::new(&disk, &folder);
            remove(&root.join("$RECYCLE.BIN"));
            for call in 0..2 {
                let calls = calls.clone();
                at(Step::BinHalfMade, move || {
                    let mut counted = calls.get();
                    counted[call] += 1;
                    calls.set(counted);
                });
            }
            let start = Instant::now();
            let made = root.join(user);
            let mut refused = Vec::new();
            while let Err(why) = ours.put(&item) {
                let told = fs::canonicalize(&item);
                let bin = (there(&root.join("$RECYCLE.BIN")), there(&made));
                let took = start.elapsed().as_millis();
                refused.push(format!(
                    "{took} ms: {why:?}, told as {told:?}, there {bin:?}"
                ));
                assert!(took < 60_000, "{mounted_only} {round}: {refused:#?}");
                thread::sleep(Duration::from_millis(500));
            }
            if !refused.is_empty() {
                let calls = calls.get();
                disk.fact(format!(
                    "ours: MEASURE {mounted_only} {round} {calls:?}: {refused:#?}"
                ));
            }
            forget(Step::BinHalfMade);
            if has_users(&disk) {
                assert_eq!(list_of(&access(&made)), list, "{mounted_only} {round}");
            }
            let entry = entry_of(entries_in(&made), &item);
            assert!(!there(&item) && fs::metadata(&entry.content).unwrap().len() == 10);
            if round == 19 {
                assert!(restore(&entry.content) && there(&item));
            } else {
                fs::rename(&entry.content, &item).unwrap();
            }
            drop(changed);
        }
        let [second, third] = calls.replace([0, 0]);
        disk.fact(format!(
            "ours: mounted only {mounted_only}, in 20 a second call {second}, a third {third}"
        ));
    }
}

struct NoLedger;

impl Ledger for NoLedger {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        Ok(Ticket(0))
    }

    fn settle(&mut self, _: Ticket, _: &Ending) -> io::Result<()> {
        Ok(())
    }
}

/// Through the actions, as the program does.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn only_what_was_moved_is_freed() {
    let disk = Disk::new();
    let folder = disk.folder();
    let outside = directory(folder.join("outside"));
    fs::write(outside.join("target.txt"), "outside").unwrap();
    // One of the same place was already there.
    let single = file(folder.join("single.txt"), 5);
    recycle(&single, USUAL, "refuse");
    older(&disk, &folder, 100);
    let before = in_bin(&disk);

    file(&single, 10);
    let (full, mut files) = small_folder(folder.join("folder"));
    files.push(file(directory(full.join("inner")).join("three.txt"), 30));
    if has_users(&disk) {
        junction(&full.join("inner").join("junction"), &outside);
    }
    let restored = file(folder.join("restored.txt"), 20);
    let changed = file(folder.join("changed.txt"), 40);
    files.extend([&single, &restored, &changed].map(Clone::clone));
    files.iter().for_each(|file| make_old(file));

    let ours = Ours::new(&disk, &folder);
    let chosen = [&single, &full, &restored, &changed];
    let node = |path: &Path| -> NodeId {
        let tree = &ours.tree;
        let name = path.file_name().unwrap().as_encoded_bytes();
        let mut children = tree.children(tree.root());
        children.find(|&child| tree.name(child) == name).unwrap()
    };
    let requests = chosen.map(|path| Request {
        node: node(path),
        choice: Choice::Recycle,
    });
    let guard = Guard::new(&ours.tree, &[]).unwrap();
    let plan = Plan::new(&guard, &requests);
    let progress = Progress::default();
    let mut check =
        |_: &Item| -> Result<Prepared, Box<dyn Error + Send + Sync>> { Ok(Prepared::default()) };
    let outcome = run(&plan, &ours.platform, &mut check, &mut NoLedger, &progress);
    let done: Vec<_> = outcome.results.iter().map(|done| &done.status).collect();
    assert!(
        matches!(
            done[..],
            [Status::InBin, Status::InBin, Status::InBin, Status::InBin]
        ),
        "{done:?}"
    );
    assert!(
        outcome
            .bin
            .items()
            .iter()
            .all(|item| item.receipt().is_some() == has_users(&disk))
    );
    assert_kept(&disk, &before);
    if !has_users(&disk) {
        // Nothing could tell one of them from another in its place: they stay in the Bin.
        let bin = in_bin(&disk);
        let freed = free_now(
            outcome.bin,
            Irrevocable::confirmed_by_user(),
            &ours.platform,
            &mut |_| Ok(()),
            &mut NoLedger,
            &progress,
        );
        let deleted = |status: &Status| matches!(status, Status::Deleted);
        assert!(!freed.results.iter().any(|result| deleted(&result.status)));
        assert!(in_bin(&disk) == bin);
        return;
    }
    // Beside the entry that was already there.
    let ours_of = |path: &Path| {
        let mut entries = disk.entries();
        entries.retain(|entry| {
            let below = entry.card.strip_prefix(disk.bin()).unwrap();
            !before.as_ref().unwrap().contains_key(below)
        });
        entry_of(entries, path)
    };
    let [first, whole, back, other] = chosen.map(|path| ours_of(path));

    assert!(restore(&back.content) && there(&restored));
    fs::write(&other.content, "written in the Bin").unwrap();
    // A later one of the same place.
    file(&single, 7);
    recycle(&single, USUAL, "refuse");
    let kept = in_bin(&disk);
    let freed = free_now(
        outcome.bin,
        Irrevocable::confirmed_by_user(),
        &ours.platform,
        &mut |_| Ok(()),
        &mut NoLedger,
        &progress,
    );
    let status = |path: &Path| {
        let name = path.file_name().unwrap().as_encoded_bytes();
        let mut results = freed.results.iter();
        let result = results.find(|result| result.path.last().is_some_and(|last| last == name));
        &result.unwrap().status
    };
    for path in [&single, &full] {
        assert!(
            matches!(status(path), Status::Deleted),
            "{:?}",
            status(path)
        );
    }
    let [missing, written] = [&restored, &changed].map(|path| status(path));
    assert!(
        matches!(missing, Status::Skipped(Skip::Missing)),
        "{missing:?}"
    );
    assert!(
        matches!(written, Status::Skipped(Skip::Changed)),
        "{written:?}"
    );

    // Nothing else is gone, and of these no half is left.
    let mut kept = kept.unwrap();
    for entry in [&first, &whole] {
        assert!(!there(&entry.card) && !there(&entry.content));
        let [card, content] =
            [&entry.card, &entry.content].map(|path| path.strip_prefix(disk.bin()).unwrap());
        kept.retain(|path, _| !path.starts_with(card) && !path.starts_with(content));
    }
    assert!(in_bin(&disk).unwrap() == kept);
    assert!(there(&restored) && there(&outside.join("target.txt")));
    let contents = disk
        .entries()
        .into_iter()
        .filter(|entry| there(&entry.content));
    let mut sizes: Vec<_> = contents.map(|entry| entry.size).collect();
    sizes.sort();
    assert_eq!(sizes, [5, 7, 40, 100]);
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_bin_that_is_not_sound_takes_nothing() {
    let disk = Disk::new();
    let folder = disk.folder();
    let item = file(folder.join("a.txt"), 10);
    let ours = Ours::new(&disk, &folder);
    let elsewhere = directory(folder.join("elsewhere"));
    let refused = |what: &str| {
        let was = tree_of(&item);
        assert_eq!(
            ours.asks(&ours.open(&item), 10),
            Err(NoBin::Unknown),
            "{what}"
        );
        let refused = ours.put(&item).unwrap_err();
        assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown), "{what}");
        assert!(tree_of(&item) == was, "{what}");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "{what}");
    };
    let fresh = || {
        remove_if_there(&disk.bin());
        shell(&["query".into()]);
        disk.user_folder()
    };
    fresh();
    remove(&disk.bin());
    file(disk.bin(), 0);
    refused("a file for all");
    remove(&disk.bin());
    if has_users(&disk) {
        junction(&disk.bin(), &elsewhere);
        refused("a junction for all");
        remove(&disk.bin());
        let user = fresh();
        remove(&user);
        file(&user, 0);
        refused("a file for the user");
        remove(&user);
        junction(&user, &elsewhere);
        refused("a junction for the user");
        remove(&user);

        let user = fresh();
        let rights = access(&user);
        let list = list_of(&rights).to_owned();
        set_access(&user, &format!("{list}(A;OICI;FA;;;WD)"));
        refused("open to everybody");
        assert!(names_in(&user, "$").is_empty());
        set_access(&user, &list);
        let receipt = ours.put(&item).unwrap();
        assert!(ours.platform.open_recycled(&receipt.unwrap()).is_ok());
    }
    remove_if_there(&disk.bin());
}

/// The same user, without the rights of the administrators.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_standard_user_too() {
    if env::args().any(|argument| argument == AS_STANDARD_USER) {
        a_standard_user_inside();
        std::process::exit(PASSED);
    }
    let disk = Disk::new();
    if has_users(&disk) {
        let theirs = directory(disk.root.join("theirs of ours"));
        let output = Command::new("icacls")
            .arg(&theirs)
            .args(["/inheritance:r", "/grant", "*S-1-5-32-544:(OI)(CI)F"])
            .args(["*S-1-5-32-545:(OI)(CI)RX"])
            .output();
        assert!(output.unwrap().status.success());
        file(theirs.join("theirs.txt"), 10);
    }
    // In the Bin that the administrator made, and in one made without rights.
    shell(&["query".into()]);
    for _ in 0..2 {
        let arguments = format!(
            "--exact ours::a_standard_user_too --ignored --nocapture --skip {AS_STANDARD_USER}"
        );
        let code = run_with_token(&restricted_token(), &arguments, Duration::from_secs(300));
        assert_eq!(code, PASSED as u32, "failed without administrator rights");
        disk.reset();
        remove(&disk.bin());
    }
}

fn a_standard_user_inside() {
    assert!(!is_elevated());
    let (root, volume) = drive();
    let disk = Disk {
        root,
        file_system: volume.file_system,
        total: volume.total,
        made: Cell::new(0),
    };
    let folder = disk.folder();
    let single = file(folder.join("a.txt"), 10);
    let (full, files) = small_folder(folder.join("folder"));
    files
        .iter()
        .chain([&single])
        .for_each(|file| make_old(file));
    // Windows does not tell a token made from that of an administrator what a letter stands for,
    // as it does whoever has signed in.
    let volume = PathBuf::from(expected("UNHOARD_TEST_VOLUME"));
    let by_name = |path: &Path| volume.join(path.strip_prefix(&disk.root).unwrap());
    let ours = Ours::new(&disk, &by_name(&folder));
    for item in [&single, &full] {
        ours.put(&by_name(item)).unwrap();
        let entry = entry_of(disk.entries(), item);
        assert!(!there(item) && restore(&entry.content) && there(item));
        let Some(receipt) = ours.put(&by_name(item)).unwrap() else {
            continue;
        };
        let entry = entry_of(disk.entries(), item);
        let held = ours.platform.open_recycled(&receipt).unwrap();
        ours.platform.state(&held).unwrap();
        let deleted = ours.platform.delete(held, &mut |_| true);
        assert_eq!(deleted, Ok(Deletion::Whole));
        assert!(!there(&entry.card) && !there(&entry.content));
    }
    if has_users(&disk) {
        // What the user may not delete stays.
        let theirs = disk.root.join("theirs of ours");
        let item = theirs.join("theirs.txt");
        let bin = in_bin(&disk);
        let ours = Ours::new(&disk, &by_name(&theirs));
        let refused = ours.put(&by_name(&item)).unwrap_err();
        assert_eq!(refused, RecycleError::Failed(Failure::Denied));
        assert!(there(&item) && in_bin(&disk) == bin);
    }
}

/// Two moves of this program, each of which would fit alone.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn two_at_once_do_not_share_the_same_room() {
    let disk = Disk::new();
    let lasting = has_users(&disk);
    // The second time there is room, but the Bin is turned off while the other one waits.
    for (size, off, expected) in [(100, false, NoBin::Full), (10, true, NoBin::Disabled)] {
        disk.reset();
        set_volume("MaxCapacity", ROOM);
        shell(&["query".into()]);
        let folder = disk.folder();
        let first = file(folder.join("first.bin"), size * MB);
        let second = file(folder.join("second.bin"), size * MB);
        let ours = Ours::new(&disk, &folder);
        let other = Rc::new(RefCell::new(None));
        let (kept, item) = (other.clone(), second.clone());
        at(Step::ItemCounted, move || {
            let (done, wait) = mpsc::channel();
            let thread = thread::spawn(move || {
                // One of its own, as another window would have.
                let result = Ours::of(&folder, lasting).put(&item).map(drop);
                _ = done.send(());
                result
            });
            let ended = wait.recv_timeout(Duration::from_secs(10));
            if off {
                turn_off("off");
            }
            *kept.borrow_mut() = Some((thread, ended));
        });
        ours.put(&first).unwrap();
        let (thread, ended) = other.borrow_mut().take().unwrap();
        let result = thread.join().unwrap();
        assert_eq!(ended, Err(RecvTimeoutError::Timeout), "it did not wait");
        assert_eq!(result, Err(RecycleError::NoBin(expected)));
        assert!(!there(&first) && there(&second));
        assert_eq!(disk.entries().len(), 1);
    }
}

/// On exFAT nothing in a file tells its volume. To be run first: on two volumes of the same size
/// that were just formatted, folders made one after the other get the same places.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn the_same_file_of_another_volume_is_not_it() {
    let disk = Disk::new();
    if has_users(&disk) {
        return;
    }
    let temporary = tempfile::tempdir_in(expected("RUNNER_TEMP")).unwrap();
    let place = |name: &str| temporary.path().join(name);
    let volumes = ["UNHOARD_TEST_VOLUME", "UNHOARD_TEST_TWIN"].map(expected);
    let mounts = ["outer", "twin"].map(|name| directory(directory(place(name)).join("mounted")));
    let mounting = [0, 1].map(|at| {
        let mount = mounts[at].to_str().unwrap();
        until_dropped("mountvol", [mount, &volumes[at]], [mount, "/D"])
    });
    let letter = disk.root.to_str().unwrap();
    let hidden = until_dropped("mountvol", [letter, "/D"], [letter, &volumes[0]]);
    until_mounted_for_a_while();

    // A file in a folder of its own, by its number.
    let made = SystemTime::now() - Duration::from_secs(3_600);
    let numbered = |mount: &Path| -> BTreeMap<u64, PathBuf> {
        let numbers = directory(mount.join("numbers"));
        let folders = (0..200).map(|name| directory(numbers.join(name.to_string())));
        folders
            .map(|folder| {
                let path = file(folder.join("a.txt"), 0);
                let writer = OpenOptions::new().write(true).open(&path).unwrap();
                let times = fs::FileTimes::new();
                let times = times.set_created(made).set_modified(made);
                writer.set_times(times).unwrap();
                drop(writer);
                (id(&path), folder)
            })
            .collect()
    };
    let [ours_by_number, theirs] = [0, 1].map(|at| numbered(&mounts[at]));
    let same = ours_by_number
        .iter()
        .find_map(|(number, folder)| Some((folder, theirs.get(number)?)));
    let (folder, twin) = same.expect("no number twice: run it first");
    let below = Path::new("same").join("a.txt");
    fs::rename(folder, mounts[0].join("same")).unwrap();
    fs::rename(twin, mounts[1].join("same")).unwrap();
    let [item, other] = [0, 1].map(|at| mounts[at].join(&below));
    assert_eq!(id(&item), id(&other));

    let ours = Ours::new(&disk, &mounts[0].join("same"));
    let names = ["outer", "twin", "exchanged"].map(place);
    let [outer, standing_in, exchanged] = names.clone();
    at(Step::PathTold, move || {
        fs::rename(&outer, &exchanged).unwrap();
        fs::rename(&standing_in, &outer).unwrap();
    });
    let result = ours.put(&item).map(drop);
    assert!(!forget(Step::PathTold));
    let [outer, standing_in, exchanged] = &names;
    let real = exchanged.join("mounted");
    let told: Vec<_> = there(&real.join("$RECYCLE.BIN"))
        .then(|| entries_in(&real.join("$RECYCLE.BIN")))
        .into_iter()
        .flatten()
        .map(|entry| entry.original)
        .collect();
    disk.fact(format!(
        "ours: exchanged for its twin, {result:?}, card {told:?}"
    ));
    let twin_stays = there(&item);
    let stays = there(&real.join(&below));
    fs::rename(outer, standing_in).unwrap();
    fs::rename(exchanged, outer).unwrap();
    drop((hidden, mounting));
    assert!(twin_stays);
    match result {
        // It tells where the item was, not the twin.
        Ok(()) => assert_eq!(told, [real.join(&below).to_str().unwrap()]),
        Err(refused) => {
            assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown));
            assert!(stays && told.is_empty(), "{told:?}");
        }
    }
}

/// It comes there right before Windows is asked, which on exFAT may then never answer.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_file_in_place_of_the_bin_is_seen() {
    let disk = Disk::new();
    let folder = disk.folder();
    let item = file(folder.join("a.txt"), 10);
    for known in [false, true] {
        remove_if_there(&disk.bin());
        if known {
            shell(&["query".into()]);
            remove(&disk.bin());
        }
        let bin = disk.bin();
        at(Step::BinMissing, move || _ = file(&bin, 0));
        let start = Instant::now();
        let refused = Ours::new(&disk, &folder).put(&item).unwrap_err();
        let took = start.elapsed().as_secs();
        disk.fact(format!(
            "ours: a file in place of the Bin, known {known}: {took} s"
        ));
        assert_eq!(refused, RecycleError::NoBin(NoBin::Unknown));
        assert!(there(&item) && took < 90 && !forget(Step::BinMissing));
        assert!(fs::metadata(disk.bin()).unwrap().is_file());
    }
    remove(&disk.bin());
}
