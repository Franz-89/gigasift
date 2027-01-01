//! Putting an item in the Bin: first its card, then the item itself, both by handle into the held
//! folder of the Bin.
//!
//! A card without its content does no harm, while a content without its card is shown to nobody. So
//! the card is there before the item, and is taken back only if the item is known to be elsewhere.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Seek, Write};
use std::ptr;

use gigasift_actions::{Failure, Kind};
use windows_sys::Wdk::Storage::FileSystem::{FILE_CREATE, FILE_NON_DIRECTORY_FILE};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_NORMAL, FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FileBasicInfo, FileDispositionInfo,
    FileDispositionInfoEx, VOLUME_NAME_DOS, VOLUME_NAME_GUID,
};

use super::card::Names;
use super::folders::{is_free, is_taken};
use crate::act::delete::set;
use crate::act::hooks::{self, Change, Step};
use crate::act::item::{ask, descend, failure, path_of, place_of, refused};
use crate::relative::{open_or_make, rename_into};

/// How many names are tried. That a random one is taken is already strange.
const TRIES: u32 = 10;

/// What was put in the Bin.
#[derive(Debug)]
pub(super) struct Entered {
    pub(super) names: Names,
    /// Nobody else can write to it or remove it while this is open.
    pub(super) card: File,
}

/// Moves the item, held with the right to delete, into `folder`. `card` is what is written of
/// it, and `names` gives other names each time. If this fails the item is where it was, unless the
/// answer says that this is not known.
pub(super) fn enter(
    item: &File,
    folder: &File,
    card: &[u8],
    mut names: impl FnMut() -> Names,
) -> Result<Entered, Failure> {
    let before = place_of(item).map_err(|error| refused(&error.to_string()))?;
    let mut last = refused("no name was free in the Bin");
    for _ in 0..TRIES {
        let names = names();
        // A card would tell of a content that is not ours.
        match is_taken(folder, &names.content) {
            Ok(false) => {}
            Ok(true) => continue,
            // This name may be on its way out, and another one free.
            Err(error) if is_denied(&error) => {
                last = no_card(&error);
                continue;
            }
            Err(error) => return Err(no_card(&error)),
        }
        let file = match make_card(folder, &names.card) {
            Ok(file) => file,
            Err(error) => match is_taken(folder, &names.card) {
                Ok(true) => continue,
                Err(why) if is_denied(&why) => {
                    last = no_card(&error);
                    continue;
                }
                _ => return Err(no_card(&error)),
            },
        };
        let mut pending = Pending {
            file: Some(file),
            name: &names.card,
            length: card.len(),
            folder,
            item,
            before: &before,
            tried: false,
        };
        hooks::reached(Step::CardMade);
        let written = hooks::asked(Change::Write, || {
            let file = pending.file();
            file.write_all(card)?;
            file.sync_all()
        });
        if let Err(error) = written {
            take_back(pending.keep(), folder, &names.card, card.len())?;
            return Err(no_card(&error));
        }
        hooks::reached(Step::CardWritten);
        pending.tried = true;
        let moved = hooks::asked(Change::Move, || rename_into(item, folder, &names.content));
        let file = pending.keep();
        let Err(why) = moved else {
            return Ok(Entered { names, card: file });
        };

        // The disk did nothing then, and the card tells of the content of somebody else: it goes
        // before anything is asked, which could take long.
        if why.kind() == io::ErrorKind::AlreadyExists {
            take_back(file, folder, &names.card, card.len())?;
            last = failure(why);
            continue;
        }
        // A driver on the way can report an error for what the disk has done, and without its card
        // the item would be lost in the Bin.
        hooks::reached(Step::MoveRefused);
        let now = place_of(item).ok();
        if now.as_ref() != Some(&before) {
            let there = place_of(folder).ok().map(|mut place| {
                descend(&mut place, &names.content);
                place
            });
            if now.is_some() && now == there {
                return Ok(Entered { names, card: file });
            }
            return Err(refused(&format!(
                "it is not known where the item is now, maybe in the Bin as {}",
                shown(folder, &names.content)
            )));
        }

        let why = move_failure(item, why);
        let taken = !is_free(folder, &names.content);
        take_back(file, folder, &names.card, card.len())?;
        if !taken {
            return Err(why);
        }
        last = why;
    }
    Err(last)
}

/// The card of an item that is not in the Bin yet. If the thread ends before that, by a fault,
/// nobody else would take it back.
struct Pending<'a> {
    /// `None` once somebody else sees to it.
    file: Option<File>,
    name: &'a OsStr,
    length: usize,
    folder: &'a File,
    item: &'a File,
    /// Where the item was.
    before: &'a [u16],
    /// Whether the item was asked to move.
    tried: bool,
}

impl Pending<'_> {
    fn file(&mut self) -> &mut File {
        self.file.as_mut().unwrap_or_else(|| unreachable!("kept"))
    }

    fn keep(mut self) -> File {
        self.file.take().unwrap_or_else(|| unreachable!("kept"))
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let Some(file) = self.file.take() else {
            return;
        };
        // An item that did move would be lost without its card.
        if !self.tried || place_of(self.item).is_ok_and(|place| place == self.before) {
            _ = take_back(file, self.folder, self.name, self.length);
        }
    }
}

/// A new file, which nobody else can write to or remove while it is open. As long as it is there the
/// folder cannot become a link, and if it is one already this fails.
fn make_card(folder: &File, name: &OsStr) -> io::Result<File> {
    let access = FILE_WRITE_DATA | DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES;
    // SAFETY: there is no descriptor.
    unsafe {
        open_or_make(
            folder,
            name,
            access,
            FILE_SHARE_READ,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
            ptr::null(),
        )
    }
}

fn is_denied(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
}

fn no_card(error: &io::Error) -> Failure {
    refused(&format!("the Bin takes no record of the item: {error}"))
}

fn move_failure(item: &File, error: io::Error) -> Failure {
    match failure(error) {
        // The rights came with the handles, so this is something open in the folder.
        Failure::Denied if ask(item).is_ok_and(|told| told.kind == Kind::Directory) => {
            Failure::InUse
        }
        // The item is held: whatever is missing, it is not that.
        Failure::Missing => refused("the Bin is no longer there"),
        other => other,
    }
}

/// Removes the card of an item that was not moved. Another content may have come under its name,
/// so first it is made to tell nothing: Windows does not see a card of zeros.
fn take_back(mut card: File, folder: &File, name: &OsStr, length: usize) -> Result<(), Failure> {
    let blank = hooks::asked(Change::Blank, || {
        card.rewind()?;
        card.write_all(&vec![0; length])?;
        card.sync_all()
    });
    let removed = remove(&card);
    drop(card);
    match removed {
        Err(error) if !is_free(folder, name) => Err(refused(&format!(
            "the item was not moved, but a record of it stays in the Bin, {}: {} ({error})",
            if blank.is_ok() { "empty" } else { "not empty" },
            shown(folder, name)
        ))),
        _ => Ok(()),
    }
}

/// Marks a card for deletion, though others may have made it read-only: sharing does not keep them
/// from it.
fn remove(card: &File) -> io::Result<()> {
    let flags = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    // SAFETY: the information class takes this type.
    let with_flags = || unsafe { set(card, FileDispositionInfoEx, &flags) };
    if hooks::knows_flags() && hooks::asked(Change::Mark, with_flags).is_ok() {
        return Ok(());
    }
    let plain = FILE_BASIC_INFO {
        // Zero, as for the dates, stands for no change.
        FileAttributes: FILE_ATTRIBUTE_NORMAL,
        ..Default::default()
    };
    // Whether it had to be lifted, the next call tells.
    // SAFETY: the information class takes this type.
    _ = unsafe { set(card, FileBasicInfo, &plain) };
    let delete = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the information class takes this type.
    hooks::asked(Change::Mark, || unsafe {
        set(card, FileDispositionInfo, &delete)
    })
}

/// The path of an entry, for people.
fn shown(folder: &File, name: &OsStr) -> String {
    let named = [VOLUME_NAME_DOS, VOLUME_NAME_GUID].map(|form| path_of(folder, form));
    let mut path = named.into_iter().find_map(Result::ok).unwrap_or_default();
    descend(&mut path, name);
    let path = String::from_utf16_lossy(&path);
    match path.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("Volume") => rest.to_string(),
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::fs::OpenOptions;
    use std::os::windows::fs::MetadataExt;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_DISK_FULL, ERROR_GEN_FAILURE};

    use super::super::card::tests::card;
    use super::super::folders::tests::{TempDir, open_folder};
    use super::*;
    use crate::act::item::{Grip, regrip};
    use crate::junction::junction;
    use crate::junction::turn_into_junction;

    /// `item.txt`, and `bin`, a folder that stands for the one of the Bin.
    struct Place {
        /// Before the folder around it, which is removed only once this is closed.
        bin: File,
        root: TempDir,
    }

    impl Place {
        fn new() -> Self {
            let root = TempDir::new().unwrap();
            fs::create_dir(root.path().join("bin")).unwrap();
            fs::write(root.path().join("item.txt"), "text").unwrap();
            let bin = open_folder(&root.path().join("bin"));
            Self { bin, root }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.root.path().join(name)
        }

        fn enter(&self, name: &str) -> Result<Entered, Failure> {
            self.enter_as(name, || Names::new(name.as_ref()))
        }

        fn enter_as(&self, name: &str, names: impl FnMut() -> Names) -> Result<Entered, Failure> {
            let asking = open_item(&self.path(name));
            let item = regrip(&asking, Grip::ALONE).unwrap();
            drop(asking);
            enter(&item, &self.bin, &bytes(), names)
        }

        /// What is in the folder of the Bin.
        fn names(&self) -> Vec<String> {
            names(&self.path("bin"))
        }

        #[track_caller]
        fn assert_untouched(&self) {
            assert_eq!(fs::read(self.path("item.txt")).unwrap(), b"text");
            assert_eq!(self.names(), [""; 0]);
        }
    }

    fn bytes() -> Vec<u8> {
        card(r"C:\item.txt", 4).to_bytes().unwrap()
    }

    fn open_item(path: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        OpenOptions::new()
            .access_mode(Grip::ASKING.access)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .unwrap()
    }

    fn names(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<String> = names.collect();
        names.sort();
        names
    }

    /// The rest of the name of the only card there.
    fn only_card(bin: &Path) -> String {
        let names = names(bin);
        let mut cards = names.iter().filter_map(|name| name.strip_prefix("$I"));
        let rest = cards.next().unwrap().to_string();
        assert_eq!(cards.next(), None);
        rest
    }

    #[test]
    fn an_item_goes_to_the_bin_with_its_card() {
        let place = Place::new();
        fs::create_dir_all(place.path(r"folder.d\inner")).unwrap();
        fs::write(place.path(r"folder.d\inner\a"), "text").unwrap();
        junction(&place.path("link"), &place.path("folder.d"));
        for (name, extension) in [("item.txt", ".txt"), ("link", ""), ("folder.d", ".d")] {
            let Entered { names, card } = place.enter(name).unwrap();
            let [info, content] = [&names.card, &names.content].map(|name| {
                let name = name.to_str().unwrap();
                assert!(name.len() == 8 + extension.len() && name.ends_with(extension));
                place.path("bin").join(name)
            });
            assert_eq!(fs::read(&info).unwrap(), bytes());
            assert!(fs::remove_file(&info).is_err(), "held");
            drop(card);
            assert!(fs::symlink_metadata(&content).is_ok());
            assert!(fs::symlink_metadata(place.path(name)).is_err());
            match name {
                "item.txt" => assert_eq!(fs::read(&content).unwrap(), b"text"),
                "folder.d" => assert_eq!(fs::read(content.join(r"inner\a")).unwrap(), b"text"),
                _ => assert!(place.path(r"folder.d\inner\a").exists()),
            }
        }
        assert_eq!(place.names().len(), 6);
    }

    #[test]
    fn nothing_goes_through_a_folder_that_became_a_link() {
        let place = Place::new();
        fs::create_dir(place.path("elsewhere")).unwrap();
        turn_into_junction(&place.path("bin"), &place.path("elsewhere"));
        let refused = place.enter("item.txt").unwrap_err();
        // Why, and not only that no name did.
        assert!(matches!(&refused, Failure::Other(why) if !why.contains("no name")));
        assert_eq!(names(&place.path("elsewhere")), [""; 0]);
        assert_eq!(fs::read(place.path("item.txt")).unwrap(), b"text");
    }

    /// Another content comes under the name while the card is already there.
    #[test]
    fn a_name_that_is_taken_is_left_to_whoever_has_it() {
        for old in [false, true] {
            let _old = old.then(hooks::old_disk);
            let place = Place::new();
            let bin = place.path("bin");
            hooks::at(Step::CardWritten, move || {
                let rest = only_card(&bin);
                fs::write(bin.join(format!("$R{rest}")), "another").unwrap();
                // Which no way of sharing keeps anyone from.
                let info = bin.join(format!("$I{rest}"));
                let mut rights = fs::metadata(&info).unwrap().permissions();
                rights.set_readonly(true);
                fs::set_permissions(info, rights).unwrap();
            });
            let Entered { names, .. } = place.enter("item.txt").unwrap();
            let all = place.names();
            // The card of the other name is gone.
            assert_eq!(all.len(), 3, "{all:?}");
            let bin = place.path("bin");
            assert_eq!(fs::read(bin.join(&names.content)).unwrap(), b"text");
            assert_eq!(fs::read(bin.join(&names.card)).unwrap(), bytes());
            let other = all
                .iter()
                .find(|name| names.card != name.as_str() && names.content != name.as_str());
            assert_eq!(fs::read(bin.join(other.unwrap())).unwrap(), b"another");
        }
    }

    #[test]
    fn a_move_that_fails_takes_the_card_back() {
        for old in [false, true] {
            let _old = old.then(hooks::old_disk);
            let place = Place::new();
            let refused = hooks::refuse(Change::Move, 1);
            let bin = place.path("bin");
            hooks::at(Step::CardWritten, move || {
                let info = bin.join(format!("$I{}", only_card(&bin)));
                assert_eq!(fs::read(info).unwrap(), bytes());
            });
            let error = place.enter("item.txt").unwrap_err();
            assert!(matches!(error, Failure::Other(_)), "{error:?}");
            drop(refused);
            assert!(!hooks::forget(Step::CardWritten));
            place.assert_untouched();
        }
    }

    /// Nothing was asked to move, so nothing is said about where the item is, nor tried again.
    #[test]
    fn a_card_that_cannot_be_written_ends_it() {
        let place = Place::new();
        let folder = place.path("bin");
        let _refused = hooks::refuse_with(Change::Write, 1, ERROR_DISK_FULL);
        let item = place.path("item.txt");
        let away = place.path("away.txt");
        // Another content comes under the name, and somebody hides where the item is.
        hooks::at(Step::CardMade, move || {
            fs::write(folder.join("$RAAAAAA.txt"), "another").unwrap();
            assert!(fs::rename(item, away).is_err());
        });
        hooks::at(Step::CardWritten, || panic!("it was not"));
        let mut given = names_of(["AAAAAA", "BBBBBB"]);
        let error = place.enter_as("item.txt", || given.next().unwrap());
        assert!(hooks::forget(Step::CardWritten));
        let Failure::Other(why) = error.unwrap_err() else {
            panic!("not told");
        };
        assert!(why.contains("no record of the item"), "{why}");
        assert_eq!(given.count(), 1, "tried again");
        assert_eq!(place.names(), ["$RAAAAAA.txt"]);
        assert_eq!(fs::read(place.path("item.txt")).unwrap(), b"text");
    }

    #[test]
    fn a_thread_that_ends_on_the_way_leaves_no_card() {
        for step in [Step::CardMade, Step::CardWritten] {
            let place = Place::new();
            hooks::at(step, || panic!("as a fault would"));
            let ended = catch_unwind(AssertUnwindSafe(|| place.enter("item.txt").map(drop)));
            assert!(ended.is_err());
            place.assert_untouched();
        }
    }

    /// It says nothing of the Bin, as nothing was asked to go there. Here the item is elsewhere, as
    /// if it could not tell where it is.
    #[test]
    fn a_card_is_taken_back_wherever_the_item_is_if_it_was_not_moved() {
        for step in [Step::CardMade, Step::CardWritten] {
            let place = Place::new();
            let asking = open_item(&place.path("item.txt"));
            let item = regrip(&asking, Grip::ALONE).unwrap();
            drop(asking);
            let same = item.try_clone().unwrap();
            let root = open_folder(place.root.path());
            hooks::at(step, move || {
                rename_into(&same, &root, "away.txt".as_ref()).unwrap();
                panic!("as a fault would");
            });
            let ended = catch_unwind(AssertUnwindSafe(|| {
                let names = || Names::new("item.txt".as_ref());
                enter(&item, &place.bin, &bytes(), names).map(drop)
            }));
            // What it holds would outlive the folder.
            assert!(!hooks::forget(step));
            assert!(ended.is_err());
            assert_eq!(place.names(), [""; 0]);
            drop(item);
            assert_eq!(fs::read(place.path("away.txt")).unwrap(), b"text");
        }
    }

    /// The item is elsewhere, as if it could not tell where it is.
    #[test]
    fn a_name_that_was_taken_at_the_move_says_that_there_was_none() {
        let place = Place::new();
        let asking = open_item(&place.path("item.txt"));
        let item = regrip(&asking, Grip::ALONE).unwrap();
        drop(asking);
        let same = item.try_clone().unwrap();
        let root = open_folder(place.root.path());
        let other = place.path("bin").join("$RAAAAAA.txt");
        hooks::at(Step::CardWritten, move || {
            rename_into(&same, &root, "away.txt".as_ref()).unwrap();
            fs::write(other, "another").unwrap();
        });
        hooks::at(Step::MoveRefused, || panic!("the item was asked"));
        let mut given = names_of(["AAAAAA", "BBBBBB"]);
        let entered = enter(&item, &place.bin, &bytes(), || given.next().unwrap());
        // What it holds would outlive the folder.
        assert!(!hooks::forget(Step::CardWritten));
        assert!(hooks::forget(Step::MoveRefused));
        assert_eq!(entered.unwrap().names.content, "$RBBBBBB.txt");
        let expected = ["$IBBBBBB.txt", "$RAAAAAA.txt", "$RBBBBBB.txt"];
        assert_eq!(place.names(), expected);
    }

    /// What is marked for deletion and still open tells nothing but an error.
    #[test]
    fn an_error_for_every_name_is_told() {
        let denied = io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32);
        for (name, marked, expected) in [
            ("$RAAAAAA.txt", true, denied.to_string()),
            ("$IAAAAAA.txt", true, denied.to_string()),
            (
                "$RAAAAAA.txt",
                false,
                "no name was free in the Bin".to_string(),
            ),
            (
                "$IAAAAAA.txt",
                false,
                "no name was free in the Bin".to_string(),
            ),
        ] {
            let place = Place::new();
            let other = place.path("bin").join(name);
            fs::write(&other, "another").unwrap();
            let open = marked.then(|| {
                let open = Grip {
                    access: Grip::ALONE.access,
                    share: Grip::ASKING.share,
                };
                let open = regrip(&open_item(&other), open).unwrap();
                let delete = FILE_DISPOSITION_INFO { DeleteFile: 1 };
                // SAFETY: the information class takes this type.
                unsafe { set(&open, FileDispositionInfo, &delete) }.unwrap();
                open
            });
            let always = || names_of(["AAAAAA"]).next().unwrap();
            let Failure::Other(why) = place.enter_as("item.txt", always).unwrap_err() else {
                panic!("not told");
            };
            assert!(why.contains(&expected), "{name} {marked}: {why}");
            drop(open);
            assert_eq!(place.names().len(), usize::from(!marked));
            assert_eq!(fs::read(place.path("item.txt")).unwrap(), b"text");
        }
    }

    #[test]
    fn who_does_not_let_an_item_move_is_told() {
        let place = Place::new();
        fs::create_dir(place.path("folder")).unwrap();
        for (item, expected) in [("item.txt", Failure::Denied), ("folder", Failure::InUse)] {
            let _refused = hooks::refuse_with(Change::Move, 1, ERROR_ACCESS_DENIED);
            assert_eq!(place.enter(item).unwrap_err(), expected);
            assert_eq!(place.names(), [""; 0]);
        }
    }

    #[test]
    fn a_folder_with_something_open_in_it_stays_whole() {
        let place = Place::new();
        fs::create_dir(place.path("folder")).unwrap();
        fs::write(place.path(r"folder\a"), "text").unwrap();
        let open = File::open(place.path(r"folder\a")).unwrap();
        assert_eq!(place.enter("folder").unwrap_err(), Failure::InUse);
        assert_eq!(fs::read(place.path(r"folder\a")).unwrap(), b"text");
        place.assert_untouched();
        drop(open);
        assert!(place.enter("folder").is_ok());
    }

    /// A driver on the way can report an error for what the disk has done.
    #[test]
    fn an_item_that_moved_all_the_same_keeps_its_card() {
        let place = Place::new();
        let _refused = hooks::misreport(Change::Move, 1, ERROR_GEN_FAILURE);
        let mut given = names_of(["AAAAAA", "BBBBBB"]);
        let first = given.clone().next().unwrap();
        let entered = place.enter_as("item.txt", || given.next().unwrap());
        let names = entered.unwrap().names;
        // Not only the second time.
        assert_eq!(names, first);
        let bin = place.path("bin");
        assert_eq!(fs::read(bin.join(&names.content)).unwrap(), b"text");
        assert_eq!(fs::read(bin.join(&names.card)).unwrap(), bytes());
        assert!(!place.path("item.txt").exists());
    }

    #[test]
    fn a_card_that_stays_is_blank_and_told() {
        for (blank, word) in [(true, "empty"), (false, "not empty")] {
            let place = Place::new();
            let _moved = hooks::refuse(Change::Move, 1);
            let _marked = hooks::refuse(Change::Mark, 2);
            let _blanked = (!blank).then(|| hooks::refuse(Change::Blank, 1));
            let Failure::Other(why) = place.enter("item.txt").unwrap_err() else {
                panic!("not told");
            };
            let [name] = &place.names()[..] else {
                panic!("{:?}", place.names());
            };
            assert!(why.contains(name) && why.contains(word), "{why}");
            assert_eq!(why.contains("not empty"), !blank, "{why}");
            let info = place.path("bin").join(name);
            let all_zero = fs::read(&info).unwrap().iter().all(|&byte| byte == 0);
            assert_eq!(all_zero, blank);
            assert_eq!(
                fs::metadata(info).unwrap().file_size(),
                bytes().len() as u64
            );
            assert_eq!(fs::read(place.path("item.txt")).unwrap(), b"text");
        }
    }

    fn names_of<const N: usize>(rests: [&str; N]) -> impl Iterator<Item = Names> + Clone {
        let names = rests.map(|rest| Names {
            card: format!("$I{rest}.txt").into(),
            content: format!("$R{rest}.txt").into(),
        });
        names.into_iter()
    }

    /// Neither gets a card for a moment, nor loses its own.
    #[test]
    fn a_name_that_was_taken_before_is_left_alone() {
        let place = Place::new();
        let bin = place.path("bin");
        fs::write(bin.join("$RAAAAAA.TXT"), "another").unwrap();
        fs::write(bin.join("$IBBBBBB.TXT"), "a card").unwrap();
        let folder = bin.clone();
        hooks::at(Step::CardWritten, move || {
            let expected = ["$IBBBBBB.TXT", "$ICCCCCC.txt", "$RAAAAAA.TXT"];
            assert_eq!(names(&folder), expected);
        });
        let mut given = names_of(["AAAAAA", "BBBBBB", "CCCCCC"]);
        let entered = place.enter_as("item.txt", || given.next().unwrap());
        assert_eq!(entered.unwrap().names.content, "$RCCCCCC.txt");
        assert_eq!(fs::read(bin.join("$RAAAAAA.TXT")).unwrap(), b"another");
        assert_eq!(fs::read(bin.join("$IBBBBBB.TXT")).unwrap(), b"a card");

        // Always, and it does not go on for ever.
        fs::write(place.path("item.txt"), "text").unwrap();
        let taken = || names_of(["AAAAAA"]).next().unwrap();
        let refused = place.enter_as("item.txt", taken).unwrap_err();
        assert!(matches!(refused, Failure::Other(_)));
        assert_eq!(fs::read(place.path("item.txt")).unwrap(), b"text");
        assert_eq!(place.names().len(), 4);
    }

    #[test]
    fn a_name_is_taken_in_whatever_case() {
        let place = Place::new();
        for name in ["$RABCDEF.TXT", "$RHHHHHH.\u{c9}"] {
            fs::write(place.path("bin").join(name), "another").unwrap();
        }
        assert!(!is_free(&place.bin, "$RABCDEF.txt".as_ref()));
        assert!(!is_free(&place.bin, "$rhhhhhh.\u{e9}".as_ref()));
        assert!(is_free(&place.bin, "$RABCDEG.txt".as_ref()));
    }
}
