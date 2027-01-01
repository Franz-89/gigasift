//! The Recycle Bin.
//!
//! The Shell can delete for good what it was asked to move to the Bin, without a word. So the item
//! is moved there by its own handle, beside a card that says what it was, as Windows itself
//! does. Microsoft does not document how: whatever is not exactly as expected is refused, and what
//! is refused stays where it is.
//!
//! Every answer is found again for each item, and by [`WinPlatform::recycle`] once more after
//! [`WinPlatform::bin_accepts`]: nothing keeps the settings of the Bin, what is in it or what is in
//! a folder from changing. Only the sizes in cards are remembered, see [`Cards`].

mod card;
mod entry;
mod folders;
mod place;
mod settings;
mod user;

use std::cell::{Cell, OnceCell};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, PoisonError, TryLockError};
use std::thread;
use std::time::Duration;

use gigasift_actions::{Failure, Kind, NoBin, RecycleError, Size};
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Foundation::S_OK;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT,
    VOLUME_NAME_GUID,
};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};

use self::card::{Card, LONGEST_NAME, LONGEST_PATH, Names};
use self::entry::{Entered, enter};
pub(super) use self::folders::Cards;
use self::folders::{Folders, Found, is_as_windows_makes_it};
use self::place::RealPlace;
use self::settings::{Settings, has_room};
use super::WinPlatform;
use super::hooks::{self, Step};
use super::item::{
    FOLDER_ACCESS, Grip, Held, Listed, Mark, Next, Same, ask, basic_info, check_place, descend,
    failure, is_away, is_deleted, kind_of, now, path_of, place_of, refused, regrip,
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
    /// The item, as it was once in the Bin. It has an id, as the card does.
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
    volume: BinVolume,
    /// Whose settings count, and whose folder it has on a volume with one for each user.
    account: String,
    capacity: u64,
    /// The characters of the path of its entries, up to their name.
    path: usize,
    /// Where the item is, held.
    place: RealPlace,
}

/// Before Windows is asked again for a Bin that it has made only half.
const WAITS: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(300),
    Duration::from_secs(1),
];

/// How long Windows may take to make the Bin of a volume.
const PATIENCE: Duration = Duration::from_secs(60);

/// What of an item decides whether the Bin takes it.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Content {
    size: u64,
    /// The characters of the longest path in it, relative to it.
    longest: u64,
    /// Something of it is not on this disk.
    cloud: bool,
}

/// [`Platform`](gigasift_actions::Platform) has what each of these promises.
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
        for_itself()?;
        let volume = usable_volume(&held.item, &held.place)?;
        let (bin, found) = find(volume, &held.item, &held.place)?;
        let taken = self.taken(found.whole());
        let attributes = basic_info(&held.item).map_err(|_| NoBin::Unknown)?;
        let content = Content {
            size: size.logical,
            longest: size.longest,
            cloud: size.cloud || held.elsewhere.get() || is_away(attributes.FileAttributes, 0),
        };
        judge(bin.capacity, taken, bin.path, &content)
    }

    /// Whether anything of this disk can go to a Bin at all, as far as its kind and settings
    /// tell. What goes to one is found there again only if [`finds_again_in_bin`] says so.
    ///
    /// [`finds_again_in_bin`]: Self::finds_again_in_bin
    pub fn has_bin(&self) -> bool {
        let _quiet = QuietErrors::new();
        let has = |root| {
            let volume = BinVolume::of(&root)?;
            let account = current_user().map_err(|_| NoBin::Unknown)?;
            volume.capacity(&account)
        };
        self.hold_root().is_ok_and(|root| has(root).is_ok())
    }

    /// If Windows has not made the Bin of the volume yet, it is asked to. A failure can leave a
    /// record of the item in the Bin, which then the answer tells: it is not shown there.
    ///
    /// Nothing keeps what is in a folder from changing: what is added to it while this runs goes to
    /// the Bin with it. While a program has something in a folder open, the folder stays.
    pub fn recycle(&self, held: Held) -> Result<Option<Receipt>, RecycleError> {
        let _quiet = QuietErrors::new();
        let Held {
            item,
            elsewhere,
            place,
            around: _around,
            ..
        } = held;
        for_itself().map_err(RecycleError::NoBin)?;
        // All the rest is asked after the wait for another item, which can have taken long. The item
        // is not held against others meanwhile.
        let _moving = match MOVING.try_lock() {
            Ok(moving) => moving,
            Err(TryLockError::Poisoned(moving)) => moving.into_inner(),
            Err(TryLockError::WouldBlock) => {
                hooks::reached(Step::TurnAwaited);
                MOVING.lock().unwrap_or_else(PoisonError::into_inner)
            }
        };
        let missing = || match is_deleted(&item) {
            true => Err(RecycleError::Failed(Failure::Missing)),
            false => Ok(()),
        };
        let volume = usable_volume(&item, &place);
        // Before any other answer, as nothing can be told of what is gone.
        missing()?;
        // What cannot go anywhere is not held even for a moment.
        let volume = volume.map_err(RecycleError::NoBin)?;
        // The very item that was just asked: from here on it stays what and where it is.
        let own = regrip(&item, Grip::ALONE);
        // Windows may open again even what has no name any more.
        missing()?;
        let own = own.map_err(RecycleError::Failed)?;
        hooks::reached(Step::ItemHeld);
        drop(item);
        check_place(&own, &place).map_err(RecycleError::Failed)?;
        let (bin, found) = find(volume, &own, &place).map_err(RecycleError::NoBin)?;
        if !hooks::may_use_the_bin() {
            return Err(RecycleError::NoBin(NoBin::Unknown));
        }
        let folders = bin.complete(found, &self.shell);
        let folders = folders.map_err(RecycleError::NoBin)?;
        // Windows can have taken long to make them.
        let capacity = bin
            .volume
            .capacity(&bin.account)
            .map_err(RecycleError::NoBin)?;
        // The item comes last, as nothing keeps what is in a folder from changing.
        let taken = self.taken(Some(&folders));
        let accepted = self.content(&own, elsewhere.get()).and_then(|content| {
            judge(capacity, taken, bin.path, &content)?;
            Ok(content)
        });
        let size = accepted.map_err(RecycleError::NoBin)?.size;
        hooks::reached(Step::ItemCounted);

        let real = bin.place.path.clone();
        let name = real.rsplit(|&unit| unit == u16::from(b'\\')).next();
        let name = OsString::from_wide(name.unwrap_or_default());
        let card = Card {
            size,
            deleted: now(),
            place: real,
        };
        let card = card.to_bytes();
        let card = card.ok_or(RecycleError::NoBin(NoBin::PathTooLong))?;
        let entered = enter(&own, folders.entries(), &card, || Names::new(&name));
        let entered = entered.map_err(RecycleError::Failed)?;
        // The item is in the Bin, whatever cannot be told of it. Where no id lasts, another one
        // could later be taken for it.
        let receipt = self.lasting.then(|| bin.receipt(&folders, entered));
        Ok(receipt.flatten())
    }

    /// If the card cannot be opened as the only one who has it open, it stays in the Bin when the
    /// item is deleted. Without its content Windows does not show it.
    pub fn open_recycled(&self, receipt: &Receipt) -> Result<Held, Failure> {
        // What is known of ids and dates here is that of the volume this was made for.
        if receipt.mark.volume != self.mark.volume {
            return Err(refused("it is in the Bin of another volume"));
        }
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
        let Found::Whole(folders) = folders else {
            return Err(unreachable(Failure::Missing));
        };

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
            elsewhere: Cell::new(told.cloud),
            place,
            seen: Default::default(),
            record: card,
            bare: OnceCell::new(),
            around: folders.into_around(),
        })
    }

    /// The bytes that are in the Bin. Nothing is in one that Windows has not made yet.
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
    fn content(&self, item: &File, elsewhere: bool) -> Result<Content, NoBin> {
        let unknown = |_| NoBin::Unknown;
        let cloud = Content {
            cloud: true,
            ..Content::default()
        };
        let told = ask(item).map_err(unknown)?;
        if elsewhere || told.cloud {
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
                // Before it is opened, which it may not let us do.
                if is_away(entry.attributes, entry.tag) {
                    content = cloud;
                    return Ok(Next::End);
                }
                let found = self.entry_state(folder, entry)?;
                let Listed { state, id, .. } = found;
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

/// Held from the first look at the volume to the move, whichever platform of this process it is: two
/// items that both fit can be too much together, and while one waits for Windows to make a Bin
/// nobody else asks for one or goes by what was there before. Other processes of this program are
/// kept away by the lock of the journal, which every operation holds.
static MOVING: Mutex<()> = Mutex::new(());

/// Refuses a thread that acts for another user than that of the process.
fn for_itself() -> Result<(), NoBin> {
    match user::acts_for_another() {
        Ok(false) => Ok(()),
        _ => Err(NoBin::Unknown),
    }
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

impl Bin {
    /// With all its folders: if any is missing Windows is asked to make it.
    fn complete(&self, found: Found, shell: &Shell) -> Result<Folders, NoBin> {
        complete(
            found,
            || {
                let root = self.volume.root.clone();
                match hooks::muted() {
                    Some(patience) => shell.ask(patience, || {
                        loop {
                            thread::park();
                        }
                    }),
                    None => shell.ask(PATIENCE, move || ask_windows_for_a_bin(&root)),
                }
            },
            || hold_folders(&self.volume.root, self.volume.user(&self.account)),
            |pause| {
                hooks::reached(Step::BinHalfMade);
                thread::sleep(pause);
            },
        )
    }

    /// To be called while the item is still held as its card is, so that what has their names now is
    /// them. `None` if anything of it cannot be told.
    fn receipt(self, folders: &Folders, entered: Entered) -> Option<Receipt> {
        let Entered { names, card: _card } = entered;
        let Grip { access, share } = Grip::ASKING;
        // Opened again, as whoever looks for them will.
        let same = |name: &OsStr| {
            let file = open_at(folders.entries(), name, access, share, FILE_OPEN_NO_RECALL);
            Same::of(&file.ok()?).ok().filter(Same::has_id)
        };
        let root = folders.root();
        Some(Receipt {
            content: same(&names.content)?,
            card: same(&names.card)?,
            mark: Mark::of(root, &volume_facts(root).ok()?).ok()?,
            user: self.volume.user(&self.account).map(str::to_owned),
            root: self.volume.root.into(),
            names,
        })
    }
}

/// `ask` has Windows make what is missing and tells whether it says that it did, or `None` without
/// an answer. `hold` looks at all of it again.
///
/// When a volume was mounted in a folder and lost its letter a moment before, Windows often says so
/// and has made only the outer folder, seldom also after 2 s. The one of the user does not come by
/// itself then: Windows has to be asked again, a little later.
fn complete(
    mut found: Found,
    mut ask: impl FnMut() -> Option<bool>,
    mut hold: impl FnMut() -> Result<Found, NoBin>,
    mut wait: impl FnMut(Duration),
) -> Result<Folders, NoBin> {
    let mut waits = WAITS.into_iter();
    loop {
        let _part = match found {
            Found::Whole(folders) => return Ok(folders),
            // Held until the others are too.
            part => part,
        };
        let made = ask().ok_or(NoBin::Unknown)?;
        found = hold()?;
        if made && found.is_half() {
            wait(waits.next().ok_or(NoBin::Unknown)?);
            // What is there can have become a link, which Windows would follow.
            found = hold()?;
        } else if found.whole().is_none() {
            return Err(NoBin::Unknown);
        }
    }
}

/// Asks the Shell, which may never answer: on exFAT it was seen waiting when a file was in the place
/// of the Bin. To be asked only by whoever holds [`MOVING`], so that one at a time waits for an
/// answer. A question that never got one may still be with Windows when another platform asks.
#[derive(Default)]
pub(super) struct Shell {
    /// It left a question without an answer, and is not asked again.
    silent: AtomicBool,
}

impl Shell {
    /// `None` if there is no answer by the end of `patience`. The thread that waits for it cannot be
    /// ended, and is left to itself.
    fn ask(
        &self,
        patience: Duration,
        question: impl FnOnce() -> bool + Send + 'static,
    ) -> Option<bool> {
        if self.silent.load(Ordering::Relaxed) {
            return None;
        }
        hooks::reached(Step::BinMissing);
        let (answer, answered) = mpsc::channel();
        // The thread of the caller may use COM in a way of its own.
        let asking = thread::Builder::new().spawn(move || _ = answer.send(question()));
        if asking.is_err() {
            return Some(false);
        }
        match answered.recv_timeout(patience) {
            Ok(made) => Some(made),
            Err(RecvTimeoutError::Disconnected) => Some(false),
            Err(RecvTimeoutError::Timeout) => {
                self.silent.store(true, Ordering::Relaxed);
                None
            }
        }
    }
}

/// Asking how much is in the Bin of a volume is what makes Windows make it. Whether it did, only
/// looking for it tells, whatever it answers here. To be called on a thread of its own.
fn ask_windows_for_a_bin(root: &str) -> bool {
    let root: Vec<u16> = root.encode_utf16().chain([0]).collect();
    let _quiet = QuietErrors::new();
    // SAFETY: the thread is used for nothing else.
    let started = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    let mut info = SHQUERYRBINFO {
        cbSize: mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the name is null-terminated, and `info` is writable and says its size.
    let answer = unsafe { SHQueryRecycleBinW(root.as_ptr(), &mut info) };
    if started >= 0 {
        // SAFETY: goes with the call above, which succeeded.
        unsafe { CoUninitialize() };
    }
    answer == S_OK
}

/// The folders of the Bin, held if they are as Windows makes them.
fn hold_folders(root: &str, user: Option<&str>) -> Result<Found, NoBin> {
    let root = open_volume(root.as_ref()).map_err(|_| NoBin::Unknown)?;
    let found = Folders::hold(root, user).map_err(|_| NoBin::Unknown)?;
    if let (Found::Whole(folders), Some(user)) = (&found, user) {
        let sound = is_as_windows_makes_it(folders.entries(), user);
        if !sound.unwrap_or(false) {
            return Err(NoBin::Unknown);
        }
    }
    Ok(found)
}

/// The Bin of this volume for an open item, which is at `place` there. It makes nothing.
fn find(volume: BinVolume, item: &File, place: &[u16]) -> Result<(Bin, Found), NoBin> {
    let real = RealPlace::hold(item).ok_or(NoBin::Unknown)?;
    let account = current_user().map_err(|_| NoBin::Unknown)?;
    let capacity = volume.capacity(&account)?;
    let user = volume.user(&account);
    let found = hold_folders(&volume.root, user)?;
    // The letter, or the folder where the volume is mounted.
    let mount = real.path.len().saturating_sub(place.len());
    let inner = user.map_or(0, |user| user.len() + 1);
    let bin = Bin {
        volume,
        account,
        capacity,
        path: mount + folders::NAME.len() + 2 + inner,
        place: real,
    };
    Ok((bin, found))
}

/// Whether a place on a volume is the Bin of that volume, or in it.
fn is_in_a_bin(place: &[u16]) -> bool {
    let first = place.split(|&unit| unit == u16::from(b'\\')).nth(1);
    first.is_some_and(|name| is_a_bin(OsString::from_wide(name).as_encoded_bytes()))
}

/// Whether a folder at the root of a volume that has this name is the Bin.
pub(super) fn is_a_bin(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(folders::NAME.as_bytes())
}

/// The folders in which network disks keep what was deleted over the network: Synology,
/// UGREEN, TerraMaster and ASUSTOR, QNAP, Samba as TrueNAS sets it up, and Buffalo. Names that
/// somebody may give a folder of their own, as "Recycle Bin", are not here.
const OF_NETWORK_DISKS: [&str; 4] = ["#recycle", "@Recycle", ".recycle", "trashbox"];

/// Whether a folder with this name is taken for a Bin: that of Windows anywhere, and on a share
/// also those of network disks. On this computer they are ordinary folders. A folder inside a
/// recycle folder that a server shares under another name cannot be told.
pub(super) fn is_taken_for_a_bin(name: &[u8], shared: bool) -> bool {
    let of_network_disks = || {
        OF_NETWORK_DISKS
            .iter()
            .any(|bin| name.eq_ignore_ascii_case(bin.as_bytes()))
    };
    is_a_bin(name) || (shared && of_network_disks())
}

/// Whether one of the folders on the way to a place, or what is there, is taken for a Bin. On a
/// share a place starts with the name of the server, which is no folder, and then that of the share.
pub(super) fn is_below_a_bin(place: &[u16], shared: bool) -> bool {
    let names = place.split(|&unit| unit == u16::from(b'\\'));
    let mut names = names
        .filter(|name| !name.is_empty())
        .skip(usize::from(shared));
    names.any(|name| is_taken_for_a_bin(OsString::from_wide(name).as_encoded_bytes(), shared))
}

/// A Bin with something in it that is not known is one of which nothing can be told, not even that
/// the item is too large for it. `bin` are the characters of the path of its entries, up to their
/// name.
fn judge(
    capacity: u64,
    taken: Result<u64, NoBin>,
    bin: usize,
    content: &Content,
) -> Result<(), NoBin> {
    if content.cloud {
        return Err(NoBin::CloudOnly);
    }
    let taken = taken?;
    if !has_room(capacity, 0, content.size) {
        return Err(NoBin::TooLarge);
    }
    // With `\\?\` in front, without which Windows opens no path of this length, a separator and the
    // zero at the end.
    let path = content
        .longest
        .saturating_add((4 + bin + LONGEST_NAME + 2) as u64);
    if path > LONGEST_PATH as u64 {
        return Err(NoBin::PathTooLong);
    }
    if !has_room(capacity, taken, content.size) {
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
        let root = volume_of(item).ok_or(NoBin::Unknown)?;
        let asked = volume::query(root.clone()).map_err(|_| NoBin::Unknown)?;
        let per_user = has_a_bin(asked.kind, &asked.file_system)?;
        Ok(Self {
            root,
            total: asked.total,
            per_user,
        })
    }

    /// Whose folder its Bin has for this account, if it has one for each.
    fn user<'a>(&self, account: &'a str) -> Option<&'a str> {
        self.per_user.then_some(account)
    }

    /// Of its Bin for this account, as the settings are now.
    fn capacity(&self, account: &str) -> Result<u64, NoBin> {
        let settings = Settings::read(account, self.guid()).map_err(|_| NoBin::Unknown)?;
        settings.capacity(self.total)
    }

    /// With its braces.
    fn guid(&self) -> &str {
        let guid = self.root.trim_start_matches(VOLUME);
        guid.trim_end_matches('\\')
    }
}

const VOLUME: &str = r"\\?\Volume";

/// The volume that an open item is on, as [`volume_root`] names it.
fn volume_of(item: &File) -> Option<String> {
    let path = path_of(item, VOLUME_NAME_GUID).ok()?;
    volume_root(&String::from_utf16_lossy(&path))
}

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
