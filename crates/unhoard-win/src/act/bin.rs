//! The Recycle Bin.
//!
//! The Shell can delete for good what it was asked to move to the Bin, without a word. So the item
//! is to be moved there by its own handle, beside a card that says what it was, as Windows itself
//! does. Microsoft does not document how: whatever is not exactly as expected is refused, and what
//! is refused stays where it is.
//!
//! Every answer is found again for each item, and by [`WinPlatform::recycle`] once more after
//! [`WinPlatform::bin_accepts`]: nothing keeps the settings of the Bin, what is in it or what is in
//! a folder from changing. Only the sizes in cards are remembered, see [`Cards`].

mod card;
mod folders;
mod place;
mod settings;
mod user;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::PoisonError;

use unhoard_actions::{Failure, Kind, NoBin, RecycleError, Size};
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, VOLUME_NAME_GUID,
};

use self::card::{LONGEST_NAME, LONGEST_PATH, Names};
pub(super) use self::folders::Cards;
use self::folders::{Folders, is_as_windows_makes_it};
use self::place::RealPlace;
use self::settings::{Settings, has_room};
use super::WinPlatform;
use super::item::{
    FOLDER_ACCESS, Grip, Held, Mark, Next, Same, ask, basic_info, check_place, descend, failure,
    is_away, is_deleted, kind_of, path_of, place_of, refused, regrip,
};
use crate::relative::{SHARE_FOLDER, open_at};
use crate::store::current_user;
use crate::volume::{self, DriveKind, QuietErrors};
use crate::walk::{tells_remote, volume_facts};

/// An item that was moved to the Bin, by which it is found there again: that one and no other.
#[derive(Debug)]
pub struct Receipt {
    /// The root of the volume, by the name it has whatever its letter is.
    root: OsString,
    /// What that root was.
    mark: Mark,
    /// Whose folder of the Bin it is in, on a volume that has one for each user.
    user: Option<String>,
    names: Names,
    /// The item, as it was once in the Bin: where files have no ids, a move changes what tells
    /// them apart.
    content: Same,
    card: Same,
}

/// The volume of an item, if there may be a Bin on it.
#[derive(PartialEq, Eq, Debug)]
struct BinVolume {
    /// `\\?\Volume{...}\`
    root: String,
    total: u64,
    /// Whether its Bin has a folder for each user.
    per_user: bool,
}

/// The Bin that an item would go to.
struct Bin {
    capacity: u64,
    /// `None` if Windows has not made it yet. Then nothing is in it.
    folders: Option<Folders>,
    /// The characters of the path of its entries, up to their name.
    path: usize,
    /// Where the item is, held.
    _place: RealPlace,
}

/// What of an item decides whether the Bin takes it.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Content {
    size: u64,
    /// The characters of the longest path in it, relative to it.
    longest: u64,
    /// Something of it is not on this disk.
    cloud: bool,
}

/// [`Platform`](unhoard_actions::Platform) has what each of these promises.
impl WinPlatform {
    /// `size` is taken as it is said, but for the cloud, which the item is asked about too.
    ///
    /// Drives that Windows treats as removable and those of other computers have no Bin. Where the
    /// Bin is not known well enough, as on FAT32, or belongs to another account than that of the
    /// person at the PC, the answer is [`NoBin::Unknown`].
    ///
    /// [`NoBin::TooLarge`] is what would not fit in the Bin if it were empty, with the margin:
    /// emptying it, as for [`NoBin::Full`], would be of no use.
    pub fn bin_accepts(&self, held: &Held, size: &Size) -> Result<(), NoBin> {
        let _quiet = QuietErrors::new();
        let volume = usable_volume(&held.item, &held.place)?;
        let bin = find(volume, &held.item, &held.place)?;
        let taken = self.taken(bin.folders.as_ref());
        let attributes = basic_info(&held.item).map_err(|_| NoBin::Unknown)?;
        let content = Content {
            size: size.logical,
            longest: size.longest,
            cloud: size.cloud || held.away || is_elsewhere(attributes.FileAttributes),
        };
        judge(bin.capacity, taken, bin.path, &content)
    }

    /// Not finished: after all the checks the answer is [`NoBin::Unknown`], and nothing is moved.
    pub fn recycle(&self, held: Held) -> Result<Option<Receipt>, RecycleError> {
        let _quiet = QuietErrors::new();
        let Held {
            item,
            away,
            place,
            around: _around,
            ..
        } = held;
        let volume = usable_volume(&item, &place);
        // The very item that was just asked: from here on it stays what and where it is.
        let own = regrip(&item, Grip::ALONE);
        // Before any other answer, as nothing can be told of what is gone, and Windows may open
        // again even what has no name any more.
        if is_deleted(&item) {
            return Err(RecycleError::Failed(Failure::Missing));
        }
        let volume = volume.map_err(RecycleError::NoBin)?;
        let own = own.map_err(RecycleError::Failed)?;
        drop(item);
        check_place(&own, &place).map_err(RecycleError::Failed)?;
        let bin = find(volume, &own, &place).map_err(RecycleError::NoBin)?;
        // The item comes last, as nothing keeps what is in a folder from changing.
        let taken = self.taken(bin.folders.as_ref());
        let accepted = self
            .content(&own, away)
            .and_then(|content| judge(bin.capacity, taken, bin.path, &content));
        accepted.map_err(RecycleError::NoBin)?;
        Err(RecycleError::NoBin(NoBin::Unknown))
    }

    /// If the card cannot be opened as the only one who has it open, it stays in the Bin when the
    /// item is deleted. Without its content Windows does not show it.
    pub fn open_recycled(&self, receipt: &Receipt) -> Result<Held, Failure> {
        let _quiet = QuietErrors::new();
        // Not the item is missing, but what could tell.
        let unreachable = |why| match why {
            Failure::Missing => refused("the Bin of the volume cannot be reached"),
            other => other,
        };
        let root = open_volume(&receipt.root).map_err(failure);
        let root = root.map_err(unreachable)?;
        let facts = volume_facts(&root).map_err(|error| refused(&error.to_string()))?;
        if Mark::of(&root, &facts).map_err(failure)? != receipt.mark {
            return Err(refused("another volume is in the place of that of the Bin"));
        }
        let folders = Folders::hold(root, receipt.user.as_deref()).map_err(unreachable)?;
        let folders = folders.ok_or_else(|| unreachable(Failure::Missing))?;

        let folder = folders.entries();
        let mut place = place_of(folder).map_err(failure).map_err(unreachable)?;
        descend(&mut place, &receipt.names.content);
        let (item, told) = self.open_entry(folder, &receipt.names.content, &place, Grip::ASKING)?;
        if Same::of(&item).map_err(failure)? != receipt.content {
            return Err(refused("another item has its name in the Bin"));
        }
        let sole = Grip::SOLE;
        let name = &receipt.names.card;
        let card = open_at(folder, name, sole.access, sole.share, FILE_OPEN_NO_RECALL);
        let card = card.ok().filter(|card| {
            let found = Same::of(card);
            found.is_ok_and(|found| found == receipt.card)
        });
        Ok(Held {
            item,
            away: told.cloud,
            place,
            seen: Default::default(),
            record: card,
            around: folders.into_around(),
        })
    }

    /// The bytes that are in the Bin.
    fn taken(&self, folders: Option<&Folders>) -> Result<u64, NoBin> {
        let Some(folders) = folders else {
            return Ok(0);
        };
        // Whatever stopped another thread, what it left is checked before it is used.
        let mut cards = self.cards.lock().unwrap_or_else(PoisonError::into_inner);
        cards.add_up(folders.entries(), self.lasting)
    }

    /// Goes through the item once, all through its own handle. Of what is only in the cloud nothing
    /// else is told.
    fn content(&self, item: &File, away: bool) -> Result<Content, NoBin> {
        let unknown = |_| NoBin::Unknown;
        let cloud = Content {
            cloud: true,
            ..Content::default()
        };
        let attributes = basic_info(item).map_err(unknown)?.FileAttributes;
        let told = ask(item).map_err(unknown)?;
        if away || told.cloud || is_elsewhere(attributes) {
            return Ok(cloud);
        }
        let mut content = Content::default();
        match told.kind {
            Kind::Link => return Ok(content),
            Kind::File => {
                content.size = self.state_of(&told).logical;
                return Ok(content);
            }
            Kind::Directory => {}
        }
        let folder = regrip(item, Grip::LISTING).map_err(|_| NoBin::Unknown)?;
        // The characters up to the names in each folder, by its number.
        let mut paths = HashMap::from([(0, 0)]);
        let mut count = 0;
        let passed = self.go_through(
            folder,
            &mut |folder, number, entry| {
                count += 1;
                // Before it is opened. Its folder tells more of the cloud than a handle does.
                if is_elsewhere(entry.attributes) {
                    content = cloud;
                    return Ok(Next::End);
                }
                let (state, id) = self.entry_state(folder, entry)?;
                if state.cloud {
                    content = cloud;
                    return Ok(Next::End);
                }
                let above = paths.get(&number).copied().unwrap_or_default();
                let path = above + entry.name.encode_wide().count() as u64;
                content.longest = content.longest.max(path);
                debug_assert_eq!(state.kind, kind_of(entry.attributes, entry.tag));
                Ok(match state.kind {
                    Kind::Directory => {
                        paths.insert(count, path + 1);
                        Next::Enter(id)
                    }
                    Kind::File => {
                        content.size = content.size.saturating_add(state.logical);
                        Next::Pass
                    }
                    Kind::Link => Next::Pass,
                })
            },
            &mut Err,
        );
        passed.map_err(|_| NoBin::Unknown)?;
        Ok(content)
    }
}

/// Whether the content is not on this disk, also by the attribute that archives of old used.
fn is_elsewhere(attributes: u32) -> bool {
    is_away(attributes) || attributes & FILE_ATTRIBUTE_OFFLINE != 0
}

/// The volume of an open item, which is at `place` on it, if whoever runs this may have a Bin there
/// and the item can go to it.
fn usable_volume(item: &File, place: &[u16]) -> Result<BinVolume, NoBin> {
    let volume = BinVolume::of(item)?;
    // What is in the Bin would lose the card that says where it was.
    if is_in_a_bin(place) || !user::owns_the_session().unwrap_or(false) {
        return Err(NoBin::Unknown);
    }
    Ok(volume)
}

/// The Bin of this volume for an open item, which is at `place` there. It makes nothing.
fn find(volume: BinVolume, item: &File, place: &[u16]) -> Result<Bin, NoBin> {
    let real = RealPlace::hold(item).ok_or(NoBin::Unknown)?;
    let settings = Settings::read(volume.guid()).map_err(|_| NoBin::Unknown)?;
    let capacity = settings.capacity(volume.total)?;
    let user = volume.per_user.then(current_user).transpose();
    let user = user.map_err(|_| NoBin::Unknown)?;
    let root = open_volume(volume.root.as_ref()).map_err(|_| NoBin::Unknown)?;
    let folders = Folders::hold(root, user.as_deref()).map_err(|_| NoBin::Unknown)?;
    if let (Some(folders), Some(user)) = (&folders, &user) {
        let sound = is_as_windows_makes_it(folders.entries(), user);
        if !sound.unwrap_or(false) {
            return Err(NoBin::Unknown);
        }
    }
    // The letter, or the folder where the volume is mounted.
    let mount = real.path.len().saturating_sub(place.len());
    let inner = user.map_or(0, |user| user.len() + 1);
    Ok(Bin {
        capacity,
        folders,
        path: mount + folders::NAME.len() + 2 + inner,
        _place: real,
    })
}

/// Whether a place on a volume is the Bin of that volume, or in it.
fn is_in_a_bin(place: &[u16]) -> bool {
    let first = place.split(|&unit| unit == u16::from(b'\\')).nth(1);
    first.is_some_and(|name| OsString::from_wide(name).eq_ignore_ascii_case(folders::NAME))
}

/// What is certain comes first: only the room depends on what others have in the Bin. `bin` are the
/// characters of the path of its entries, up to their name.
fn judge(
    capacity: u64,
    taken: Result<u64, NoBin>,
    bin: usize,
    content: &Content,
) -> Result<(), NoBin> {
    if content.cloud {
        return Err(NoBin::CloudOnly);
    }
    if !has_room(capacity, 0, content.size) {
        return Err(NoBin::TooLarge);
    }
    // With a separator and the zero at the end.
    let path = content
        .longest
        .saturating_add((bin + LONGEST_NAME + 2) as u64);
    if path > LONGEST_PATH as u64 {
        return Err(NoBin::PathTooLong);
    }
    if !has_room(capacity, taken?, content.size) {
        return Err(NoBin::Full);
    }
    Ok(())
}

impl BinVolume {
    /// Asked of the item itself: the letter of a path can stand for a folder or a share.
    fn of(item: &File) -> Result<Self, NoBin> {
        if tells_remote(item).ok_or(NoBin::Unknown)? {
            return Err(NoBin::Unsupported);
        }
        let path = path_of(item, VOLUME_NAME_GUID).map_err(|_| NoBin::Unknown)?;
        let root = volume_root(&String::from_utf16_lossy(&path)).ok_or(NoBin::Unknown)?;
        let asked = volume::query(root.clone()).map_err(|_| NoBin::Unknown)?;
        let per_user = has_a_bin(asked.kind, &asked.file_system)?;
        Ok(Self {
            root,
            total: asked.total,
            per_user,
        })
    }

    /// With its braces.
    fn guid(&self) -> &str {
        let guid = self.root.trim_start_matches(VOLUME);
        guid.trim_end_matches('\\')
    }
}

const VOLUME: &str = r"\\?\Volume";

/// `\\?\Volume{...}\`, of a path that starts with it.
fn volume_root(path: &str) -> Option<String> {
    let guid = path.strip_prefix(VOLUME)?;
    let end = guid.find('\\')?;
    let whole = guid.starts_with('{') && guid[..end].ends_with('}');
    whole.then(|| path[..VOLUME.len() + end + 1].to_string())
}

/// Whether the Bin of such a volume has a folder for each user.
fn has_a_bin(kind: DriveKind, file_system: &str) -> Result<bool, NoBin> {
    match (kind, file_system) {
        (DriveKind::Removable | DriveKind::Network, _) => Err(NoBin::Unsupported),
        (DriveKind::Fixed, "NTFS" | "ReFS") => Ok(true),
        (DriveKind::Fixed, "exFAT") => Ok(false),
        _ => Err(NoBin::Unknown),
    }
}

/// Opens the root of a volume itself and holds it.
fn open_volume(root: &OsStr) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FOLDER_ACCESS)
        .share_mode(SHARE_FOLDER)
        .custom_flags(
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(root)
}

#[cfg(test)]
mod tests;
