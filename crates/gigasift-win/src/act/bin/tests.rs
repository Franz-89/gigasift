use std::fs;
use std::ops::ControlFlow;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use gigasift_actions::{Deletion, Entry, Platform};
use gigasift_core::scan::{Progress, Scanner};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    SetFileAttributesW,
};

use super::card::tests::card;
use super::folders::tests::{TempDir, open_folder, set_access, with_folders};
use super::*;
use crate::act::hooks;
use crate::junction::{junction, turn_into_junction};
use crate::setup::{Closed, make_old, verbatim};
use crate::walk::WalkScanner;

const MEGABYTE: u64 = 1 << 20;
const USER: &str = "S-1-5-21-1-2-3-1001";

fn disk(root: &Path) -> WinPlatform {
    let scanner = WalkScanner {
        root: root.to_path_buf(),
        threads: 1,
    };
    let scan = scanner.scan(&Progress::default()).unwrap();
    WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method).unwrap()
}

fn open(disk: &WinPlatform, root: &Path, name: &str) -> Held {
    let root = root.as_os_str().as_encoded_bytes();
    disk.open(&[root, name.as_bytes()]).unwrap()
}

#[test]
fn only_known_disks_have_a_bin_that_is_known() {
    use DriveKind::{Fixed, Network, Other, Removable};
    assert_eq!(has_a_bin(Fixed, "NTFS"), Ok(true));
    assert_eq!(has_a_bin(Fixed, "ReFS"), Ok(true));
    assert_eq!(has_a_bin(Fixed, "exFAT"), Ok(false));
    for file_system in ["NTFS", "exFAT", "FAT32", ""] {
        for kind in [Removable, Network] {
            assert_eq!(has_a_bin(kind, file_system), Err(NoBin::Unsupported));
        }
        assert_eq!(has_a_bin(Other, file_system), Err(NoBin::Unknown));
    }
    for file_system in ["FAT32", "FAT", "UDF", "ntfs", ""] {
        assert_eq!(has_a_bin(Fixed, file_system), Err(NoBin::Unknown));
    }
}

#[test]
fn the_volume_is_named_by_its_guid() {
    let root = r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\";
    for path in [root.to_string(), format!(r"{root}a\b"), format!("{root}}}")] {
        assert_eq!(volume_root(&path).as_deref(), Some(root), "{path}");
    }
    let volume = BinVolume {
        root: root.to_string(),
        total: 1,
        per_user: true,
    };
    assert_eq!(volume.guid(), "{0a1b2c3d-0000-0000-0000-100000000000}");
    for path in [
        r"\\?\C:\a",
        root.trim_end_matches('\\'),
        r"\\?\Volume\a",
        "",
    ] {
        assert_eq!(volume_root(path), None, "{path}");
    }
}

/// Only asks about the volume.
#[test]
fn the_volume_is_asked_of_the_item() {
    let root = TempDir::new().unwrap();
    let path = root.path().join("a.txt");
    fs::write(&path, "text").unwrap();
    let volume = BinVolume::of(&File::open(&path).unwrap()).unwrap();
    let letter: PathBuf = verbatim(root.path()).ancestors().last().unwrap().into();
    let letter = letter.to_str().unwrap();
    assert_eq!(volume.root, volume::volume_name(letter).unwrap());
    let asked = volume::query(letter.to_string()).unwrap();
    assert_eq!(volume.total, asked.total);
    assert!(volume.guid().starts_with('{') && volume.guid().ends_with('}'));
    let facts = |root: &OsStr| volume_facts(&open_volume(root).unwrap()).unwrap().id;
    assert_eq!(facts(volume.root.as_ref()), facts(root.path().as_os_str()));
}

#[test]
fn what_is_in_a_bin_is_told() {
    let is = |place: &str| is_in_a_bin(&place.encode_utf16().collect::<Vec<_>>());
    for place in [
        r"\$RECYCLE.BIN",
        r"\$Recycle.Bin\S-1-5-18",
        r"\$recycle.bin\S-1-5-18\$R123456\a",
    ] {
        assert!(is(place), "{place}");
    }
    for place in [r"\a\$RECYCLE.BIN\b", r"\$RECYCLE.BIN2\a", r"\a", r"\", ""] {
        assert!(!is(place), "{place}");
    }
}

#[test]
fn the_folders_of_a_network_disk_are_bins_on_a_share_only() {
    for name in [
        "#recycle", "#Recycle", "@Recycle", "@recycle", ".recycle", "trashbox",
    ] {
        assert!(is_taken_for_a_bin(name.as_bytes(), true), "{name}");
        assert!(!is_taken_for_a_bin(name.as_bytes(), false), "{name}");
    }
    assert!(is_taken_for_a_bin(b"$Recycle.Bin", true));
    assert!(is_taken_for_a_bin(b"$Recycle.Bin", false));
    // Names that somebody may give an ordinary folder.
    for name in [
        "recycle",
        "Recycle Bin",
        "@Recycled",
        "#recycle.old",
        "Trash",
        "",
    ] {
        assert!(!is_taken_for_a_bin(name.as_bytes(), true), "{name}");
    }
}

#[test]
fn on_a_share_the_server_is_no_folder_and_the_share_is_one() {
    let is = |place: &str| is_below_a_bin(&place.encode_utf16().collect::<Vec<_>>(), true);
    for place in [
        r"\nas\@Recycle",
        r"\nas\trashbox\sub",
        r"\nas\work\#recycle",
    ] {
        assert!(is(place), "{place}");
    }
    for place in [r"\trashbox\work", r"\trashbox\work\sub", r"\nas\work", ""] {
        assert!(!is(place), "{place}");
    }
}

#[test]
fn each_refusal_says_the_right_thing() {
    let capacity = 1_000 * MEGABYTE;
    let of = |megabytes: u64| Content {
        size: megabytes * MEGABYTE,
        ..Content::default()
    };
    let judge = |taken, content| judge(capacity, taken, 60, &content);
    // The margin here is 64 MB.
    assert_eq!(judge(Ok(0), of(936)), Ok(()));
    assert_eq!(judge(Ok(900 * MEGABYTE), of(36)), Ok(()));
    assert_eq!(judge(Ok(900 * MEGABYTE), of(37)), Err(NoBin::Full));
    // Emptying the Bin would be of no use.
    for megabytes in [937, 1_001, 1 << 30] {
        for taken in [Ok(0), Ok(capacity)] {
            assert_eq!(judge(taken, of(megabytes)), Err(NoBin::TooLarge));
        }
    }
    // Something in the Bin is not as expected, and so is all else about it.
    for megabytes in [1, 937, 1 << 30] {
        assert_eq!(
            judge(Err(NoBin::Unknown), of(megabytes)),
            Err(NoBin::Unknown)
        );
    }

    let cloud = Content {
        cloud: true,
        longest: 40_000,
        ..of(5_000)
    };
    assert_eq!(judge(Err(NoBin::Unknown), cloud), Err(NoBin::CloudOnly));

    let deep = |longest| Content { longest, ..of(1) };
    // Windows opens a path of this length only with `\\?\` in front.
    let most = (LONGEST_PATH - 4 - 60 - LONGEST_NAME - 2) as u64;
    assert_eq!(judge(Ok(0), deep(most)), Ok(()));
    assert_eq!(judge(Ok(0), deep(most + 1)), Err(NoBin::PathTooLong));
    assert_eq!(judge(Ok(0), deep(u64::MAX)), Err(NoBin::PathTooLong));
    assert_eq!(
        judge(Err(NoBin::Unknown), deep(most + 1)),
        Err(NoBin::Unknown)
    );
}

/// What `item` in this folder holds.
fn content_of(root: &Path) -> Result<Content, NoBin> {
    let disk = disk(root);
    let held = open(&disk, root, "item");
    let own = regrip(&held.item, Grip::ALONE).unwrap();
    disk.content(&own, held.elsewhere.get())
}

#[test]
fn an_item_is_counted_as_it_is_now() {
    let root = TempDir::new().unwrap();
    let item = root.path().join("item");
    let elsewhere = root.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(
        elsewhere.join("a name longer than any other in the item"),
        "x",
    )
    .unwrap();
    let is = |size, longest| {
        Ok(Content {
            size,
            longest,
            cloud: false,
        })
    };

    fs::write(&item, "12345").unwrap();
    assert_eq!(content_of(root.path()), is(5, 0));
    fs::remove_file(&item).unwrap();
    junction(&item, &elsewhere);
    assert_eq!(content_of(root.path()), is(0, 0));
    fs::remove_dir(&item).unwrap();

    fs::create_dir_all(item.join(r"one\two")).unwrap();
    fs::create_dir(item.join("three")).unwrap();
    assert_eq!(content_of(root.path()), is(0, 7));
    fs::write(item.join("a"), "1").unwrap();
    fs::write(item.join(r"one\two\è"), "22").unwrap();
    fs::write(item.join(r"three\😀.txt"), "4444").unwrap();
    // In characters of UTF-16, two for the face.
    assert_eq!(content_of(root.path()), is(7, 12));
    junction(&item.join(r"three\junction"), &elsewhere);
    assert_eq!(content_of(root.path()), is(7, 14));
    // The folder still lists the size it had by this name.
    let other = root.path().join("other name");
    fs::hard_link(item.join("a"), &other).unwrap();
    fs::write(&other, vec![0; 1_000]).unwrap();
    assert_eq!(content_of(root.path()), is(1_006, 14));
}

fn set_attributes(path: &Path, attributes: u32) {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the path is null-terminated.
    assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) }, 0);
}

#[test]
fn what_is_only_in_the_cloud_is_told_and_not_opened() {
    let root = TempDir::new().unwrap();
    let item = root.path().join("item");
    let cloud = Ok(Content {
        cloud: true,
        ..Content::default()
    });
    fs::create_dir_all(item.join(r"one\two")).unwrap();
    fs::write(item.join(r"one\two\deep"), "text").unwrap();
    assert_eq!(content_of(root.path()).map(|told| told.cloud), Ok(false));
    for name in ["item", "one", "two", "deep"] {
        let _listed = hooks::list_as(name, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS);
        assert_eq!(content_of(root.path()), cloud, "{name}");
    }
    for path in [item.join(r"one\two\deep"), item.clone()] {
        set_attributes(&path, FILE_ATTRIBUTE_OFFLINE);
        assert_eq!(content_of(root.path()), cloud, "{}", path.display());
        set_attributes(&path, FILE_ATTRIBUTE_NORMAL);
    }
    assert_eq!(content_of(root.path()).map(|told| told.size), Ok(4));
}

/// The attribute that anybody can set, here once the folder was listed and before the entry is
/// opened.
#[test]
fn what_leaves_the_disk_during_the_count_is_noticed() {
    let root = TempDir::new().unwrap();
    let item = root.path().join("item");
    fs::create_dir(&item).unwrap();
    fs::write(item.join("a"), "text").unwrap();
    let path = item.join("a");
    hooks::at(Step::EntryListed, move || {
        set_attributes(&path, FILE_ATTRIBUTE_OFFLINE);
    });
    assert_eq!(content_of(root.path()).map(|told| told.cloud), Ok(true));
    assert!(!hooks::forget(Step::EntryListed));
}

/// Some of these cannot even be opened.
#[test]
fn what_the_folder_tells_to_be_elsewhere_is_not_opened() {
    let root = TempDir::new().unwrap();
    let item = root.path().join("item");
    fs::create_dir(&item).unwrap();
    fs::write(item.join("a"), "text").unwrap();
    set_attributes(&item.join("a"), FILE_ATTRIBUTE_OFFLINE);
    hooks::at(Step::EntryListed, || panic!("it was opened"));
    assert_eq!(content_of(root.path()).map(|told| told.cloud), Ok(true));
    assert!(hooks::forget(Step::EntryListed));
}

/// So that the Bin gives the same answer before the item is held for it.
#[test]
fn what_was_seen_elsewhere_in_a_folder_is_kept_in_mind() {
    let root = TempDir::new().unwrap();
    let item = root.path().join("item");
    fs::create_dir_all(item.join("inner")).unwrap();
    fs::write(item.join(r"inner\a"), "text").unwrap();
    let disk = disk(root.path());
    let look = || {
        let held = open(&disk, root.path(), "item");
        let mut cloud = false;
        let mut visit = |entry: &Entry<'_>| {
            cloud |= entry.state.cloud;
            ControlFlow::Continue(())
        };
        disk.contents(&held, &mut visit).unwrap();
        // The listing says it of the entry, and the held item remembers it.
        assert_eq!(cloud, held.elsewhere.get());
        held.elsewhere.get()
    };
    assert!(!look());
    set_attributes(&item.join(r"inner\a"), FILE_ATTRIBUTE_OFFLINE);
    assert!(look());
    set_attributes(&item.join(r"inner\a"), FILE_ATTRIBUTE_NORMAL);
    assert!(!look());
    set_attributes(&item, FILE_ATTRIBUTE_OFFLINE);
    assert!(open(&disk, root.path(), "item").elsewhere.get());
}

#[test]
fn an_item_that_cannot_be_counted_is_unknown() {
    let root = TempDir::new().unwrap();
    let inner = root.path().join(r"item\one\two");
    fs::create_dir_all(&inner).unwrap();
    fs::write(inner.join("a"), "text").unwrap();
    let disk = disk(root.path());
    let held = open(&disk, root.path(), "item");
    let closed = Closed::new(inner);
    assert_eq!(disk.content(&held.item, false), Err(NoBin::Unknown));
    drop(closed);
    assert!(disk.content(&held.item, false).is_ok());
}

/// These end before the Bin is looked for.
#[test]
fn an_item_that_cannot_be_held_is_not_moved() {
    let root = TempDir::new().unwrap();
    let path = root.path().join("item");
    fs::write(&path, "text").unwrap();
    let disk = disk(root.path());
    let opened = || open(&disk, root.path(), "item");
    let recycled = |held| disk.recycle(held).unwrap_err();

    let held = opened();
    let writer = OpenOptions::new().append(true).open(&path).unwrap();
    assert_eq!(recycled(held), RecycleError::Failed(Failure::InUse));
    drop(writer);

    let held = opened();
    let away = root.path().join("away");
    fs::rename(&path, &away).unwrap();
    fs::write(&path, "another").unwrap();
    let error = recycled(held);
    assert!(matches!(error, RecycleError::Failed(Failure::Other(_))));
    assert_eq!(fs::read(&away).unwrap(), b"text");
    assert_eq!(fs::read(&path).unwrap(), b"another");

    let held = opened();
    fs::remove_file(&path).unwrap();
    assert_eq!(recycled(held), RecycleError::Failed(Failure::Missing));
}

/// Holding it could stand in the way of others, for an item that goes nowhere.
#[test]
fn what_has_no_bin_is_not_even_held() {
    let root = TempDir::new().unwrap();
    let path = root.path().join("item");
    fs::write(&path, "text").unwrap();
    let disk = disk(root.path());
    let in_a_bin = || {
        let mut held = open(&disk, root.path(), "item");
        held.place = r"\$RECYCLE.BIN\item".encode_utf16().collect();
        held
    };
    let unknown = RecycleError::NoBin(NoBin::Unknown);
    let held = in_a_bin();
    hooks::at(Step::ItemHeld, || {});
    assert_eq!(disk.recycle(held).unwrap_err(), unknown);
    assert!(hooks::forget(Step::ItemHeld), "it was held");
    // Of what is gone nothing else can be told.
    let held = in_a_bin();
    fs::remove_file(&path).unwrap();
    let missing = RecycleError::Failed(Failure::Missing);
    assert_eq!(disk.recycle(held).unwrap_err(), missing);
}

/// A folder that stands for the root of a volume, with an entry in its Bin.
struct Moved {
    root: TempDir,
    folder: PathBuf,
    disk: WinPlatform,
    receipt: Receipt,
}

impl Moved {
    /// `make` makes the content at the path it is given.
    fn new(user: Option<&str>, make: impl FnOnce(&Path)) -> Self {
        let root = with_folders(user.unwrap_or_default());
        let folder = root
            .path()
            .join(folders::NAME)
            .join(user.unwrap_or_default());
        let names = Names {
            card: "$IABCDEF.txt".into(),
            content: "$RABCDEF.txt".into(),
        };
        make(&folder.join(&names.content));
        let bytes = card(r"C:\a.txt", 4).to_bytes().unwrap();
        fs::write(folder.join(&names.card), &bytes).unwrap();
        // Another one, older.
        fs::write(folder.join("$RZZZZZZ.txt"), "older").unwrap();
        fs::write(folder.join("$IZZZZZZ.txt"), &bytes).unwrap();

        let same = |name: &OsStr| {
            let mut options = OpenOptions::new();
            let options = options.access_mode(Grip::ASKING.access);
            let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
            let file = options.custom_flags(flags).open(folder.join(name));
            Same::of(&file.unwrap()).unwrap()
        };
        let path = verbatim(root.path()).into_os_string();
        let opened = open_volume(&path).unwrap();
        let receipt = Receipt {
            mark: Mark::of(&opened, &volume_facts(&opened).unwrap()).unwrap(),
            root: path,
            user: user.map(str::to_string),
            content: same(&names.content),
            card: same(&names.card),
            names,
        };
        Self {
            disk: disk(root.path()),
            root,
            folder,
            receipt,
        }
    }

    fn file(user: Option<&str>) -> Self {
        Self::new(user, |path| {
            fs::write(path, "text").unwrap();
            make_old(path);
        })
    }

    fn open(&self) -> Result<Held, Failure> {
        self.disk.open_recycled(&self.receipt)
    }

    /// As whoever empties what it moved.
    fn delete(&self) -> Result<Deletion, Failure> {
        let held = self.open()?;
        self.disk.state(&held)?;
        self.disk.delete(held, &mut |_| true)
    }

    fn path(&self, sign: &str) -> PathBuf {
        self.folder.join(format!("${sign}ABCDEF.txt"))
    }

    /// What is left in the folder.
    fn names(&self) -> Vec<String> {
        let entries = fs::read_dir(&self.folder).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<String> = names.collect();
        names.sort();
        names
    }

    #[track_caller]
    fn assert_other(&self) {
        let opened = self.open().map(drop);
        assert!(matches!(opened, Err(Failure::Other(_))), "{opened:?}");
    }
}

const OLDER: [&str; 2] = ["$IZZZZZZ.txt", "$RZZZZZZ.txt"];

#[test]
fn an_entry_is_opened_again_and_goes_with_its_card() {
    for user in [Some(USER), None] {
        let moved = Moved::file(user);
        let held = moved.open().unwrap();
        let state = moved.disk.state(&held).unwrap();
        assert_eq!((state.kind, state.logical), (Kind::File, 4));
        // Neither the Bin nor its folders can be exchanged meanwhile.
        let outer = moved.root.path().join(folders::NAME);
        assert!(fs::rename(&outer, moved.root.path().join("away")).is_err());
        drop(held);
        assert_eq!(moved.delete(), Ok(Deletion::Whole));
        assert_eq!(moved.names(), OLDER);
        assert_eq!(moved.open().unwrap_err(), Failure::Missing);
    }
}

#[test]
fn a_folder_of_the_bin_goes_with_its_card_once_it_is_empty() {
    let moved = Moved::new(Some(USER), |path| {
        fs::create_dir_all(path.join("inner")).unwrap();
        fs::write(path.join(r"inner\a"), "text").unwrap();
        make_old(&path.join(r"inner\a"));
    });
    let held = moved.open().unwrap();
    moved.disk.state(&held).unwrap();
    let mut names = Vec::new();
    let listed = moved.disk.contents(&held, &mut |entry| {
        names.push(String::from_utf8(entry.name.to_vec()).unwrap());
        ControlFlow::Continue(())
    });
    assert_eq!((listed, names), (Ok(()), vec!["inner".into(), "a".into()]));
    // Something is refused: the card stays, or the rest could not be restored.
    let left = moved.disk.delete(held, &mut |entry| entry.name != b"a");
    assert_eq!(left, Ok(Deletion::Partial { left: 3 }));
    assert!(moved.path("I").exists() && moved.path("R").join(r"inner\a").exists());
    assert_eq!(moved.delete(), Ok(Deletion::Whole));
    assert_eq!(moved.names(), OLDER);
}

#[test]
fn a_link_in_the_bin_is_opened_itself() {
    let target = TempDir::new().unwrap();
    fs::write(target.path().join("a"), "text").unwrap();
    let moved = Moved::new(Some(USER), |path| junction(path, target.path()));
    let held = moved.open().unwrap();
    assert_eq!(moved.disk.state(&held).unwrap().kind, Kind::Link);
    drop(held);
    assert_eq!(moved.delete(), Ok(Deletion::Whole));
    assert_eq!(moved.names(), OLDER);
    assert!(target.path().join("a").exists());
}

#[test]
fn an_item_no_longer_in_the_bin_is_missing() {
    let moved = Moved::file(Some(USER));
    // As Windows restores it: the card stays for a while.
    let restored = moved.root.path().join("a.txt");
    fs::rename(moved.path("R"), &restored).unwrap();
    assert_eq!(moved.open().unwrap_err(), Failure::Missing);
    assert_eq!(moved.delete(), Err(Failure::Missing));
    assert_eq!(fs::read(&restored).unwrap(), b"text");
    assert!(moved.path("I").exists());
}

#[test]
fn nothing_else_is_opened_in_the_place_of_an_entry() {
    // Another item with the same name, content and dates.
    let moved = Moved::file(Some(USER));
    let away = moved.root.path().join("away");
    fs::rename(moved.path("R"), &away).unwrap();
    fs::copy(&away, moved.path("R")).unwrap();
    moved.assert_other();
    fs::remove_file(moved.path("R")).unwrap();
    fs::create_dir(moved.path("R")).unwrap();
    moved.assert_other();
    fs::remove_dir(moved.path("R")).unwrap();
    fs::rename(&away, moved.path("R")).unwrap();
    assert!(moved.open().is_ok());
}

#[test]
fn a_bin_that_cannot_be_reached_is_not_a_missing_item() {
    let moved = Moved::file(Some(USER));
    let outer = moved.root.path().join(folders::NAME);
    for folder in [&moved.folder, &outer] {
        let away = moved.root.path().join("away");
        fs::rename(folder, &away).unwrap();
        moved.assert_other();
        // A link to the very same folder is not it.
        junction(folder, &away);
        moved.assert_other();
        fs::remove_dir(folder).unwrap();
        fs::rename(&away, folder).unwrap();
        assert!(moved.open().is_ok());
    }

    // The volume is not there, or another one is.
    let mut moved = moved;
    let real = moved.receipt.root.clone();
    let other = with_folders(USER);
    let copy = other.path().join(folders::NAME).join(USER);
    fs::hard_link(moved.path("R"), copy.join("$RABCDEF.txt")).unwrap();
    fs::hard_link(moved.path("I"), copy.join("$IABCDEF.txt")).unwrap();
    for root in [moved.root.path().join("none"), verbatim(other.path())] {
        moved.receipt.root = root.into_os_string();
        moved.assert_other();
    }
    moved.receipt.root = real;
    assert!(moved.open().is_ok());
}

#[test]
fn only_its_own_card_goes_with_an_item() {
    // Another file has the name of the card.
    let moved = Moved::file(Some(USER));
    fs::rename(moved.path("I"), moved.root.path().join("away")).unwrap();
    fs::write(moved.path("I"), "another").unwrap();
    assert_eq!(moved.delete(), Ok(Deletion::Whole));
    assert_eq!(fs::read(moved.path("I")).unwrap(), b"another");
    assert!(!moved.path("R").exists());

    // Somebody reads it.
    let moved = Moved::file(Some(USER));
    let reader = File::open(moved.path("I")).unwrap();
    assert_eq!(moved.delete(), Ok(Deletion::Whole));
    assert!(moved.path("I").exists() && !moved.path("R").exists());
    drop(reader);

    // It is gone.
    let moved = Moved::file(Some(USER));
    fs::remove_file(moved.path("I")).unwrap();
    assert_eq!(moved.delete(), Ok(Deletion::Whole));
    assert_eq!(moved.names(), OLDER);
}

#[test]
fn an_item_without_an_id_has_no_receipt() {
    for forgotten in [0, 1] {
        let moved = Moved::file(Some(USER));
        let item = File::open(moved.path("R")).unwrap();
        let bin = Bin {
            volume: BinVolume {
                root: moved.receipt.root.to_str().unwrap().to_string(),
                total: 0,
                per_user: true,
            },
            account: USER.to_string(),
            capacity: 0,
            path: 0,
            place: RealPlace::hold(&item).unwrap(),
        };
        let folders = Folders::hold(open_folder(moved.root.path()), Some(USER));
        let Found::Whole(folders) = folders.unwrap() else {
            panic!("not whole");
        };
        let entered = Entered {
            names: moved.receipt.names.clone(),
            card: File::open(moved.path("I")).unwrap(),
        };
        hooks::forget_ids(forgotten);
        let receipt = bin.receipt(&folders, entered);
        assert_eq!(receipt.is_some(), forgotten == 0);
    }
}

/// The room is told from the folder each time, also of a platform that has already told it.
#[test]
fn the_room_taken_is_that_of_the_folder_of_the_bin() {
    let moved = Moved::file(Some(USER));
    let hold = || Folders::hold(open_folder(moved.root.path()), Some(USER)).unwrap();
    assert_eq!(moved.disk.taken(None), Ok(0));
    for _ in 0..2 {
        assert_eq!(moved.disk.taken(hold().whole()), Ok(8));
    }
    fs::remove_file(moved.path("R")).unwrap();
    assert_eq!(moved.disk.taken(hold().whole()), Ok(4));
}

/// A volume without a Bin, where `make` stands for the Shell: it does what Windows does at the call
/// of this number, and answers. Gives back the result, the number of calls and the waits.
fn completed(
    root: &TempDir,
    user: &str,
    mut make: impl FnMut(u32, &Path) -> bool,
) -> (Result<Folders, NoBin>, u32, Vec<u64>) {
    let path = root.path().to_str().unwrap();
    let outer = root.path().join(folders::NAME);
    let hold = || hold_folders(path, Some(user));
    let mut calls = 0;
    let mut waits = Vec::new();
    let ask = || {
        calls += 1;
        Some(make(calls, &outer))
    };
    let result = complete(hold().unwrap(), ask, hold, |pause| {
        // What is there is held all along.
        assert!(fs::rename(&outer, outer.with_extension("away")).is_err());
        waits.push(pause.as_millis() as u64);
    });
    (result, calls, waits)
}

fn make_as_windows_does(folder: &Path, user: &str) {
    fs::create_dir(folder).unwrap();
    let list = ["BA", "SY", user].map(|who| format!("(A;OICI;FA;;;{who})"));
    set_access(folder, &format!("D:P{}", list.concat()));
}

#[test]
fn windows_is_asked_again_for_the_rest_of_a_bin() {
    let user = current_user().unwrap();
    for (whole_at, calls, waits) in [
        (1, 1, &[][..]),
        (2, 2, &[100]),
        (3, 3, &[100, 300]),
        (4, 4, &[100, 300, 1_000]),
        (5, 4, &[100, 300, 1_000]),
    ] {
        let root = TempDir::new().unwrap();
        let (result, asked, waited) = completed(&root, &user, |call, outer| {
            if call == 1 {
                fs::create_dir(outer).unwrap();
            }
            if call == whole_at {
                make_as_windows_does(&outer.join(&user), &user);
            }
            true
        });
        assert_eq!((asked, &waited[..]), (calls, waits), "whole at {whole_at}");
        let inner = root.path().join(folders::NAME).join(&user);
        assert_eq!(inner.exists(), whole_at < 5, "nobody else makes it");
        match result {
            Ok(_folders) => {
                assert!(whole_at < 5);
                assert!(fs::rename(&inner, root.path().join("away")).is_err());
            }
            Err(why) => assert_eq!((whole_at, why), (5, NoBin::Unknown)),
        }
    }
}

#[test]
fn a_shell_that_does_not_answer_is_not_asked_again() {
    let root = with_folders(USER);
    let path = root.path().to_str().unwrap();
    let hold = || hold_folders(path, Some("S-1-5-21-1-2-3-1002"));
    let shell = Shell::default();
    let soon = Duration::from_millis(50);
    let long = Duration::from_secs(60);
    let (never, waiting) = mpsc::channel::<()>();
    let mut waiting = Some(waiting);
    let asked = Arc::new(AtomicU32::new(0));
    for turn in 0..2 {
        // Reached only where the Shell is about to be asked.
        if turn == 1 {
            hooks::at(Step::BinMissing, || {});
        }
        let (mut waiting, asked) = (waiting.take(), asked.clone());
        let ask = || {
            let (waiting, asked) = (waiting.take(), asked.clone());
            shell.ask(soon, move || {
                asked.fetch_add(1, Ordering::Relaxed);
                waiting.is_some_and(|waiting| waiting.recv().is_ok())
            })
        };
        let result = complete(hold().unwrap(), ask, hold, |_| panic!("no answer"));
        assert_eq!(result.unwrap_err(), NoBin::Unknown);
        // The thread that asks can start after the wait for its answer is over.
        let started = Instant::now();
        while asked.load(Ordering::Relaxed) == 0 {
            assert!(started.elapsed() < long, "the question was never asked");
            thread::yield_now();
        }
        assert_eq!(asked.load(Ordering::Relaxed), 1);
    }
    assert!(hooks::forget(Step::BinMissing), "asked a second time");
    drop(never);

    // An answer, and a thread that ended without one.
    let shell = Shell::default();
    assert_eq!(shell.ask(long, || true), Some(true));
    assert_eq!(shell.ask(long, || panic!("as a fault would")), Some(false));
    assert_eq!(shell.ask(long, || false), Some(false));
}

/// Windows would follow it, and make the rest wherever it leads.
#[test]
fn what_is_there_is_looked_at_again_after_a_pause() {
    let user = current_user().unwrap();
    let root = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    let path = root.path().to_str().unwrap();
    let outer = root.path().join(folders::NAME);
    let mut calls = 0;
    let ask = || {
        calls += 1;
        if calls == 1 {
            fs::create_dir(&outer).unwrap();
        } else {
            make_as_windows_does(&outer.join(&user), &user);
        }
        Some(true)
    };
    let hold = || hold_folders(path, Some(&user));
    let result = complete(hold().unwrap(), ask, hold, |_| {
        turn_into_junction(&outer, elsewhere.path());
    });
    assert_eq!(result.unwrap_err(), NoBin::Unknown);
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    assert_eq!(calls, 1);
}

#[test]
fn windows_is_not_asked_again_for_anything_else() {
    let user = current_user().unwrap();
    // It fails, or makes nothing at all.
    for (half, answer) in [(true, false), (false, false), (false, true)] {
        let root = TempDir::new().unwrap();
        let (result, calls, waits) = completed(&root, &user, |_, outer| {
            if half {
                fs::create_dir(outer).unwrap();
            }
            answer
        });
        assert_eq!(result.unwrap_err(), NoBin::Unknown);
        assert_eq!((calls, waits.len()), (1, 0), "{half} {answer}");
    }
    // What is there counts, not the answer.
    let root = TempDir::new().unwrap();
    let (result, calls, _) = completed(&root, &user, |_, outer| {
        fs::create_dir(outer).unwrap();
        make_as_windows_does(&outer.join(&user), &user);
        false
    });
    assert!(result.is_ok() && calls == 1);

    // Each time all is looked at as the first.
    let elsewhere = TempDir::new().unwrap();
    let others: [&dyn Fn(&Path); 3] = [
        &|inner| fs::create_dir(inner).unwrap(),
        &|inner| fs::write(inner, "").unwrap(),
        &|inner| {
            make_as_windows_does(inner, &user);
            turn_into_junction(inner, elsewhere.path());
        },
    ];
    for (number, other) in others.into_iter().enumerate() {
        let root = TempDir::new().unwrap();
        let (result, calls, waits) = completed(&root, &user, |call, outer| {
            match call {
                1 => fs::create_dir(outer).unwrap(),
                _ => other(&outer.join(&user)),
            }
            true
        });
        assert_eq!(result.unwrap_err(), NoBin::Unknown, "{number}");
        assert_eq!((calls, &waits[..]), (2, &[100][..]), "{number}");
    }
}

#[test]
fn the_actions_get_what_the_disk_says() {
    fn all<P: Platform>(disk: &P, path: &[&[u8]]) -> (Vec<Vec<u8>>, bool) {
        let held = disk.open(path).unwrap();
        let state = disk.state(&held).unwrap();
        let mut names = Vec::new();
        let mut visit = |entry: &Entry<'_>| {
            names.push(entry.name.to_vec());
            ControlFlow::Continue(())
        };
        disk.contents(&held, &mut visit).unwrap();
        let deleted = disk.delete(held, &mut |_| true);
        assert_eq!(deleted, Ok(Deletion::Whole));
        (names, disk.lasting_id(state.file_id))
    }
    let root = TempDir::new().unwrap();
    let item = root.path().join("item");
    fs::create_dir(&item).unwrap();
    fs::write(item.join("a"), "text").unwrap();
    make_old(&item.join("a"));
    let disk = disk(root.path());
    let path = [root.path().as_os_str().as_encoded_bytes(), b"item"];
    let id = disk.state(&disk.open(&path).unwrap()).unwrap().file_id;
    assert_eq!(
        all(&disk, &path),
        (vec![b"a".to_vec()], disk.lasting_id(id))
    );
    assert!(!item.exists());

    let moved = Moved::file(Some(USER));
    let held = Platform::open_recycled(&moved.disk, &moved.receipt).unwrap();
    let _writer = File::open(moved.path("R")).unwrap();
    drop(held);
    fs::write(&item, "text").unwrap();
    let held = disk.open(&path).unwrap();
    let _writer = OpenOptions::new().append(true).open(&item).unwrap();
    let recycled = Platform::recycle(&disk, held).map(drop);
    assert_eq!(recycled, Err(RecycleError::Failed(Failure::InUse)));
}

/// The folder stands in for a volume: nothing is asked of a real one.
#[test]
fn what_is_in_the_bin_of_another_volume_is_not_looked_for() {
    let folder = tempfile::tempdir().unwrap();
    fs::write(folder.path().join("file"), "text").unwrap();
    let mut disk = disk(folder.path());
    let root = open_folder(folder.path());
    let mark = Mark::of(&root, &volume_facts(&root).unwrap()).unwrap();
    let file = Same::of(&fs::File::open(folder.path().join("file")).unwrap()).unwrap();
    let receipt = Receipt {
        root: folder.path().into(),
        mark,
        user: Some(USER.to_owned()),
        names: Names::new("file".as_ref()),
        content: file,
        card: file,
    };
    let refusal = |disk: &WinPlatform| match disk.open_recycled(&receipt) {
        Err(Failure::Other(why)) => why,
        other => panic!("{other:?}"),
    };
    assert!(refusal(&disk).contains("cannot be reached"));
    disk.mark.volume += 1;
    assert_eq!(refusal(&disk), "it is in the Bin of another volume");
}
