//! Where an item is, as people know it: what its card will say, and where Windows will put it back.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use gigasift_actions::Kind;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, VOLUME_NAME_DOS,
};

use super::volume_of;
use crate::act::hooks::{self, Step};
use crate::act::item::{FOLDER_ACCESS, Grip, Same, ask, path_of};
use crate::relative::SHARE_FOLDER;
use crate::volume::volume_name;

/// A path with a letter, and all its folders held.
#[derive(Debug)]
pub(super) struct RealPlace {
    /// Without `\\?\` in front.
    pub(super) path: Vec<u16>,
    /// On every volume it goes through. None can be renamed or removed while this exists.
    _around: Vec<File>,
}

impl RealPlace {
    /// `None` where no path leads to the item, or none that stays for as long as it takes.
    ///
    /// The path is asked for again once its folders are held, as the volume can have got its
    /// letter back meanwhile, and then opened: when a folder around a mounted volume was
    /// exchanged for another one, Windows goes on telling the old path for a while.
    pub(super) fn hold(item: &File) -> Option<Self> {
        (0..3).find_map(|_| Self::try_hold(item))
    }

    fn try_hold(item: &File) -> Option<Self> {
        let told = path_of(item, VOLUME_NAME_DOS).ok();
        // Windows can fail to tell a path, or tell one with no letter, for a moment.
        let Some((full, path)) = told.and_then(|full| {
            let path = with_letter(&full)?.to_vec();
            Some((full, path))
        }) else {
            hooks::refused_place(None);
            return None;
        };
        hooks::reached(Step::PathTold);
        let opened = OsString::from_wide(&full);
        let around = hold_around(opened.as_ref()).filter(|_| {
            let again = path_of(item, VOLUME_NAME_DOS);
            again.is_ok_and(|again| again == full) && leads_to(opened.as_ref(), item)
        });
        if around.is_none() {
            hooks::refused_place(Some(&full));
        }
        Some(Self {
            path,
            _around: around?,
        })
    }
}

/// What follows `\\?\` in a path that starts with a letter: others are of a share, or of a volume
/// mounted nowhere.
fn with_letter(full: &[u16]) -> Option<&[u16]> {
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    let path = full.strip_prefix(&prefix[..])?;
    let letter = path.first().and_then(|&unit| u8::try_from(unit).ok())?;
    let after = b":\\".map(u16::from);
    (letter.is_ascii_alphabetic() && path.get(1..3) == Some(&after[..])).then_some(path)
}

/// Every folder above the item, up to the root of the letter: each a real one or where a volume
/// is mounted.
fn hold_around(item: &Path) -> Option<Vec<File>> {
    let folders = item.ancestors().skip(1);
    folders
        .map(|path| {
            let folder = open(path, FOLDER_ACCESS, SHARE_FOLDER)?;
            match ask(&folder).ok()?.kind {
                Kind::Directory => Some(folder),
                Kind::Link if is_mount(path) => {
                    drop(folder);
                    // While others may write to it, the volume can still be unmounted.
                    let folder = open(path, FOLDER_ACCESS, FILE_SHARE_READ)?;
                    let still = ask(&folder).ok()?.kind == Kind::Link && is_mount(path);
                    still.then_some(folder)
                }
                _ => None,
            }
        })
        .collect()
}

/// Whether a volume is mounted in this folder: to the disk it is a link like a junction.
fn is_mount(folder: &Path) -> bool {
    let mut root = folder.as_os_str().to_os_string();
    root.push(r"\");
    volume_name(root).is_ok()
}

/// Whether what is at this path now is the item. The volume is compared too: exFAT gives the same
/// place to files of two volumes, and a copy of a disk has the same serial number.
fn leads_to(path: &Path, item: &File) -> bool {
    let told = |file: &File| Some((volume_of(file)?, Same::of(file).ok()?));
    let found = open(path, Grip::ASKING.access, Grip::ASKING.share);
    let found = found.and_then(|found| told(&found));
    found.is_some() && found == told(item)
}

/// Opens what is at the path itself, a link included.
fn open(path: &Path, access: u32, share: u32) -> Option<File> {
    debug_assert!(path.as_os_str().encode_wide().next() == Some(u16::from(b'\\')));
    OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(path)
        .ok()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::rc::Rc;

    use super::super::folders::tests::TempDir;
    use super::*;
    use crate::junction::junction;
    use crate::setup::verbatim;

    fn ask_only(path: &Path) -> File {
        open(path, Grip::ASKING.access, Grip::ASKING.share).unwrap()
    }

    fn text(place: &RealPlace) -> String {
        String::from_utf16(&place.path).unwrap()
    }

    /// `outer\inner\item`, and the path of `outer` as Windows takes it.
    fn nested() -> (TempDir, std::path::PathBuf) {
        let root = TempDir::new().unwrap();
        let outer = verbatim(root.path()).join("outer");
        fs::create_dir_all(outer.join("inner")).unwrap();
        fs::write(outer.join(r"inner\item"), "text").unwrap();
        (root, outer)
    }

    #[test]
    fn the_place_of_an_item_is_told_and_held() {
        let (_root, outer) = nested();
        let path = outer.join(r"inner\item");
        let place = RealPlace::hold(&ask_only(&path)).unwrap();
        assert_eq!(format!(r"\\?\{}", text(&place)), path.to_str().unwrap());
        // The item, and every folder up to the root of the letter.
        assert_eq!(place._around.len(), path.ancestors().count() - 1);
        for folder in [&outer, &outer.join("inner")] {
            assert!(fs::rename(folder, folder.with_extension("away")).is_err());
        }
        fs::write(outer.join(r"inner\new"), "still possible").unwrap();
        drop(place);
        fs::rename(&outer, outer.with_extension("away")).unwrap();
    }

    /// The place is that of the disk, however the item was reached.
    #[test]
    fn the_place_goes_through_no_link() {
        let (_root, outer) = nested();
        let link = outer.with_extension("link");
        let plain = |path: &Path| path.to_str().unwrap()[4..].to_string();
        junction(plain(&link).as_ref(), plain(&outer).as_ref());
        let item = ask_only(&link.join(r"INNER\item"));
        let place = RealPlace::hold(&item).unwrap();
        assert_eq!(text(&place), plain(&outer.join(r"inner\item")));
        // The link itself is an item too.
        let place = RealPlace::hold(&ask_only(&link)).unwrap();
        assert_eq!(text(&place), plain(&link));
        // A junction is no mounted volume.
        assert!(!is_mount(&link));
        assert!(hold_around(&link.join("inner")).is_none());
    }

    #[test]
    fn a_place_that_changes_meanwhile_is_asked_for_again() {
        let (_root, outer) = nested();
        let path = outer.join(r"inner\item");
        let away = outer.join("away");
        let item = ask_only(&path);
        let to = away.clone();
        hooks::at(Step::PathTold, move || fs::rename(path, to).unwrap());
        for _ in 0..2 {
            hooks::at(Step::PlaceRefused, || {});
        }
        let place = RealPlace::hold(&item).unwrap();
        assert_eq!(format!(r"\\?\{}", text(&place)), away.to_str().unwrap());
        // Once, and not the second time.
        hooks::reached(Step::PlaceRefused);
        assert!(!hooks::forget(Step::PlaceRefused));
    }

    #[test]
    fn a_place_that_never_stays_is_not_told() {
        let (_root, outer) = nested();
        let path = outer.join(r"inner\item");
        let away = outer.join("away");
        let item = ask_only(&path);
        let times = Rc::new(Cell::new(0));
        for turn in 0..4 {
            let (mut from, mut to) = (path.clone(), away.clone());
            if turn % 2 == 1 {
                std::mem::swap(&mut from, &mut to);
            }
            let times = times.clone();
            hooks::at(Step::PathTold, move || {
                fs::rename(from, to).unwrap();
                times.set(times.get() + 1);
            });
        }
        for _ in 0..3 {
            hooks::at(Step::PlaceRefused, || {});
        }
        _ = hooks::refused_places();
        assert!(RealPlace::hold(&item).is_none());
        assert_eq!(times.get(), 3);
        // Each try tells which path it did not go by.
        let told: Vec<_> = [&path, &away, &path].map(|told| Some(told.into())).into();
        assert_eq!(hooks::refused_places(), told);
        assert!(hooks::forget(Step::PathTold));
        assert!(!hooks::forget(Step::PlaceRefused));
        assert!(RealPlace::hold(&item).is_some());
    }

    #[test]
    fn another_item_at_the_path_is_noticed() {
        let (_root, outer) = nested();
        let path = outer.join(r"inner\item");
        let item = ask_only(&path);
        assert!(leads_to(&path, &item));
        fs::rename(&path, outer.join("away")).unwrap();
        assert!(!leads_to(&path, &item));
        fs::write(&path, "text").unwrap();
        assert!(!leads_to(&path, &item));
        assert!(leads_to(&outer.join("away"), &item));
    }

    #[test]
    fn only_a_path_with_a_letter_is_one_that_people_know() {
        let known = |full: &str| {
            let full: Vec<u16> = full.encode_utf16().collect();
            with_letter(&full).map(|path| String::from_utf16(path).unwrap())
        };
        assert_eq!(known(r"\\?\C:\a\b"), Some(r"C:\a\b".to_string()));
        for full in [
            r"\\?\UNC\server\share\a",
            r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\a",
            r"C:\a",
            r"\\?\C:",
            r"\\?\é:\a",
            r"\\?\",
            "",
        ] {
            assert_eq!(known(full), None, "{full}");
        }
    }
}
