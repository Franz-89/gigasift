//! The folders of the Bin on one volume: held in their place, closed to other users, and how much
//! is in them.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::mem;
use std::ops::ControlFlow;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use gigasift_actions::{Failure, NoBin};
use windows_sys::Wdk::Storage::FileSystem::{FILE_NON_DIRECTORY_FILE, FILE_OPEN_NO_RECALL};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, GetAce,
    GetKernelObjectSecurity, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
    OBJECT_INHERIT_ACE, SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ALL_ACCESS, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_SHARE_DELETE, FILE_SHARE_READ, READ_CONTROL,
};
use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;

use super::card::{Card, MOST_BYTES, Part, content_name};
use crate::act::hooks::{self, Step};
use crate::act::item::{FOLDER_ACCESS, Grip, SECOND, ask, basic_info, failure, list, now, refused};
use crate::relative::{SHARE_ALL, SHARE_FOLDER, open_at};
use crate::store::sid_text;
use crate::walk::{self, BUFFER_WORDS};

pub(super) const NAME: &str = "$RECYCLE.BIN";
const SYSTEM: &str = "S-1-5-18";
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// The folders of the Bin of a volume, each itself and no link. None can be renamed, moved or
/// removed while this exists.
#[derive(Debug)]
pub(super) struct Folders {
    /// From the root of the volume to the folder of the entries.
    around: Vec<File>,
}

/// What there is of the Bin of a volume.
#[derive(Debug)]
pub(super) enum Found {
    Whole(Folders),
    /// Something is missing. What is there, held like the rest.
    Part {
        around: Vec<File>,
    },
}

impl Found {
    pub(super) fn whole(&self) -> Option<&Folders> {
        match self {
            Self::Whole(folders) => Some(folders),
            Self::Part { .. } => None,
        }
    }

    /// Whether only the folder of the user is missing.
    pub(super) fn is_half(&self) -> bool {
        matches!(self, Self::Part { around } if around.len() == 2)
    }
}

impl Folders {
    /// Below the root of a volume. `user` is whose folder it is, on a volume that has one for
    /// each. An error if something else is in the place of any of them, where nobody would find an
    /// item again.
    pub(super) fn hold(root: File, user: Option<&str>) -> Result<Found, Failure> {
        let names = [Some(NAME), user];
        let mut around = vec![root];
        for name in names.into_iter().flatten() {
            let above = around.last().unwrap_or_else(|| unreachable!("the root"));
            let access = FOLDER_ACCESS | READ_CONTROL;
            let opened = open_at(
                above,
                OsStr::new(name),
                access,
                SHARE_FOLDER,
                FILE_OPEN_NO_RECALL,
            );
            let folder = match opened {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Ok(Found::Part { around });
                }
                opened => opened.map_err(failure)?,
            };
            let attributes = basic_info(&folder).map_err(failure)?;
            let kind = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
            if attributes.FileAttributes & kind != FILE_ATTRIBUTE_DIRECTORY {
                return Err(refused("something else is in the place of the Bin"));
            }
            around.push(folder);
        }
        Ok(Found::Whole(Self { around }))
    }

    /// The root of the volume.
    pub(super) fn root(&self) -> &File {
        self.around
            .first()
            .unwrap_or_else(|| unreachable!("the root"))
    }

    /// The folder with the entries.
    pub(super) fn entries(&self) -> &File {
        self.around
            .last()
            .unwrap_or_else(|| unreachable!("the root"))
    }

    pub(super) fn into_around(self) -> Vec<File> {
        self.around
    }
}

/// Whether something in the open folder has this name, in whatever case: the disk itself is asked.
/// An error if that is not told, as by a folder that became a link. What is marked for deletion and
/// still open answers "access denied".
pub(super) fn is_taken(folder: &File, name: &OsStr) -> io::Result<bool> {
    let Grip { access, share } = Grip::ASKING;
    match open_at(folder, name, access, share, FILE_OPEN_NO_RECALL) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether surely nothing in the open folder has this name.
pub(super) fn is_free(folder: &File, name: &OsStr) -> bool {
    is_taken(folder, name).is_ok_and(|taken| !taken)
}

/// An access list, if it only lets somebody in.
#[derive(PartialEq, Eq, Debug)]
struct Access {
    /// Those of its flags that say what it takes from the folder around.
    inheritance: u16,
    entries: Vec<Allowed>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Allowed {
    /// The security id.
    who: String,
    mask: u32,
    flags: u32,
}

/// Whether the access list of this folder is the one that Windows gives the folder of a user in
/// the Bin. Of one with any other it shows and restores nothing.
pub(super) fn is_as_windows_makes_it(folder: &File, user: &str) -> io::Result<bool> {
    let expected = [ADMINISTRATORS, SYSTEM, user].map(|who| Allowed {
        who: who.to_string(),
        mask: FILE_ALL_ACCESS,
        flags: OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
    });
    let mut expected = Vec::from(expected);
    expected.sort();
    let found = access_of(folder)?.map(|mut access| {
        access.entries.sort();
        access
    });
    let expected = Access {
        inheritance: SE_DACL_PROTECTED,
        entries: expected,
    };
    Ok(found == Some(expected))
}

/// As it is on the disk: other calls work out again what is inherited from the folder around.
/// `None` for one that is missing, is too long to be the right one or has entries of other kinds.
fn access_of(folder: &File) -> io::Result<Option<Access>> {
    /// `ERROR_INSUFFICIENT_BUFFER`
    const TOO_LONG: i32 = 122;
    // Aligned for a descriptor.
    let mut buffer = [0u64; 512];
    let descriptor = buffer.as_mut_ptr().cast();
    let mut needed = 0;
    // SAFETY: the handle may read its access list and `buffer` is writable for the size passed.
    let read = unsafe {
        GetKernelObjectSecurity(
            folder.as_raw_handle(),
            DACL_SECURITY_INFORMATION,
            descriptor,
            mem::size_of_val(&buffer) as u32,
            &mut needed,
        )
    };
    if read == 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(TOO_LONG) => Ok(None),
            _ => Err(error),
        };
    }
    let (mut control, mut revision) = (0, 0);
    let (mut present, mut defaulted) = (0, 0);
    let mut acl = ptr::null_mut();
    // SAFETY: Windows has just written a descriptor there, and every output is writable.
    let told = unsafe {
        GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0
            && GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted) != 0
    };
    if !told {
        return Err(io::Error::last_os_error());
    }
    // Without a list everybody is let in.
    if present == 0 || acl.is_null() {
        return Ok(None);
    }
    // SAFETY: the list lies in the descriptor, which `buffer` still holds.
    let count = unsafe { (*acl).AceCount };
    let mut entries = Vec::new();
    for index in 0..u32::from(count) {
        let mut entry = ptr::null_mut();
        // SAFETY: the list is valid and `entry` is writable.
        if unsafe { GetAce(acl, index, &mut entry) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: every kind of entry starts with this header.
        let header = unsafe { *entry.cast::<ACE_HEADER>() };
        if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE {
            return Ok(None);
        }
        let entry: *const ACCESS_ALLOWED_ACE = entry.cast_const().cast();
        // SAFETY: an entry of this kind has a mask, and a security id from `SidStart` on.
        let (mask, who) = unsafe {
            let who = (&raw const (*entry).SidStart).cast_mut().cast();
            ((*entry).Mask, sid_text(who)?)
        };
        entries.push(Allowed {
            who,
            mask,
            flags: header.AceFlags.into(),
        });
    }
    let inheritance = SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ;
    Ok(Some(Access {
        inheritance: control & inheritance,
        entries,
    }))
}

/// The cards that were read before, so that putting thousands of items in the Bin one by one does
/// not read thousands of cards each time.
///
/// Nothing is taken as still true: the folder is listed each time, and the size in a card counts
/// again only if the listing still has that very file, by its id, with the same length and the
/// same dates of its last write and last change, down to a ten-millionth of a second. The date of
/// the last change is one that no program sets by accident. Where the disk has no lasting ids or
/// no such date every card is read each time.
///
/// The folder tells late of what is written to a card that is still open, and never of what is
/// written by another name of it. So a card counts again only if nobody could write to it while it
/// was read, and it was then all that the folder said. What is written later in one of these ways
/// goes unnoticed, in the first until it is closed: looking at every card for it would take half
/// as long as reading them all. Only this user, administrators and the system can do it.
#[derive(Default)]
pub(in crate::act) struct Cards(HashMap<[u8; 16], Known>);

#[derive(Clone, Copy)]
struct Known {
    logical: u64,
    written: i64,
    changed: i64,
    /// What the card says.
    size: u64,
}

impl Cards {
    /// The room taken in the Bin: the sum of what the cards say whose content is there. Restoring
    /// an item leaves its card. A card with its content that says nothing makes the sum unknown.
    ///
    /// `lasting` says whether the ids of the volume are.
    pub(super) fn add_up(&mut self, folder: &File, lasting: bool) -> Result<u64, NoBin> {
        // Somebody may be emptying the Bin.
        for _ in 0..3 {
            if let Some(sum) = self.try_add_up(folder, lasting)? {
                return Ok(sum);
            }
        }
        Err(NoBin::Unknown)
    }

    /// `None` if a card went away meanwhile.
    fn try_add_up(&mut self, folder: &File, lasting: bool) -> Result<Option<u64>, NoBin> {
        let mut cards = Vec::new();
        let mut contents = HashSet::new();
        let mut buffer = vec![0u64; BUFFER_WORDS];
        let listed = list(folder, &mut buffer, &mut |entry| {
            match Part::of(&entry.name) {
                Some(Part::Card(rest)) => cards.push((rest, entry)),
                Some(Part::Content(rest)) => _ = contents.insert(rest),
                None => {}
            }
            Ok(ControlFlow::Continue(()))
        });
        _ = listed.map_err(|_| NoBin::Unknown)?;
        hooks::reached(Step::BinListed);
        // Most have one by the very same name. The others are asked about one by one.
        cards.retain(|(rest, _)| contents.contains(rest) || !is_free(folder, &content_name(rest)));

        // Only what is still there is kept.
        let mut known = HashMap::with_capacity(cards.len());
        let mut sum = 0u64;
        for (_, entry) in &cards {
            let asked = now();
            let mut id = entry.file_id.filter(|_| lasting);
            let before = id.and_then(|id| self.0.get(&id).copied());
            let before = before.filter(|before| {
                (before.logical, before.written, before.changed)
                    == (entry.logical, entry.written, entry.changed)
            });
            let size = match before {
                Some(before) => before.size,
                None => match read_card(folder, entry) {
                    Ok((size, as_listed)) => {
                        id = id.filter(|_| as_listed);
                        size.ok_or(NoBin::Unknown)?
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(_) => return Err(NoBin::Unknown),
                },
            };
            sum = sum.saturating_add(size);
            // One written a moment ago could be written again within the same step of the clock.
            let last = entry.written.max(entry.changed);
            let settled = entry.changed != 0 && last < asked.saturating_sub(SECOND / 10);
            if let Some(id) = id.filter(|_| settled) {
                known.insert(
                    id,
                    Known {
                        logical: entry.logical,
                        written: entry.written,
                        changed: entry.changed,
                        size,
                    },
                );
            }
        }
        self.0 = known;
        Ok(Some(sum))
    }
}

/// The size that a card says, `None` if it is none that is known, and whether it is the file that
/// was listed, as it was listed, with nobody who could write to it meanwhile.
fn read_card(folder: &File, entry: &walk::Entry) -> io::Result<(Option<u64>, bool)> {
    let options = FILE_NON_DIRECTORY_FILE | FILE_OPEN_NO_RECALL;
    let open = |share| open_at(folder, &entry.name, FILE_GENERIC_READ, share, options);
    let (mut card, alone) = match open(FILE_SHARE_READ | FILE_SHARE_DELETE) {
        // What it says now counts, but only now.
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
            (open(SHARE_ALL)?, false)
        }
        card => (card?, true),
    };
    let told = ask(&card)?;
    let dates = basic_info(&card)?;
    let as_listed = told.identity.map(|identity| identity.id) == entry.file_id
        && (told.logical, dates.LastWriteTime, dates.ChangeTime)
            == (entry.logical, entry.written, entry.changed);
    let mut bytes = Vec::new();
    card.by_ref().take(MOST_BYTES + 1).read_to_end(&mut bytes)?;
    let size = Card::parse(&bytes).map(|card| card.size);
    Ok((size, alone && as_listed))
}

#[cfg(test)]
pub(super) mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::{Seek, SeekFrom, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use std::time::{Duration, Instant, SystemTime};

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SetFileSecurityW;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    use super::super::card::tests::{card, old_bytes};
    use super::*;
    use crate::junction::turn_into_junction;
    use crate::setup::make_old;
    use crate::store::current_user;

    const USER: &str = "S-1-5-21-1-2-3-1001";

    /// That of `tempfile`, but a test that leaves its folder behind fails. Whatever holds something
    /// in it must be dropped first.
    pub struct TempDir(Option<tempfile::TempDir>);

    impl TempDir {
        pub fn new() -> io::Result<Self> {
            tempfile::TempDir::new().map(|folder| Self(Some(folder)))
        }

        pub fn path(&self) -> &Path {
            self.0.as_ref().unwrap().path()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let path = self.path().to_path_buf();
            let Err(error) = self.0.take().unwrap().close() else {
                return;
            };
            let told = format!("{} was not removed: {error}", path.display());
            // A second panic would end all the tests.
            match std::thread::panicking() {
                true => eprintln!("{told}"),
                false => panic!("{told}"),
            }
        }
    }

    /// As a volume has them, but in a temporary folder.
    pub fn with_folders(user: &str) -> TempDir {
        let root = TempDir::new().unwrap();
        fs::create_dir_all(root.path().join(NAME).join(user)).unwrap();
        root
    }

    pub fn open_folder(path: &Path) -> File {
        OpenOptions::new()
            .access_mode(FOLDER_ACCESS | READ_CONTROL)
            .share_mode(SHARE_FOLDER)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap()
    }

    /// Gives a folder this access list as it is.
    pub fn set_access(folder: &Path, rights: &str) {
        let wide = |text: &OsStr| text.encode_wide().chain([0]).collect::<Vec<u16>>();
        let mut descriptor = ptr::null_mut();
        // SAFETY: the names are null-terminated; the descriptor that Windows allocates is freed
        // once used.
        unsafe {
            let made = ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(rights.as_ref()).as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            );
            assert_ne!(made, 0, "{rights}");
            let path = wide(folder.as_os_str());
            let set = SetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, descriptor);
            assert_ne!(set, 0, "{rights}: {}", io::Error::last_os_error());
            LocalFree(descriptor);
        }
    }

    /// `None` if not all of it is there.
    pub fn hold(root: &TempDir, user: Option<&str>) -> Result<Option<Folders>, Failure> {
        let found = Folders::hold(open_folder(root.path()), user)?;
        Ok(match found {
            Found::Whole(folders) => Some(folders),
            Found::Part { .. } => None,
        })
    }

    #[test]
    fn the_folders_of_the_bin_are_held_in_their_place() {
        let root = with_folders(USER);
        let outer = root.path().join(NAME);
        let user = outer.join(USER);
        let away = root.path().join("away");
        let both = hold(&root, Some(USER)).unwrap().unwrap();
        assert_eq!(both.around.len(), 3);
        for folder in [&outer, &user] {
            assert!(fs::rename(folder, &away).is_err());
        }
        // What is in it can still change, as Windows goes on using it.
        fs::write(user.join("new"), "").unwrap();
        let mut names = Vec::new();
        let mut buffer = vec![0u64; BUFFER_WORDS];
        let listed = list(both.entries(), &mut buffer, &mut |entry| {
            names.push(entry.name);
            Ok(ControlFlow::Continue(()))
        });
        assert!(listed.is_ok());
        assert_eq!(names, ["new"]);
        drop(both);

        let one = hold(&root, None).unwrap().unwrap();
        assert_eq!(one.into_around().len(), 2);
        fs::rename(&user, &away).unwrap();
        assert!(hold(&root, Some(USER)).unwrap().is_none());
        fs::remove_dir(&outer).unwrap();
        assert!(hold(&root, Some(USER)).unwrap().is_none());
        assert!(hold(&root, None).unwrap().is_none());
    }

    #[test]
    fn nothing_else_is_taken_for_a_folder_of_the_bin() {
        for name in [NAME.to_string(), format!(r"{NAME}\{USER}")] {
            let root = with_folders(USER);
            let path = root.path().join(&name);
            let elsewhere = root.path().join("elsewhere");
            fs::create_dir_all(elsewhere.join(USER)).unwrap();
            fs::remove_dir_all(&path).unwrap();
            fs::write(&path, "").unwrap();
            assert!(hold(&root, Some(USER)).is_err(), "a file as {name}");
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            turn_into_junction(&path, &elsewhere);
            assert!(hold(&root, Some(USER)).is_err(), "a junction as {name}");
        }
    }

    #[test]
    fn only_the_access_that_windows_gives_is_sound() {
        let user = current_user().unwrap();
        let root = with_folders(&user);
        let path = root.path().join(NAME).join(&user);
        let folder = open_folder(&path);
        let sound = |rights: &str| {
            set_access(&path, rights);
            let told = is_as_windows_makes_it(&folder, &user);
            // So that it can be removed, wherever the test ends.
            set_access(&path, &format!("D:(A;OICI;FA;;;{user})"));
            told.unwrap()
        };
        let entry = |who: &str| format!("(A;OICI;FA;;;{who})");
        let [admins, system, own] = ["BA", "SY", &user].map(entry);
        for order in [
            [&admins, &system, &own],
            [&own, &admins, &system],
            [&system, &own, &admins],
        ] {
            let list = order.map(String::as_str).concat();
            assert!(sound(&format!("D:P{list}")), "{list}");
        }
        let right = format!("{admins}{system}{own}");
        let most = format!("{system}{own}");
        for list in [
            // Not protected from what the folder around gives.
            format!("D:{right}"),
            format!("D:PARAI{right}"),
            format!("D:P{right}(A;OICI;FA;;;WD)"),
            format!("D:P{right}(A;OICI;FR;;;BU)"),
            format!("D:P{right}(A;OICI;FR;;;{user})"),
            format!("D:P(D;OICI;FA;;;BG){right}"),
            format!("D:P{admins}{own}"),
            format!("D:P(D;OICI;FA;;;SY){admins}{own}"),
            format!("D:P{most}(A;OICI;FA;;;BU)"),
            format!("D:P{most}(A;OICI;0x1301bf;;;BA)"),
            format!("D:P{most}(A;CI;FA;;;BA)"),
            format!("D:P{most}(A;OICIIO;FA;;;BA)"),
            // Closed to all, though the owner may still change that.
            "D:P".to_string(),
            "D:NO_ACCESS_CONTROL".to_string(),
        ] {
            assert!(!sound(&list), "{list}");
        }
        // Longer than there is room for.
        let many: String = (1..150)
            .map(|n| format!("(A;OICI;FA;;;S-1-5-21-1-2-3-{n})"))
            .collect();
        assert!(!sound(&format!("D:P{right}{many}")));
        set_access(&path, &format!("D:P{right}"));
        assert!(is_as_windows_makes_it(&folder, &user).unwrap());
        assert!(!is_as_windows_makes_it(&folder, USER).unwrap());
    }

    /// A folder with entries of the Bin.
    struct Entries {
        folder: TempDir,
        cards: Cards,
    }

    impl Entries {
        fn new() -> Self {
            Self {
                folder: TempDir::new().unwrap(),
                cards: Cards::default(),
            }
        }

        fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
            let path = self.folder.path().join(name);
            fs::write(&path, bytes).unwrap();
        }

        /// An entry with a card that says `size`.
        fn add(&self, name: &str, size: u64) {
            self.write(
                &format!("$I{name}"),
                card(r"C:\a", size).to_bytes().unwrap(),
            );
            self.write(&format!("$R{name}"), "content");
        }

        fn sum(&mut self) -> Result<u64, NoBin> {
            self.sum_where(true)
        }

        fn sum_where(&mut self, lasting: bool) -> Result<u64, NoBin> {
            let folder = open_folder(self.folder.path());
            self.cards.add_up(&folder, lasting)
        }

        /// Nobody else can open the card while the answer exists.
        fn lock(&self, name: &str) -> File {
            OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(self.folder.path().join(name))
                .unwrap()
        }

        /// Long enough for the dates of what was written to be told from later ones.
        fn wait(&self) {
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    #[test]
    fn the_room_taken_is_what_the_cards_with_a_content_say() {
        let mut entries = Entries::new();
        assert_eq!(entries.sum(), Ok(0));
        entries.write("desktop.ini", "");
        entries.add("AAAAAA.txt", 1_000);
        entries.add("BBBBBB", 20);
        entries.write("$ICCCCCC.txt", old_bytes(&card(r"C:\old", 300)));
        fs::create_dir(entries.folder.path().join("$RCCCCCC.txt")).unwrap();
        assert_eq!(entries.sum(), Ok(1_320));
        // Restored, and one of another version, which says nothing without a content.
        entries.write("$IDDDDDD.txt", card(r"C:\b", 5_000).to_bytes().unwrap());
        entries.write("$IEEEEEE.txt", [3; 100]);
        // What no card tells of is not counted: Windows does not see it either.
        entries.write("$RFFFFFF.txt", "content");
        assert_eq!(entries.sum(), Ok(1_320));
        // In whatever case the two are, also of letters that English does not have.
        entries.write("$rdddddd.TXT", "content");
        assert_eq!(entries.sum(), Ok(6_320));
        entries.write("$iHHHHHH.\u{e9}", card(r"C:\b", 200).to_bytes().unwrap());
        assert_eq!(entries.sum(), Ok(6_320));
        entries.write("$RHHHHHH.\u{c9}", "content");
        assert_eq!(entries.sum(), Ok(6_520));
        // This disk takes these for two letters, though a text in capitals has one for both.
        entries.write("$IJJJJJJ.\u{131}", card(r"C:\b", 1).to_bytes().unwrap());
        entries.write("$RJJJJJJ.I", "content");
        assert_eq!(entries.sum(), Ok(6_520));
        entries.add("GGGGGG", u64::MAX);
        assert_eq!(entries.sum(), Ok(u64::MAX));
    }

    #[test]
    fn a_card_that_cannot_be_read_makes_the_room_unknown() {
        let good = card(r"C:\a", 5).to_bytes().unwrap();
        let mut newer = good.clone();
        newer[0] = 3;
        let longer = [&good[..], &[0; 2]].concat();
        let huge = vec![0; MOST_BYTES as usize + 1];
        for bytes in [&[][..], &newer, &longer, &good[..30], &huge] {
            for lasting in [true, false] {
                let mut entries = Entries::new();
                entries.add("AAAAAA", 5);
                entries.add("BBBBBB", 5);
                assert_eq!(entries.sum_where(lasting), Ok(10));
                entries.write("$IBBBBBB", bytes);
                let sum = entries.sum_where(lasting);
                assert_eq!(sum, Err(NoBin::Unknown), "{} bytes", bytes.len());
                fs::remove_file(entries.folder.path().join("$RBBBBBB")).unwrap();
                assert_eq!(entries.sum_where(lasting), Ok(5));
            }
        }
        let mut entries = Entries::new();
        entries.add("AAAAAA", 5);
        let locked = entries.lock("$IAAAAAA");
        assert_eq!(entries.sum(), Err(NoBin::Unknown));
        drop(locked);
        assert_eq!(entries.sum(), Ok(5));
        // A folder where a card should be.
        fs::remove_file(entries.folder.path().join("$IAAAAAA")).unwrap();
        fs::create_dir(entries.folder.path().join("$IAAAAAA")).unwrap();
        assert_eq!(entries.sum(), Err(NoBin::Unknown));
    }

    /// A card that nobody can open shows whether it is read.
    #[test]
    fn only_cards_that_are_new_or_changed_are_read_again() {
        let mut entries = Entries::new();
        entries.add("AAAAAA", 100);
        entries.add("BBBBBB", 20);
        entries.wait();
        assert_eq!(entries.sum(), Ok(120));
        let first = entries.lock("$IAAAAAA");
        assert_eq!(entries.sum(), Ok(120));
        entries.add("CCCCCC", 3);
        assert_eq!(entries.sum(), Ok(123));
        // Without ids that last nothing that was read before counts.
        assert_eq!(entries.sum_where(false), Err(NoBin::Unknown));
        drop(first);
        assert_eq!(entries.sum_where(false), Ok(123));
        assert!(entries.cards.0.is_empty());
        assert_eq!(entries.sum(), Ok(123));

        // Written again with the same length, also with the date put back.
        entries.write("$IBBBBBB", card(r"C:\a", 50).to_bytes().unwrap());
        assert_eq!(entries.sum(), Ok(153));
        let path = entries.folder.path().join("$IBBBBBB");
        let date = fs::metadata(&path).unwrap().modified().unwrap();
        entries.wait();
        assert_eq!(entries.sum(), Ok(153));
        entries.write("$IBBBBBB", card(r"C:\a", 70).to_bytes().unwrap());
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(date).unwrap();
        drop(file);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), date);
        assert_eq!(entries.sum(), Ok(173));

        // Another file with the same name, length and date.
        entries.wait();
        assert_eq!(entries.sum(), Ok(173));
        fs::remove_file(&path).unwrap();
        entries.write("$IBBBBBB", card(r"C:\a", 90).to_bytes().unwrap());
        assert_eq!(entries.sum(), Ok(193));
        fs::remove_file(entries.folder.path().join("$RBBBBBB")).unwrap();
        assert_eq!(entries.sum(), Ok(103));
    }

    /// Two writes in one step of the clock have the same dates.
    #[test]
    fn a_card_written_a_moment_ago_is_not_remembered() {
        let mut entries = Entries::new();
        entries.add("AAAAAA", 100);
        let path = entries.folder.path().join("$IAAAAAA");
        let ahead = SystemTime::now() + Duration::from_secs(3_600);
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(ahead).unwrap();
        drop(file);
        assert_eq!(entries.sum(), Ok(100));
        assert!(entries.cards.0.is_empty());
        make_old(&path);
        entries.wait();
        assert_eq!(entries.sum(), Ok(100));
        assert_eq!(entries.cards.0.len(), 1);
    }

    /// Opens a card to write in it, and hinders nobody.
    fn writer(entries: &Entries, name: &str) -> File {
        let path = entries.folder.path().join(name);
        OpenOptions::new().write(true).open(path).unwrap()
    }

    /// Says another size in an open card.
    fn say(card: &mut File, size: u64) {
        card.seek(SeekFrom::Start(8)).unwrap();
        card.write_all(&size.to_le_bytes()).unwrap();
    }

    #[test]
    fn a_card_that_somebody_may_be_writing_is_not_remembered() {
        let mut entries = Entries::new();
        entries.add("AAAAAA", 100);
        entries.wait();
        let mut open = writer(&entries, "$IAAAAAA");
        assert_eq!(entries.sum(), Ok(100));
        assert!(entries.cards.0.is_empty());
        say(&mut open, 300);
        assert_eq!(entries.sum(), Ok(300));
        drop(open);
        entries.wait();
        assert_eq!(entries.sum(), Ok(300));
        assert_eq!(entries.cards.0.len(), 1);
    }

    /// While it is open the folder goes on telling the old dates.
    #[test]
    fn a_card_that_was_written_once_it_was_read_is_read_again() {
        let mut entries = Entries::new();
        entries.add("AAAAAA", 100);
        entries.wait();
        assert_eq!(entries.sum(), Ok(100));
        assert_eq!(entries.cards.0.len(), 1);
        let mut open = writer(&entries, "$IAAAAAA");
        say(&mut open, 300);
        drop(open);
        assert_eq!(entries.sum(), Ok(300));
    }

    /// Another card comes under the name between the listing and the look at it.
    #[test]
    fn a_card_is_remembered_only_as_the_file_that_was_read() {
        let mut entries = Entries::new();
        entries.add("AAAAAA", 100);
        entries.write("other", card(r"C:\a", 300).to_bytes().unwrap());
        entries.wait();
        let folder = entries.folder.path().to_path_buf();
        hooks::at(Step::BinListed, move || {
            fs::rename(folder.join("other"), folder.join("$IAAAAAA")).unwrap();
        });
        assert_eq!(entries.sum(), Ok(300));
        assert!(entries.cards.0.is_empty());
    }

    #[test]
    #[ignore = "a measurement"]
    fn ten_thousand_cards() {
        let mut entries = Entries::new();
        for number in 0..10_000 {
            entries.add(&format!("{number:06}.txt"), 1);
        }
        entries.wait();
        for what in ["first", "again", "again", "again"] {
            let start = Instant::now();
            assert_eq!(entries.sum(), Ok(10_000));
            println!("{what}: {:?}", start.elapsed());
        }
        for _ in 0..2 {
            let start = Instant::now();
            assert_eq!(entries.sum_where(false), Ok(10_000));
            println!("without remembering: {:?}", start.elapsed());
        }
        for number in 0..10_000 {
            let content = format!("$R{number:06}.txt");
            fs::remove_file(entries.folder.path().join(content)).unwrap();
        }
        let start = Instant::now();
        assert_eq!(entries.sum(), Ok(0));
        println!("all restored: {:?}", start.elapsed());
    }
}
