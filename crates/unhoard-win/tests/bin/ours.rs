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
    Change, Held, Receipt, Step, WinPlatform, at, forget, misreport, mute_shell, refuse,
    use_the_bin,
};
use unhoard_win::walk::WalkScanner;
use windows_sys::Win32::Foundation::ERROR_GEN_FAILURE;
use windows_sys::Win32::Security::{ImpersonateSelf, RevertToSelf, SecurityImpersonation};

use super::*;
use crate::setup::make_old;

#[path = "ours/made.rs"]
mod made;
#[path = "ours/meanwhile.rs"]
mod meanwhile;
#[path = "ours/mounted.rs"]
mod mounted;
#[path = "ours/moved.rs"]
mod moved;
#[path = "ours/refused.rs"]
mod refused;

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

fn turn_off(what: &str) {
    match what {
        "policy" => set(HKEY_CURRENT_USER, POLICIES, "NoRecycleFiles", 1),
        "off" => set_volume("NukeOnDelete", 1),
        _ => set_volume("MaxCapacity", 0),
    }
}

/// In the first half second after a volume was mounted in a folder and lost its letter, Windows
/// often says that it made the Bin and has made only its outer folder: it took up to 433 ms until
/// all was there. From 2 s after mounting the first call made all of it, 90 times of 90, though
/// later it was seen to take more than three calls on a slow machine.
fn until_mounted_for_a_while() {
    thread::sleep(Duration::from_secs(2));
}

/// Until Windows tells of an item the path by which the test knows it, and how many ms that took.
/// When a folder around a mounted volume gets another name, it can go on telling the old one for
/// more than two minutes, and until then the item is refused.
fn until_windows_tells(item: &Path) -> u128 {
    let told = windows_tells(item, Duration::from_secs(120));
    told.unwrap_or_else(|other| panic!("{other:?}"))
}

/// The same, or the path that Windows still tells after `limit`.
fn windows_tells(item: &Path, limit: Duration) -> Result<u128, PathBuf> {
    let mut known = OsString::from(r"\\?\");
    known.push(item);
    let start = Instant::now();
    loop {
        let told = fs::canonicalize(item).unwrap();
        let took = start.elapsed();
        if told.as_os_str() == known {
            return Ok(took.as_millis());
        }
        if took > limit {
            return Err(told);
        }
        thread::sleep(Duration::from_millis(100));
    }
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
