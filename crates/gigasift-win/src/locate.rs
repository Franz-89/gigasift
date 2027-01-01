//! From paths that a person typed to the folders to scan, and to the entries of their trees.
//!
//! A path is followed entry by entry, as far as its folder: every link on that way, so that what
//! is found is where it really lies. None leads to a server from this computer, or away from the
//! share that the path names. The folder found is then opened name by name, each within the one
//! before, and the entry at the end of the path within it, without following it: what is told
//! of it is what that handle and the listing of that folder agree on. The names are those of the
//! disk, and from here on they are compared byte for byte.
//!
//! What comes out is a name, not a proof: a program that exchanges entries and puts them back
//! within an instant can make another entry be listed under the typed path. So what lies there is
//! scanned afterwards, shown before anything is asked, and compared with that scan by
//! [`operate`](crate::act::operate).

use std::collections::HashSet;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf, Prefix};

use gigasift_actions::Kind;
use gigasift_core::tree::{NodeId, Tree};
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_READ_ATTRIBUTES,
};
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;

use crate::act::item::{self, FOLDER_ACCESS, Same, ask, link_data, place_of};
use crate::act::places::descend;
use crate::act::places::system::{
    Looked, collapsed, followed, is_absence, is_remote, names_volume, resolve_typed, same_name,
};
use crate::local::substitute_name;
use crate::relative::{SHARE_ALL, SHARE_FOLDER, open_at};
use crate::volume::{QuietErrors, mount_paths, volume_name};
use crate::walk::{
    Listing, Read, VolumeFacts, absolute, identity_of, os_name, verbatim, volume_facts,
};

/// Room for the listing of one entry, whose name has at most 255 characters.
const ONE_ENTRY_WORDS: usize = 128;

/// Why a path names nothing that can be chosen. It is the error inside the [`io::Error`] that
/// [`roots`] gives with such a path, unless it is one of Windows itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Nul,
    Wildcard,
    Device,
    /// A name ends in a dot or a space in a path not written in full. What acts says this: it
    /// would not act on the name written in full either.
    DotOrSpace,
    /// The root of a drive, share or volume.
    Root,
    /// A folder in which a volume is mounted.
    MountedVolume,
    /// The path is written as that of a folder, and names a file.
    NotAFolder,
    Nothing,
    LinkToServer,
    /// A link on a share that leads to another server or share, or to this computer.
    LinkOffShare,
    Unreadable,
    /// What was opened and what its folder lists cannot be told to be one.
    Unsure,
    /// A folder on the way was exchanged or moved while it was being read.
    Changed,
    NoMount,
    UnknownVolume,
}

impl Refusal {
    fn kind(self) -> io::ErrorKind {
        match self {
            Self::Nul
            | Self::Wildcard
            | Self::Device
            | Self::DotOrSpace
            | Self::Root
            | Self::MountedVolume => io::ErrorKind::InvalidInput,
            Self::NotAFolder => io::ErrorKind::NotADirectory,
            Self::Nothing => io::ErrorKind::NotFound,
            Self::Unreadable => io::ErrorKind::PermissionDenied,
            Self::LinkToServer
            | Self::LinkOffShare
            | Self::Unsure
            | Self::Changed
            | Self::NoMount
            | Self::UnknownVolume => io::ErrorKind::Other,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Nul => "a path cannot hold the character with the number zero",
            Self::Wildcard => {
                "Gigasift does not expand * or ?: give each file or folder by its full name"
            }
            Self::Device => "this is the name of a device, not of a file or folder",
            Self::DotOrSpace => {
                "a name ends in a dot or a space, which most of Windows drops and so finds another \
                 file: Gigasift does not remove or zip anything by such a name"
            }
            Self::Root => "the root of a drive or of a volume cannot be chosen",
            Self::MountedVolume => {
                "this is the root of a volume mounted in a folder, which cannot be chosen"
            }
            Self::NotAFolder => "this is a file, not a folder",
            Self::Nothing => "there is nothing by this path",
            Self::LinkToServer => "a link on the way leads to a server, which is not followed",
            Self::LinkOffShare => {
                "a link on the way leads to another server or share, or to this computer, \
                 which is not followed"
            }
            Self::Unreadable => "Windows does not let the way to it be read",
            Self::Unsure => "Windows does not tell for certain which entry this is",
            Self::Changed => "a folder on the way changed while it was being read",
            Self::NoMount => "its volume has no drive letter and is in no folder",
            Self::UnknownVolume => "Windows does not tell which volume it is on",
        })
    }
}

impl Error for Refusal {}

impl From<Refusal> for io::Error {
    fn from(why: Refusal) -> Self {
        io::Error::new(why.kind(), why)
    }
}

/// The items of one volume, and what to scan to act on them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// The nearest folder that holds all the items and is none of them, or the root of the
    /// volume for what lies directly there: the root of a tree can never be acted on.
    pub root: PathBuf,
    /// Spelled as `root` and the names on the disk, in the order they were given, each once.
    pub items: Vec<PathBuf>,
}

/// Where one item lies.
struct Spot {
    /// The root of its volume, ending in a separator.
    volume: OsString,
    /// From there to the item: never empty.
    names: Vec<OsString>,
    directory: bool,
}

#[derive(Default)]
struct Group {
    volume: OsString,
    items: Vec<Vec<OsString>>,
}

/// Finds what each path names, one [`Located`] for each volume, and apart the paths that name
/// nothing that can be chosen, each as it was given.
pub fn roots(paths: &[PathBuf]) -> (Vec<Located>, Vec<(PathBuf, io::Error)>) {
    let _quiet = QuietErrors::new();
    let mut groups: Vec<Group> = Vec::new();
    let mut seen = HashSet::new();
    let mut failed = Vec::new();
    for typed in paths {
        let Spot { volume, names, .. } = match spot(typed) {
            Ok(spot) => spot,
            Err(error) => {
                failed.push((typed.clone(), error));
                continue;
            }
        };
        // As many as the volumes and shares that were typed, which are few.
        let known = groups
            .iter()
            .position(|group| same_volume(&group.volume, &volume));
        let group = known.unwrap_or_else(|| {
            groups.push(Group {
                volume,
                items: Vec::new(),
            });
            groups.len() - 1
        });
        if seen.insert((group, names.clone())) {
            groups[group].items.push(names);
        }
    }
    (groups.into_iter().map(located).collect(), failed)
}

/// The entry of `tree` that is at `item`, whose names must be those of the tree byte for byte.
/// `None` also where more than one entry has them, as in a tree read while a folder was being
/// replaced.
pub fn node(tree: &Tree, item: &Path) -> Option<NodeId> {
    let root = tree.name(tree.root());
    let mut rest = item.as_os_str().as_encoded_bytes().strip_prefix(root)?;
    if rest.is_empty() {
        return Some(tree.root());
    }
    if !root.ends_with(b"\\") {
        rest = rest.strip_prefix(b"\\")?;
    }
    let below = descend(tree, rest.split(|&byte| byte == b'\\'));
    match below.nodes[..] {
        [node] if !below.doubled => Some(node),
        _ => None,
    }
}

fn located(group: Group) -> Located {
    let Group { mut volume, items } = group;
    let folder_of = |item: &Vec<OsString>| item.len() - 1;
    let mut shared = items.first().map_or(0, folder_of);
    for item in &items {
        let same = item.iter().zip(&items[0]).take(shared);
        shared = same
            .take(folder_of(item))
            .take_while(|(a, b)| a == b)
            .count();
    }
    let above = items.first().map_or(&[][..], |first| &first[..shared]);
    // A name that ends in a dot or a space, or that of a device, means something else unless
    // Windows is told to take it as it is.
    let plain = PathBuf::from(joined(&volume, above));
    if !absolute(&plain).is_ok_and(|read| read.as_os_str() == plain.as_os_str()) {
        volume = verbatim(Path::new(&volume));
    }
    Located {
        root: joined(&volume, above).into(),
        items: items
            .iter()
            .map(|names| joined(&volume, names).into())
            .collect(),
    }
}

/// By hand: `PathBuf::push` would let a name such as `C:` replace the path.
fn joined(volume: &OsStr, names: &[OsString]) -> OsString {
    let mut path = volume.to_os_string();
    for name in names {
        if !path.as_encoded_bytes().ends_with(b"\\") {
            path.push("\\");
        }
        path.push(name);
    }
    path
}

/// Servers and shares are the same in any case. Nothing else is.
fn same_volume(a: &OsStr, b: &OsStr) -> bool {
    let share = |volume: &OsStr| volume.as_encoded_bytes().starts_with(br"\\");
    a == b || share(a) && share(b) && same_name(a, b)
}

fn spot(typed: &Path) -> io::Result<Spot> {
    if typed.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(Refusal::Nul.into());
    }
    if has_wildcard(typed) {
        return Err(Refusal::Wildcard.into());
    }
    if loses_a_name(typed) {
        return Err(Refusal::DotOrSpace.into());
    }
    let full = collapsed(&absolute(typed)?);
    if let Some(Component::Prefix(prefix)) = full.components().next()
        && matches!(prefix.kind(), Prefix::DeviceNS(_))
    {
        return Err(Refusal::Device.into());
    }
    let spot = find(&full)?;
    // Windows takes `file\.` and `file\..` as the text says, but the one who wrote it meant a
    // folder.
    if let Some(before) = before_dots(typed) {
        let before = collapsed(&absolute(&before)?);
        if before.file_name().is_some() && !find(&before)?.directory {
            return Err(Refusal::NotAFolder.into());
        }
    }
    Ok(spot)
}

/// Whether Windows would take a name of the typed path for another one, without its last dots
/// and spaces: not so one written as `\\?\`, which is taken as it is.
pub fn loses_a_name(typed: &Path) -> bool {
    let mut components = typed.components();
    let in_full = matches!(
        typed.components().next(),
        Some(Component::Prefix(prefix)) if prefix.kind().is_verbatim()
            || matches!(prefix.kind(), Prefix::DeviceNS(_))
    );
    !in_full
        && components.any(|component| {
            matches!(component, Component::Normal(name)
                if matches!(name.as_encoded_bytes().last(), Some(b'.' | b' ')))
        })
}

/// What the separators, `.` and `..` at the end of a path are written after: `None` if there are
/// none, or nothing before them.
fn before_dots(typed: &Path) -> Option<PathBuf> {
    let written = typed.as_os_str().as_encoded_bytes();
    let mut rest = written;
    loop {
        rest = match rest {
            [head @ .., b'\\' | b'/']
            | [head @ .., b'\\' | b'/', b'.']
            | [head @ .., b'\\' | b'/', b'.', b'.'] => head,
            _ => break,
        };
    }
    (rest.len() < written.len() && !rest.is_empty()).then(|| os_name(rest).into())
}

fn find(full: &Path) -> io::Result<Spot> {
    let (Some(parent), Some(name)) = (full.parent(), full.file_name()) else {
        return Err(Refusal::Root.into());
    };
    // No entry has such a name: it is that of a stream of a file, of a drive, which would lead
    // away from here if it were put behind a folder, or one that stands for others.
    let odd = |component| {
        matches!(component, Component::Normal(name)
            if name.as_encoded_bytes().iter().any(|byte| b":<>\"".contains(byte)))
    };
    if full.components().any(odd) {
        return Err(Refusal::Nothing.into());
    }
    let real = match resolve_typed(parent) {
        Looked::Found { real, file: false } => real,
        Looked::Found { file: true, .. } | Looked::Absent => return Err(Refusal::Nothing.into()),
        Looked::Remote => {
            let why = if is_remote(full) {
                Refusal::LinkOffShare
            } else {
                Refusal::LinkToServer
            };
            return Err(why.into());
        }
        Looked::Blocked { .. } => return Err(Refusal::Unreadable.into()),
    };
    let volume = volume_root(&real)?;
    let mut top = PathBuf::new();
    let mut names = Vec::new();
    for component in real.components() {
        match component {
            Component::Normal(name) => names.push(name.to_os_string()),
            other => top.push(other),
        }
    }
    let folder = held(&top, &names)?;

    // Itself, never what it leads to.
    let entry = open_at(
        &folder,
        name,
        FILE_READ_ATTRIBUTES,
        SHARE_ALL,
        FILE_OPEN_NO_RECALL,
    )
    .map_err(absent)?;
    let listed = listed(&folder, name)?;
    let facts = volume_facts(&folder).map_err(|error| io::Error::other(error.to_string()))?;
    let mut place = place_of(&folder)?;
    item::descend(&mut place, &listed.name);
    // Most shares list no ids, and those of a share or of FAT are not relied on to stay.
    let listed_id = trusted_listing_id(&facts, listed.file_id);
    let named = || {
        let access = FILE_READ_ATTRIBUTES;
        open_at(
            &folder,
            &listed.name,
            access,
            SHARE_ALL,
            FILE_OPEN_NO_RECALL,
        )
        .map_err(absent)
    };
    // The place is by the name that was opened: of a file with several, the one that was typed.
    if !same_entry(listed_id, &entry, named)? || place_of(&entry)? != place {
        return Err(Refusal::Unsure.into());
    }

    // Such a folder stands for all that is on the other volume: taking it for a mere link would
    // be a surprise.
    if listed.tag == IO_REPARSE_TAG_MOUNT_POINT {
        let data = link_data(&entry, Kind::Link)?.unwrap_or_default();
        let Some((target, _)) = substitute_name(listed.tag, &data) else {
            return Err(Refusal::Unsure.into());
        };
        let target = PathBuf::from(OsString::from_wide(&target));
        if is_volume_root(&followed(&real, &target)) {
            return Err(Refusal::MountedVolume.into());
        }
    }
    names.push(listed.name);
    Ok(Spot {
        volume,
        names,
        directory: listed.attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
    })
}

/// Opens the folder that is reached from the root `top` of a volume or share by these names, one
/// within the other, so that no link and nothing else that takes the place of one on the way is
/// gone through. It cannot be renamed or removed while it is open.
fn held(top: &Path, names: &[OsString]) -> io::Result<File> {
    // Only the last one is listed: the others are asked no more than it takes to pass them.
    let access = |last| {
        if last {
            FOLDER_ACCESS
        } else {
            FILE_READ_ATTRIBUTES
        }
    };
    let mut folder = OpenOptions::new()
        .access_mode(access(names.is_empty()))
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL)
        .open(top)?;
    let mut place = place_of(&folder)?;
    for (at, name) in names.iter().enumerate() {
        let last = at + 1 == names.len();
        let share = if last { SHARE_FOLDER } else { SHARE_ALL };
        let opened = open_at(&folder, name, access(last), share, FILE_OPEN_NO_RECALL);
        folder = opened.map_err(absent)?;
        if ask(&folder)?.kind != Kind::Directory {
            return Err(Refusal::Changed.into());
        }
        item::descend(&mut place, name);
    }
    if place_of(&folder)? != place {
        return Err(Refusal::Changed.into());
    }
    Ok(folder)
}

/// What an open folder lists for `name`, in any case and also by a short name. The folder must
/// not have been listed through this handle before.
fn listed(folder: &File, name: &OsStr) -> io::Result<crate::walk::Entry> {
    let mut buffer = [0u64; ONE_ENTRY_WORDS];
    let mut listing = Listing::new(true);
    loop {
        match listing.read_named(folder, name, &mut buffer)? {
            Read::Entries(entries, 0) => {
                if let Some(entry) = entries.into_iter().next() {
                    return Ok(entry);
                }
            }
            Read::Entries(..) => return Err(Refusal::Unsure.into()),
            Read::IdsRefused => {}
            Read::End => return Err(Refusal::Nothing.into()),
        }
    }
}

/// The id of a listing, where it can be held against that of an opened file.
fn trusted_listing_id(facts: &VolumeFacts, listed: Option<[u8; 16]>) -> Option<[u8; 16]> {
    listed.filter(|_| facts.lasting_ids())
}

/// Whether what was opened is the entry listed: by the id the listing gave, or else by opening
/// what is listed while the first handle is still open. Within that moment even an id that does
/// not last tells one file from another.
fn same_entry(
    listed_id: Option<[u8; 16]>,
    opened: &File,
    named: impl FnOnce() -> io::Result<File>,
) -> io::Result<bool> {
    Ok(match listed_id {
        Some(id) => identity_of(opened).is_some_and(|found| found.id == id),
        None => Same::of(&named()?)? == Same::of(opened)?,
    })
}

fn absent(error: io::Error) -> io::Error {
    if is_absence(&error) {
        Refusal::Nothing.into()
    } else {
        error
    }
}

/// `*` or `?` in a path, but not the one in the mark of a verbatim path.
pub fn has_wildcard(typed: &Path) -> bool {
    let bytes = typed.as_os_str().as_encoded_bytes();
    let rest = match bytes {
        [b'\\' | b'/', b'\\' | b'/', b'?', b'\\' | b'/', rest @ ..] => rest,
        _ => bytes,
    };
    rest.iter().any(|byte| matches!(byte, b'*' | b'?'))
}

/// Whether a path, as a link gives it, is the root of a volume by the name of the volume.
fn is_volume_root(target: &Path) -> bool {
    let mut components = target.components();
    let volume = matches!(
        components.next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Verbatim(name) if names_volume(name))
    );
    volume && components.all(|component| component == Component::RootDir)
}

/// The root, as people write it, of the volume that a real path is on.
fn volume_root(real: &Path) -> io::Result<OsString> {
    let Some(Component::Prefix(prefix)) = real.components().next() else {
        return Err(Refusal::UnknownVolume.into());
    };
    match prefix.kind() {
        Prefix::VerbatimDisk(letter) | Prefix::Disk(letter) => {
            Ok(format!("{}:\\", char::from(letter).to_ascii_uppercase()).into())
        }
        Prefix::VerbatimUNC(server, share) | Prefix::UNC(server, share) => {
            let mut root = OsString::from(r"\\");
            root.push(server);
            root.push("\\");
            root.push(share);
            root.push("\\");
            Ok(root)
        }
        Prefix::Verbatim(name) if names_volume(name) => {
            let mut volume = prefix.as_os_str().to_os_string();
            volume.push("\\");
            let wide: Vec<u16> = volume.encode_wide().chain([0]).collect();
            let of_volume = |mount: &OsStr| {
                volume_name(mount).is_ok_and(|found| volume.eq_ignore_ascii_case(found))
            };
            chosen_mount(mount_paths(&wide), of_volume).ok_or_else(|| Refusal::NoMount.into())
        }
        _ => Err(Refusal::UnknownVolume.into()),
    }
}

/// A drive letter if the volume has one, or else a folder it is mounted in: the first that still
/// leads to the volume.
fn chosen_mount(mut mounts: Vec<OsString>, of_volume: impl Fn(&OsStr) -> bool) -> Option<OsString> {
    mounts.sort_by(|a, b| (a.len() > 3, a).cmp(&(b.len() > 3, b)));
    mounts.into_iter().find(|mount| of_volume(mount))
}

#[cfg(test)]
mod tests {
    use gigasift_core::record::{Flags, Link, Record};
    use gigasift_core::tree::TreeBuilder;

    use super::*;
    use crate::act::places::system::same_share;
    use crate::junction::junction;

    fn reason(error: &io::Error) -> Option<Refusal> {
        error.get_ref()?.downcast_ref().copied()
    }

    fn root_of(path: &str) -> io::Result<OsString> {
        volume_root(Path::new(path))
    }

    #[test]
    fn a_real_path_is_written_with_its_drive_or_share() {
        assert_eq!(root_of(r"\\?\c:\a\b").unwrap(), r"C:\");
        assert_eq!(
            root_of(r"\\?\UNC\Server\Share\a").unwrap(),
            r"\\Server\Share\"
        );
        assert!(root_of(r"\\?\GLOBALROOT\Device\x").is_err());
        assert!(root_of(r"relative\a").is_err());
        // No volume of this computer: nothing says where it is mounted.
        let error = root_of(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\a").unwrap_err();
        assert_eq!(reason(&error), Some(Refusal::NoMount), "{error}");
    }

    #[test]
    fn a_drive_letter_is_taken_before_a_folder_of_the_same_volume() {
        let chosen =
            |mounts: &[&str]| chosen_mount(mounts.iter().map(|&m| m.into()).collect(), |_| true);
        assert_eq!(chosen(&[r"C:\mnt\data\", r"E:\"]).unwrap(), r"E:\");
        assert_eq!(chosen(&[r"F:\", r"E:\"]).unwrap(), r"E:\");
        assert_eq!(chosen(&[r"C:\z\", r"C:\a\"]).unwrap(), r"C:\a\");
        assert_eq!(chosen(&[]), None);
    }

    #[test]
    fn a_mount_keeps_its_name_and_must_still_lead_to_its_volume() {
        // Half of a pair, which text does not keep, beside the name that it would become.
        let half = br"C:\".map(u16::from);
        let kept = OsString::from_wide(&[&half[..], &[0xD800, u16::from(b'\\')]].concat());
        let replaced = OsString::from("C:\\\u{FFFD}\\");
        let mounts = vec![replaced, kept.clone()];
        let chosen = chosen_mount(mounts.clone(), |mount| mount == kept);
        assert_eq!(chosen.as_ref(), Some(&kept));
        assert_eq!(chosen_mount(mounts, |_| false), None);
    }

    #[test]
    fn an_entry_is_the_one_opened_by_its_listed_id_or_else_by_opening_it() {
        let folder = tempfile::tempdir().unwrap();
        let [one, other] = ["one", "other"].map(|name| {
            let path = folder.path().join(name);
            std::fs::write(&path, name).unwrap();
            path
        });
        let open = |path: &Path| File::open(path).unwrap();
        let id = |path: &Path| identity_of(&open(path)).unwrap().id;
        let unasked = || -> io::Result<File> { panic!("the listing told an id") };
        assert!(same_entry(Some(id(&one)), &open(&one), unasked).unwrap());
        assert!(!same_entry(Some(id(&other)), &open(&one), unasked).unwrap());
        assert!(same_entry(None, &open(&one), || Ok(open(&one))).unwrap());
        assert!(!same_entry(None, &open(&one), || Ok(open(&other))).unwrap());
        let gone = || Err(io::ErrorKind::PermissionDenied.into());
        assert!(same_entry(None, &open(&one), gone).is_err());
    }

    #[test]
    fn a_name_that_ends_in_a_dot_or_a_space_is_taken_only_without_a_length_limit() {
        let folder = tempfile::tempdir().unwrap();
        let base = folder.path().display().to_string();
        let written = format!(r"\\?\{base}\old.");
        std::fs::create_dir(&written).unwrap();
        // The folder that Windows would read the other one as.
        std::fs::create_dir(folder.path().join("old")).unwrap();
        let refused = |typed: &str| spot(Path::new(typed)).err().and_then(|why| reason(&why));

        for typed in [
            format!(r"{base}\old."),
            format!(r"{base}\old "),
            format!(r"{base}\old.\a"),
            format!(r"{base}/old./a"),
            format!(r"{base}\...\old"),
            r"old.\a".to_owned(),
            r"\\server\share\a.\b".to_owned(),
        ] {
            assert_eq!(refused(&typed), Some(Refusal::DotOrSpace), "{typed}");
        }
        for typed in [
            written,
            format!(r"{base}\old\."),
            format!(r"{base}\old\..\old"),
        ] {
            assert_eq!(refused(&typed), None, "{typed}");
        }
        // What cmd leaves of "D:\folder\" in quotes.
        assert_eq!(refused(&format!("{base}\\old\"")), Some(Refusal::Nothing));
    }

    #[test]
    fn only_servers_and_shares_are_the_same_in_another_case() {
        let same = |a: &str, b: &str| same_volume(OsStr::new(a), OsStr::new(b));
        assert!(same(r"\\Server\Share\", r"\\SERVER\share\"));
        // As Windows compares names, which knows more letters than those of English.
        assert!(same(r"\\server\Équipe\", r"\\server\équipe\"));
        assert!(!same(r"\\server\share\", r"\\server\other\"));
        assert!(!same(r"C:\Mount\", r"C:\mount\"));
    }

    #[test]
    fn a_link_stays_on_its_share_in_whatever_case_it_names_it() {
        let same = |a: &str, b: &str| same_share(Path::new(a), Path::new(b));
        let share = r"\\?\UNC\localhost\Équipe\a";
        assert!(same(share, r"\\LOCALHOST\équipe\f"));
        assert!(!same(share, r"\\localhost\equipe\f"));
        assert!(!same(share, r"C:\f"));
    }

    #[test]
    fn the_ids_of_a_listing_count_only_where_they_stay_with_their_files() {
        let folder = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(folder.path()).unwrap();
        let listed = Some([1; 16]);
        let facts = |path: &Path| {
            let folder = held_to_list(path)?;
            Some(volume_facts(&folder).unwrap())
        };
        assert_eq!(trusted_listing_id(&facts(&real).unwrap(), listed), listed);
        // A share says that its files can have several names, and still gives no id to rely on.
        let text = real.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
        let shared = format!(r"\\localhost\{}${}", &text[..1], &text[2..]);
        let Some(facts) = facts(Path::new(&shared)) else {
            eprintln!("skipped: the administrative shares are not open to this user");
            return;
        };
        assert!(facts.remote && facts.hard_links);
        assert_eq!(trusted_listing_id(&facts, listed), None);
    }

    fn held_to_list(path: &Path) -> Option<File> {
        OpenOptions::new()
            .access_mode(FOLDER_ACCESS)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .ok()
    }

    #[test]
    fn a_folder_that_became_a_link_is_not_gone_through() {
        let folder = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(folder.path()).unwrap();
        std::fs::create_dir_all(real.join(r"target\sub")).unwrap();
        junction(&real.join("link"), &real.join("target"));
        let mut top = PathBuf::new();
        let mut names = Vec::new();
        for component in real.components() {
            match component {
                Component::Normal(name) => names.push(name.to_os_string()),
                other => top.push(other),
            }
        }
        names.push("link".into());
        for below in [None, Some("sub")] {
            names.extend(below.map(OsString::from));
            let error = held(&top, &names).unwrap_err();
            assert_eq!(reason(&error), Some(Refusal::Changed), "{error}");
        }
    }

    #[test]
    fn only_the_root_of_a_named_volume_is_a_mounted_volume() {
        assert!(is_volume_root(Path::new(r"\\?\Volume{1}\")));
        assert!(!is_volume_root(Path::new(r"\\?\Volume{1}\a")));
        assert!(!is_volume_root(Path::new(r"\\?\C:\")));
        assert!(!is_volume_root(Path::new(r"C:\a")));
    }

    #[test]
    fn a_name_that_two_entries_have_finds_none() {
        let mut tree = TreeBuilder::new(5, br"C:\");
        let mut add = |file_id, parent_id, name: &[u8]| {
            tree.add(&Record {
                file_id,
                links: &[Link { parent_id, name }],
                logical: 0,
                allocated: 0,
                modified: 0,
                flags: Flags::DIRECTORY,
            });
        };
        add(6, 5, b"twice");
        add(7, 5, b"twice");
        add(8, 5, b"once");
        add(9, 8, b"below");
        add(10, 6, b"report");
        let tree = tree.finish();
        assert_eq!(node(&tree, Path::new(r"C:\twice")), None);
        // Only one of the two folders has it, which does not say which one was meant.
        assert_eq!(node(&tree, Path::new(r"C:\twice\report")), None);
        let below = node(&tree, Path::new(r"C:\once\below")).unwrap();
        assert_eq!(tree.name(below), b"below");
        assert_eq!(node(&tree, Path::new(r"C:\")), Some(tree.root()));
        for other in [
            r"c:\once",
            r"C:\Once",
            r"C:\once\",
            r"C:\once\\below",
            r"D:\once",
        ] {
            assert_eq!(node(&tree, Path::new(other)), None, "{other}");
        }
    }
}
