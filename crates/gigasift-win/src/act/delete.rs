//! Deleting for good, one opened entry at a time.
//!
//! Every entry is opened by its name in the folder already open, and what is asked, shown to the
//! caller and deleted is that one handle. While it is open nobody else can write to the entry,
//! rename it or delete it. Where such a handle cannot be had, another one only asks what the
//! entry is, and the entry stays.
//!
//! What a program uses is never touched, however that program lets others treat its file. Windows
//! would allow more: with flags the name of a file goes at once, while those that have it open
//! keep reading what no longer has a name. But sharing deletion is what many programs do without
//! a thought, and one that reads a file to save it again, or opens it once more by name, then
//! loses it. So a file is only marked for deletion through a handle that Windows gives while
//! nobody has the content open, and a program that runs or a file that is mapped into memory
//! refuses the mark. The file then stays whole, under its name, and counts as left.
//!
//! The one exception is another stream of a file (`file:name`). Who has that open and does not
//! share deletion makes Windows refuse; who shares it has agreed that the file may go, does not
//! show, and is not looked for: it loses what it writes there.
//!
//! On FAT and exFAT, which know neither a journal nor the date of the last change, a program that
//! writes a file again with the same size and puts its date back, between the last look at the item
//! and its deletion, does not show either, and that content is lost. Only never deleting there
//! would prevent it, on disks that have no Recycle Bin.
//!
//! The same handle makes the end certain: the mark could be taken back only through another one
//! with the right to delete, which nobody can have. Closing it reports nothing, so what is said
//! to be gone was looked for: a folder goes only if Windows finds nothing in it, and the item
//! itself is no longer listed. What is left is counted on the disk, not deduced, and is a minimum:
//! nobody can count what is in a folder that cannot be listed.

use std::ffi::OsString;
use std::fmt::Display;
use std::fs::File;
use std::io;
use std::mem;
use std::ops::ControlFlow;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::sync::OnceLock;
use std::vec;

use gigasift_actions::{Deletion, Entry, Failure, Kind};
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL, ERROR_INVALID_PARAMETER,
    ERROR_NOT_SUPPORTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_FORCE_IMAGE_SECTION_CHECK,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_INFO_BY_HANDLE_CLASS, FileBasicInfo,
    FileDispositionInfo, FileDispositionInfoEx, SetFileInformationByHandle,
};

use super::WinPlatform;
use super::archive::check_bare;
use super::hooks::{self, Change, Step};
use super::item::{
    CLOUD_ONLY, Grip, Held, Next, Told, ask, basic_info, changed, check_place, descend,
    entry_failure, failure, io_error, is_away, is_deleted, kind_of, link_data, list, listed,
    next_entries, now, refused, regrip,
};
use crate::relative::open_at;
use crate::volume::QuietErrors;
use crate::walk::{self, BUFFER_WORDS, Listing};

impl WinPlatform {
    /// [`Platform::delete`](gigasift_actions::Platform::delete) has what this promises.
    ///
    /// A file that any program has open, runs or has mapped is [`Failure::InUse`], or stays if it
    /// is in a folder. Only a handle that merely asks, and one on another stream of the file, do
    /// not show. A folder below the item in which a program works stays too, without its content;
    /// if it is the item itself nothing is deleted.
    ///
    /// If nothing was deleted and something went wrong, the answer is that error; if all was just
    /// refused it is [`Deletion::Partial`]. What cannot be listed counts as one entry.
    ///
    /// The item must be where it was opened and, if it is a file or link, as
    /// [`state`](Self::state) last said, which must have been asked. Where the volume has no
    /// journal, a file written right before that, by the clock of this computer, counts as
    /// changed: it cannot be told from one written again right after. Its date must be four seconds
    /// old on FAT and exFAT, where it can be two ahead, and a tenth of one elsewhere.
    pub fn delete(
        &self,
        held: Held,
        approve: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        let _quiet = QuietErrors::new();
        let Held {
            item,
            away,
            elsewhere: _,
            place,
            seen,
            record,
            bare,
            around,
        } = held;
        let bare = bare.into_inner();
        let seen = seen.into_inner();
        let (seen, asked) = seen.ok_or_else(|| refused("nobody has looked at what it is"))?;
        let is_folder = seen.state.kind == Kind::Directory;
        if is_folder && seen.state.cloud {
            // Not opened again: there is nothing to delete by.
            return Err(if is_deleted(&item) {
                Failure::Missing
            } else {
                refused(CLOUD_ONLY)
            });
        }
        let grip = if is_folder {
            Grip::EMPTYING
        } else {
            Grip::SOLE
        };
        let own = regrip(&item, grip);
        // Asked in any case: Windows opens again even what has no name any more.
        if is_deleted(&item) {
            return Err(Failure::Missing);
        }
        let own = own?;
        // Where Windows deletes only what nobody has open, this handle counts too.
        drop(item);
        check_place(&own, &place)?;
        let found = self.look(&own, away)?;
        // What is in a folder changes its dates, and is looked at entry by entry.
        if found.state.kind != seen.state.kind || (!is_folder && found != seen) {
            return Err(refused("it was changed since it was looked at"));
        }
        if found.state.kind == Kind::Link && found.link.is_none() {
            return Err(refused("the link does not tell where it leads"));
        }
        if found.may_hide_a_write(asked, now()) {
            return Err(refused(
                "it was written a moment ago, and nothing tells whether it was again since",
            ));
        }

        let left = if is_folder {
            if found.state.cloud {
                return Err(refused(CLOUD_ONLY));
            }
            // It may have left this disk since it was opened, and listing it would bring it back.
            check_local(&own, around.last(), &place)?;
            if bare.is_some() {
                self.check_all_bare(&own)?;
            }
            let mut emptying = Emptying {
                disk: self,
                approve,
                bare: bare.as_deref(),
                calls: 0,
                deleted: false,
                failure: None,
            };
            match emptying.run(own, place.clone(), around.last()) {
                None => 0,
                Some(folder) => match emptying.failure {
                    Some(why) if !emptying.deleted => return Err(why),
                    // By the same handle: the folder may not let itself be opened again.
                    _ => 1 + self.count(folder),
                },
            }
        } else {
            if bare.is_some() {
                check_bare(&own, "the file itself")?;
            }
            mark(&own)?;
            drop(own);
            0
        };
        if left > 0 {
            return Ok(Deletion::Partial { left });
        }
        if !self.is_gone(around.last(), &place, found.id) {
            return Ok(Deletion::Partial { left: 1 });
        }
        if let Some(record) = record {
            // Without its content it stands for nothing, and Windows does not show it.
            _ = mark(&record);
        }
        Ok(Deletion::Whole)
    }

    /// [`check_bare`], of the folder of an item and of everything in it.
    fn check_all_bare(&self, folder: &File) -> Result<(), Failure> {
        check_bare(folder, ITSELF)?;
        let mut check = |folder: &File, _, entry: &walk::Entry| {
            // Listing such a folder would bring it back, and it was here when it was archived.
            if is_away(entry.attributes, entry.tag) {
                return Err(refused(CLOUD_ONLY));
            }
            let Grip { access, share } = Grip::ASKING;
            let file = open_at(folder, &entry.name, access, share, FILE_OPEN_NO_RECALL);
            check_bare(&file.map_err(entry_failure)?, entry.name.display())?;
            Ok(match listed_kind(entry) {
                Kind::Directory => Next::Enter(entry.file_id),
                Kind::File | Kind::Link => Next::Pass,
            })
        };
        self.go_through(regrip(folder, Grip::LISTING)?, &mut check, &mut Err)
    }

    /// Whether the item with this id, deleted a moment ago from this place, is no longer listed
    /// there. If that cannot be told, it is not.
    fn is_gone(&self, folder: Option<&File>, place: &[u16], id: Option<[u8; 16]>) -> bool {
        match listed_at(folder, place) {
            Ok(None) => true,
            // Another one, made since, if both say who they are.
            Ok(Some(entry)) => {
                let ids = id.zip(entry.file_id);
                self.checked.is_some() && ids.is_some_and(|(id, found)| id != found)
            }
            Err(_) => false,
        }
    }
}

/// How the folder of an item is called.
const ITSELF: &str = "the folder itself";

/// The name of what is at `place` in its folder.
fn name_at(place: &[u16]) -> OsString {
    let name = place.rsplit(|&unit| unit == u16::from(b'\\')).next();
    OsString::from_wide(name.unwrap_or_default())
}

/// What the folder that holds `place` lists there now.
fn listed_at(folder: Option<&File>, place: &[u16]) -> Result<Option<walk::Entry>, Failure> {
    let name = name_at(place);
    let folder = folder.ok_or_else(|| refused("nothing holds its folder"))?;
    // One that has not been listed by any other name.
    let folder = regrip(folder, Grip::LISTING)?;
    match listed(&folder, &name) {
        Ok(entry) => Ok(Some(entry)),
        Err(Failure::Missing) => Ok(None),
        Err(why) => Err(why),
    }
}

/// The deletion of what is in a folder.
struct Emptying<'a> {
    disk: &'a WinPlatform,
    approve: &'a mut dyn FnMut(&Entry<'_>) -> bool,
    /// See [`Held::bare`]. All was looked at before the first deletion, and each entry is once
    /// more by the handle that deletes it.
    bare: Option<&'a OnceLock<String>>,
    /// Those of `approve`, which number the folders.
    calls: u64,
    /// Whether anything was.
    deleted: bool,
    /// The first.
    failure: Option<Failure>,
}

/// A folder that is being emptied.
struct Level {
    folder: File,
    /// Why the folder itself cannot be deleted, known since it was opened.
    hindered: Option<Failure>,
    /// Something in it is known to stay.
    stays: bool,
    /// How much of the current place is that of this folder.
    place: usize,
    /// The number of the call for this folder.
    number: u64,
    listing: Listing,
    /// Listed and not dealt with yet.
    entries: vec::IntoIter<walk::Entry>,
}

impl Level {
    fn new(folder: File, hindered: Option<Failure>, place: &[u16], number: u64) -> Self {
        Self {
            folder,
            hindered,
            stays: false,
            place: place.len(),
            number,
            listing: Listing::new(true),
            entries: Vec::new().into_iter(),
        }
    }

    fn next(&mut self, buffer: &mut [u64]) -> Result<Option<walk::Entry>, Failure> {
        loop {
            if let Some(entry) = self.entries.next() {
                return Ok(Some(entry));
            }
            match next_entries(&self.folder, &mut self.listing, buffer)? {
                Some(entries) => self.entries = entries.into_iter(),
                None => return Ok(None),
            }
        }
    }
}

/// What became of an entry.
enum Fate {
    Gone,
    Stays,
    /// A folder, whose content comes first.
    Entered(Level),
}

struct Opened {
    file: File,
    /// Why this handle cannot delete the entry.
    hindered: Option<Failure>,
}

impl Emptying<'_> {
    /// Deletes a folder at `place`, in the folder `above`, with what is approved in it. Gives it
    /// back if it stays.
    fn run(&mut self, folder: File, mut place: Vec<u16>, above: Option<&File>) -> Option<File> {
        let mut buffer = vec![0u64; BUFFER_WORDS];
        let mut around: Vec<Level> = Vec::new();
        let mut level = Level::new(folder, None, &place, 0);
        loop {
            match level.next(&mut buffer) {
                Ok(Some(entry)) => {
                    place.truncate(level.place);
                    match self.take(&level, &entry, &mut place) {
                        Fate::Gone => {}
                        Fate::Stays => level.stays = true,
                        Fate::Entered(inner) => around.push(mem::replace(&mut level, inner)),
                    }
                    continue;
                }
                Ok(None) => {}
                Err(why) => {
                    self.note(why);
                    level.stays = true;
                }
            }
            place.truncate(level.place);
            let holder = around.last().map(|level| &level.folder).or(above);
            let kept = self.finish(level, holder, &place);
            let Some(outer) = around.pop() else {
                return kept;
            };
            level = outer;
            level.stays |= kept.is_some();
        }
    }

    /// Shows an entry of a folder to the caller and deletes it, unless it is a folder. `place` is
    /// that of the folder, and becomes that of the entry.
    fn take(&mut self, level: &Level, entry: &walk::Entry, place: &mut Vec<u16>) -> Fate {
        hooks::reached(Step::EntryListed);
        descend(place, &entry.name);
        let Opened { file, hindered } = match open(&level.folder, entry) {
            Ok(Some(opened)) => opened,
            Ok(None) => return Fate::Gone,
            Err(why) => return self.keep(why),
        };
        let told = match self.recognise(&file, entry, place) {
            Ok(told) => told,
            Err(why) => return self.keep(why),
        };
        let leads = match link_data(&file, told.kind) {
            Ok(leads) => leads,
            Err(error) => return self.keep(entry_failure(error)),
        };
        self.calls += 1;
        let approved = (self.approve)(&Entry {
            folder: level.number,
            name: entry.name.as_encoded_bytes(),
            state: self.disk.state_of(&told),
        });
        if !approved {
            return Fate::Stays;
        }
        if told.kind == Kind::Directory {
            if told.cloud {
                return self.keep(refused(CLOUD_ONLY));
            }
            // It may have left this disk meanwhile, and listing it would bring it back.
            if let Err(why) = check_local(&file, Some(&level.folder), place) {
                return self.keep(why);
            }
            return Fate::Entered(Level::new(file, hindered, place, self.calls));
        }
        // No way of sharing a link keeps anyone from changing where it leads.
        let deletion = hindered.map_or_else(
            || match link_data(&file, told.kind).map_err(entry_failure)? {
                now if now == leads => {
                    self.check_bare(&file, entry.name.display())?;
                    mark(&file)
                }
                _ => Err(refused("a link has changed since it was approved")),
            },
            Err,
        );
        match deletion {
            Ok(()) => {
                self.deleted = true;
                Fate::Gone
            }
            Err(why) => self.keep(why),
        }
    }

    /// What was opened, if it is what the folder listed and in its place there: a folder that has
    /// become a link would lead to another one, where even the same file can have this name.
    fn recognise(&self, file: &File, entry: &walk::Entry, place: &[u16]) -> Result<Told, Failure> {
        let mut told = ask(file).map_err(entry_failure)?;
        if !self
            .disk
            .is_listed(&told, listed_kind(entry), entry.file_id)
        {
            return Err(changed());
        }
        check_place(file, place)?;
        // A handle does not tell all of it.
        told.cloud |= is_away(entry.attributes, entry.tag);
        Ok(told)
    }

    /// Deletes a folder at `place` that was gone through, or gives it back.
    fn finish(&mut self, level: Level, above: Option<&File>, place: &[u16]) -> Option<File> {
        if !level.stays {
            hooks::reached(Step::FolderEmptied);
            let deletion = level.hindered.map_or_else(
                || {
                    // What is only in the cloud would go with it, and nobody was asked.
                    check_local(&level.folder, above, place)?;
                    // The item has a name in the Bin that nobody knows.
                    match level.number {
                        0 => self.check_bare(&level.folder, ITSELF)?,
                        _ => self.check_bare(&level.folder, name_at(place).display())?,
                    }
                    // Windows refuses if anything is in it, and lets nothing in from then on.
                    mark(&level.folder)
                },
                Err,
            );
            match deletion {
                Ok(()) => {
                    self.deleted = true;
                    return None;
                }
                Err(why) => self.note(why),
            }
        }
        Some(level.folder)
    }

    /// [`check_bare`], where that was asked for, telling the first that fails it.
    fn check_bare(&self, file: &File, name: impl Display) -> Result<(), Failure> {
        let Some(told) = self.bare else {
            return Ok(());
        };
        check_bare(file, name).inspect_err(|why| {
            _ = told.set(io_error(why.clone()).to_string());
        })
    }

    fn keep(&mut self, why: Failure) -> Fate {
        self.note(why);
        Fate::Stays
    }

    fn note(&mut self, why: Failure) {
        self.failure.get_or_insert(why);
    }
}

/// Whether what is open is still a folder that has all its content on this disk.
fn check_local(folder: &File, above: Option<&File>, place: &[u16]) -> Result<(), Failure> {
    let told = ask(folder).map_err(entry_failure)?;
    if told.kind != Kind::Directory {
        return Err(refused("a folder has become a link"));
    }
    // Some of it shows only in the listing.
    let listed = listed_at(above, place)?.ok_or_else(changed)?;
    if told.cloud || is_away(listed.attributes, listed.tag) {
        return Err(refused(CLOUD_ONLY));
    }
    Ok(())
}

fn listed_kind(entry: &walk::Entry) -> Kind {
    kind_of(entry.attributes, entry.tag)
}

/// Opens what was listed: to delete it if possible, otherwise at least to say what it is and, for
/// a folder, what it holds. `None` if it is gone.
fn open(folder: &File, entry: &walk::Entry) -> Result<Option<Opened>, Failure> {
    let grips: &[Grip] = match listed_kind(entry) {
        // It is not going to be listed.
        Kind::Directory if is_away(entry.attributes, entry.tag) => &[Grip::ASKING],
        Kind::Directory => &[Grip::EMPTYING, Grip::LISTING, Grip::ASKING],
        Kind::File | Kind::Link => &[Grip::SOLE, Grip::ASKING],
    };
    let mut hindered = None;
    for grip in grips {
        let opened = open_at(
            folder,
            &entry.name,
            grip.access,
            grip.share,
            FILE_OPEN_NO_RECALL,
        );
        match opened.map_err(failure) {
            Ok(file) => return Ok(Some(Opened { file, hindered })),
            Err(Failure::Missing) => return Ok(None),
            Err(why) => _ = hindered.get_or_insert(why),
        }
    }
    Err(hindered.unwrap_or_else(changed))
}

/// Marks what is open for deletion, which closing this handle then carries out. If it fails,
/// nothing is marked. Where Windows leaves it in doubt this is no failure: only the listing tells,
/// after the handle is closed.
pub(super) fn mark(file: &File) -> Result<(), Failure> {
    match try_mark(file) {
        // A driver on the way can report an error for what the disk has done.
        Err(why) if set_mark(file, false).is_ok() || holds_something(file) => Err(why),
        _ => Ok(()),
    }
}

/// [`mark`], where nobody looks at the listing after: what is left in doubt is asked of the file,
/// and fails unless that says that it is marked.
pub(super) fn mark_surely(file: &File) -> Result<(), Failure> {
    try_mark(file).or_else(|why| {
        if is_deleted(file) {
            return Ok(());
        }
        _ = set_mark(file, false);
        Err(why)
    })
}

/// Whether what is open is a folder that lists an entry: no disk marks such a one.
fn holds_something(file: &File) -> bool {
    let mut buffer = vec![0u64; BUFFER_WORDS];
    let listed = list(file, &mut buffer, &mut |_| Ok(ControlFlow::Break(())));
    listed.is_ok_and(|listed| listed.is_break())
}

/// [`mark`], but if it fails there may be a mark all the same.
fn try_mark(file: &File) -> Result<(), Failure> {
    let flags = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_FORCE_IMAGE_SECTION_CHECK
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    let marked = if hooks::knows_flags() {
        // SAFETY: the information class takes this type.
        hooks::asked(Change::Mark, || unsafe {
            set(file, FileDispositionInfoEx, &flags)
        })
    } else {
        Err(io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32))
    };
    match marked {
        Err(error) if is_unknown(&error) => mark_without_flags(file),
        marked => marked.map_err(mark_failure),
    }
}

/// Whether a file system, or the driver of a share, does not know what it was asked.
fn is_unknown(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(
            ERROR_INVALID_PARAMETER
                | ERROR_NOT_SUPPORTED
                | ERROR_INVALID_FUNCTION
                | ERROR_INVALID_LEVEL
        )
    )
}

fn mark_failure(error: io::Error) -> Failure {
    match error.raw_os_error().map(|code| code as u32) {
        // The right to delete came with the handle: this is a program that runs, or a mapped file.
        Some(ERROR_ACCESS_DENIED) => Failure::InUse,
        _ => failure(error),
    }
}

/// Marks for deletion or takes any mark back, in the way that every file system knows.
fn set_mark(file: &File, delete: bool) -> io::Result<()> {
    let information = FILE_DISPOSITION_INFO {
        DeleteFile: delete.into(),
    };
    let change = if delete { Change::Mark } else { Change::Unmark };
    // SAFETY: the information class takes this type.
    hooks::asked(change, || unsafe {
        set(file, FileDispositionInfo, &information)
    })
}

/// [`try_mark`] on FAT, exFAT and some shares, which do not delete what is read-only.
fn mark_without_flags(file: &File) -> Result<(), Failure> {
    let attributes = basic_info(file).map_err(failure)?.FileAttributes;
    if attributes & FILE_ATTRIBUTE_READONLY == 0 {
        return set_mark(file, true).map_err(mark_failure);
    }

    let marking = regrip(file, Grip::MARKING)?;
    let set_attributes = |attributes: u32| {
        let information = FILE_BASIC_INFO {
            // Zero, here and for the dates, stands for no change.
            FileAttributes: match attributes {
                0 => FILE_ATTRIBUTE_NORMAL,
                some => some,
            },
            ..Default::default()
        };
        // SAFETY: the information class takes this type.
        unsafe { set(&marking, FileBasicInfo, &information) }
    };
    let put_back = || hooks::asked(Change::ReadOnlyAgain, || set_attributes(attributes));
    set_attributes(attributes & !FILE_ATTRIBUTE_READONLY).map_err(failure)?;
    hooks::reached(Step::ReadOnlyLifted);
    let marked = set_mark(file, true).map_err(mark_failure);
    // Whatever came of it, and before the file goes: another name of it can be given at any time,
    // and once this one is gone nothing here leads to the others.
    let Err(error) = put_back() else {
        return marked;
    };
    // It may be the mark that keeps Windows from it. Whether one is left, `mark` finds out.
    _ = set_mark(file, false);
    match put_back() {
        Ok(()) => Err(marked.err().unwrap_or_else(|| failure(error))),
        Err(error) => Err(refused(&format!(
            "a file stays, but is no longer read-only: {error}"
        ))),
    }
}

/// # Safety
///
/// `T` must be what Windows takes for `class`.
pub(super) unsafe fn set<T>(
    file: &File,
    class: FILE_INFO_BY_HANDLE_CLASS,
    information: &T,
) -> io::Result<()> {
    // SAFETY: the handle is open and `information` is readable for the size passed.
    let set = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            class,
            (&raw const *information).cast(),
            mem::size_of::<T>() as u32,
        )
    };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::panic::{self, AssertUnwindSafe};
    use std::path::Path;

    use gigasift_core::scan::{Progress, Scanner};
    use tempfile::TempDir;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_RECALL_ON_OPEN;

    use super::*;
    use crate::setup::make_old;
    use crate::view::View;
    use crate::walk::WalkScanner;

    /// `folder` with `inner`, `file`, and `record` for either. Without a journal, what was just
    /// written is not deleted.
    fn some_items() -> (TempDir, WinPlatform) {
        let folder = TempDir::new().unwrap();
        let root = folder.path();
        fs::create_dir(root.join("folder")).unwrap();
        for name in [r"folder\inner", "file", "record"] {
            fs::write(root.join(name), name).unwrap();
            make_old(&root.join(name));
        }
        let scanner = WalkScanner {
            root: root.to_path_buf(),
            threads: 1,
        };
        let scan = scanner.scan(&Progress::default()).unwrap();
        let platform = WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method);
        (folder, platform.unwrap())
    }

    fn open_item(disk: &WinPlatform, root: &Path, name: &str) -> Held {
        let root = root.as_os_str().as_encoded_bytes();
        disk.open(&[root, name.as_bytes()]).unwrap()
    }

    /// An item with its record, as one of the Bin has.
    fn with_record(disk: &WinPlatform, root: &Path, name: &str) -> Held {
        let mut held = open_item(disk, root, name);
        assert!(held.record.is_none());
        disk.state(&held).unwrap();
        let record = open_item(disk, root, "record");
        held.record = Some(regrip(&record.item, Grip::SOLE).unwrap());
        held
    }

    fn there(root: &Path) -> Vec<&'static str> {
        let mut there = vec!["folder", r"folder\inner", "file", "record"];
        there.retain(|name| root.join(name).exists());
        there
    }

    #[test]
    fn the_record_goes_after_the_whole_content() {
        for old in [false, true] {
            let _old = old.then(hooks::old_disk);
            let (folder, disk) = some_items();
            let root = folder.path();
            let held = with_record(&disk, root, "file");
            assert_eq!(disk.delete(held, &mut |_| true), Ok(Deletion::Whole));
            assert_eq!(there(root), ["folder", r"folder\inner"]);

            fs::write(root.join("record"), "record").unwrap();
            let held = with_record(&disk, root, "folder");
            let path = root.to_path_buf();
            let last = move || assert_eq!(there(&path), ["folder", "record"]);
            hooks::at(Step::FolderEmptied, last);
            assert_eq!(disk.delete(held, &mut |_| true), Ok(Deletion::Whole));
            assert_eq!(there(root), [""; 0]);
        }
    }

    #[test]
    fn the_record_stays_with_what_is_left() {
        for old in [false, true] {
            let _old = old.then(hooks::old_disk);
            let (folder, disk) = some_items();
            let root = folder.path();
            let all = there(root);

            let held = with_record(&disk, root, "folder");
            let refused = disk.delete(held, &mut |_| false);
            assert_eq!(refused, Ok(Deletion::Partial { left: 2 }));
            assert_eq!(there(root), all);

            let held = with_record(&disk, root, "folder");
            let new = root.join(r"folder\new");
            hooks::at(Step::FolderEmptied, || fs::write(new, "new").unwrap());
            let grown = disk.delete(held, &mut |_| true);
            assert_eq!(grown, Ok(Deletion::Partial { left: 2 }));
            assert_eq!(there(root), ["folder", "file", "record"]);

            let held = with_record(&disk, root, "file");
            let reader = File::open(root.join("file")).unwrap();
            assert_eq!(disk.delete(held, &mut |_| true), Err(Failure::InUse));
            drop(reader);
            let held = with_record(&disk, root, "file");
            fs::write(root.join("file"), "changed since").unwrap();
            assert!(disk.delete(held, &mut |_| true).is_err());
            assert_eq!(there(root), ["folder", "file", "record"]);

            // Gone as far as Windows was asked, but its name is still there.
            make_old(&root.join("file"));
            let held = with_record(&disk, root, "file");
            let _asking = open_item(&disk, root, "file");
            let expected = match old {
                true => Deletion::Partial { left: 1 },
                false => Deletion::Whole,
            };
            assert_eq!(disk.delete(held, &mut |_| true), Ok(expected));
            assert_eq!(root.join("record").exists(), old);
        }
    }

    #[test]
    fn a_record_that_does_not_go_changes_nothing_about_the_whole() {
        for old in [false, true] {
            let _old = old.then(hooks::old_disk);
            let (folder, disk) = some_items();
            let root = folder.path();
            let view = View::of(&root.join("record"));
            let held = with_record(&disk, root, "file");
            assert_eq!(disk.delete(held, &mut |_| true), Ok(Deletion::Whole));
            assert_eq!(there(root), ["folder", r"folder\inner", "record"]);
            drop(view);
            assert_eq!(fs::read(root.join("record")).unwrap(), b"record");
        }
    }

    #[test]
    fn the_record_stays_if_the_deletion_is_cut_short() {
        for old in [false, true] {
            let _old = old.then(hooks::old_disk);
            let (folder, disk) = some_items();
            let held = with_record(&disk, folder.path(), "folder");
            let cut = panic::catch_unwind(AssertUnwindSafe(|| {
                disk.delete(held, &mut |_| panic!("as a caller may"))
            }));
            assert!(cut.is_err());
            assert_eq!(there(folder.path()).len(), 4);
        }
    }

    /// What was asked of the item before does not tell it, only the folder it is in.
    #[test]
    fn a_folder_that_left_for_the_cloud_since_it_was_looked_at_is_not_listed() {
        let (folder, disk) = some_items();
        let held = with_record(&disk, folder.path(), "folder");
        let _listed = hooks::list_as("folder", FILE_ATTRIBUTE_RECALL_ON_OPEN);
        let mut shown = 0;
        let deleted = disk.delete(held, &mut |_| {
            shown += 1;
            true
        });
        assert_eq!(deleted, Err(refused(CLOUD_ONLY)));
        assert_eq!((shown, there(folder.path()).len()), (0, 4));
    }

    /// Before anything is deleted, as listing it would bring it back.
    #[test]
    fn a_folder_that_left_for_the_cloud_is_not_looked_through_for_streams() {
        let (folder, disk) = some_items();
        let root = folder.path();
        fs::create_dir(root.join(r"folder\sub")).unwrap();
        let held = with_record(&disk, root, "folder");
        held.bare.set(Default::default()).unwrap();
        let _listed = hooks::list_as("sub", FILE_ATTRIBUTE_RECALL_ON_OPEN);
        let deleted = disk.delete(held, &mut |_| true);
        assert_eq!(deleted, Err(refused(CLOUD_ONLY)));
        assert!(root.join(r"folder\inner").exists());
    }

    /// Whatever cannot tell that the item is gone does not say so.
    #[test]
    fn an_item_is_gone_only_if_its_folder_says_so() {
        let (folder, disk) = some_items();
        let root = folder.path();
        let held = open_item(&disk, root, "file");
        let id = ask(&held.item).unwrap().identity.map(|told| told.id);
        let parent = held.around.last();
        assert!(!disk.is_gone(parent, &held.place, id));
        assert!(!disk.is_gone(None, &held.place, id));
        assert!(!disk.is_gone(parent, &held.place, None));
        // Another one in its place.
        assert!(disk.is_gone(parent, &held.place, Some([7; 16])));
        fs::rename(root.join("file"), root.join("moved")).unwrap();
        assert!(disk.is_gone(parent, &held.place, id));
        assert!(!disk.is_gone(None, &held.place, id));
    }

    #[test]
    fn what_is_left_is_counted_as_far_as_it_can_be() {
        let (folder, disk) = some_items();
        let root = folder.path();
        fs::create_dir_all(root.join(r"folder\sub\empty")).unwrap();
        fs::write(root.join(r"folder\sub\file"), "").unwrap();
        let count = || {
            let held = open_item(&disk, root, "folder");
            disk.count(regrip(&held.item, Grip::LISTING).unwrap())
        };
        assert_eq!(count(), 4);
        // A folder that cannot be entered counts, and so does all beside it.
        let _listed = hooks::list_as("sub", FILE_ATTRIBUTE_RECALL_ON_OPEN);
        assert_eq!(count(), 2);
        let mut ignore = |_: &Entry<'_>| ControlFlow::Continue(());
        let held = open_item(&disk, root, "folder");
        assert!(disk.contents(&held, &mut ignore).is_err());
    }
}
