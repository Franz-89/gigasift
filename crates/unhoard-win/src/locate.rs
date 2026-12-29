//! From paths that a person typed to the folders to scan, and to the entries of their trees.
//!
//! A path is followed entry by entry, as far as its folder: every link on that way, so that what
//! is found is where it really lies, and none to a server unless the path itself names one. The
//! entry at its end is not followed. The names are those that the disk lists, and from here on
//! they are compared byte for byte.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};

use unhoard_core::tree::{NodeId, Tree};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

use crate::act::places::descend;
use crate::act::places::system::{
    self, Looked, collapsed, followed, is_absence, is_remote, resolve,
};
use crate::volume::{QuietErrors, mount_points};
use crate::walk::{absolute, verbatim};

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
    let mut by_volume = HashMap::new();
    let mut seen = HashSet::new();
    let mut failed = Vec::new();
    for typed in paths {
        let Spot { volume, names } = match spot(typed) {
            Ok(spot) => spot,
            Err(error) => {
                failed.push((typed.clone(), error));
                continue;
            }
        };
        let group = *by_volume.entry(volume.clone()).or_insert_with(|| {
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
    match descend(tree, rest.split(|&byte| byte == b'\\')).nodes[..] {
        [node] => Some(node),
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

fn spot(typed: &Path) -> io::Result<Spot> {
    if has_wildcard(typed) {
        return Err(invalid(
            "Unhoard does not expand * or ?: give each file or folder by its full name",
        ));
    }
    let full = collapsed(&absolute(typed)?);
    if let Some(Component::Prefix(prefix)) = full.components().next()
        && matches!(prefix.kind(), Prefix::DeviceNS(_))
    {
        return Err(invalid(
            "this is the name of a device, not of a file or folder",
        ));
    }
    let (Some(parent), Some(name)) = (full.parent(), full.file_name()) else {
        return Err(invalid(
            "the root of a drive or of a volume cannot be chosen",
        ));
    };
    // No entry has such a name: it is that of a stream of a file, or of a drive, which would
    // lead away from here if it were put behind a folder.
    let colon = |component| matches!(component, Component::Normal(name) if name.as_encoded_bytes().contains(&b':'));
    if full.components().any(colon) {
        return Err(nothing_there());
    }
    let folder = match resolve(parent, !is_remote(&full)).looked {
        Looked::Found { real, file: false } => real,
        Looked::Found { file: true, .. } | Looked::Absent => return Err(nothing_there()),
        Looked::Remote => {
            return Err(io::Error::other(
                "a link on the way leads to a server, which is not followed",
            ));
        }
        Looked::Blocked { .. } => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Windows does not let the way to it be read",
            ));
        }
    };
    let mut names: Vec<OsString> = folder
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_os_string()),
            _ => None,
        })
        .collect();
    let volume = volume_root(&folder)?;

    let at = PathBuf::from(joined(folder.as_os_str(), &[name.to_os_string()]));
    let entry = system::entry(&at).map_err(|error| {
        if is_absence(&error) {
            nothing_there()
        } else {
            error
        }
    })?;
    // Such a folder stands for all that is on the other volume: taking it for a mere link would
    // be a surprise.
    if entry.link && is_volume_root(&followed(&folder, &fs::read_link(&at)?)) {
        return Err(invalid(
            "this is the root of a volume mounted in a folder, which cannot be chosen",
        ));
    }
    let written = typed.as_os_str().as_encoded_bytes();
    if matches!(written.last(), Some(b'\\' | b'/'))
        && entry.attributes & FILE_ATTRIBUTE_DIRECTORY == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "this is a file, not a folder",
        ));
    }
    names.push(entry.name);
    Ok(Spot { volume, names })
}

/// `*` or `?` in a path, but not the one in the mark of a verbatim path.
fn has_wildcard(typed: &Path) -> bool {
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

fn names_volume(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b"Volume{")
}

/// The root, as people write it, of the volume that a real path is on.
fn volume_root(real: &Path) -> io::Result<OsString> {
    let Some(Component::Prefix(prefix)) = real.components().next() else {
        return Err(unknown_volume());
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
            let wide: Vec<u16> = volume.to_string_lossy().encode_utf16().chain([0]).collect();
            chosen_mount(mount_points(&wide))
                .map(OsString::from)
                .ok_or_else(|| {
                    io::Error::other("its volume has no drive letter and is in no folder")
                })
        }
        _ => Err(unknown_volume()),
    }
}

/// A drive letter if the volume has one, or else a folder it is mounted in.
fn chosen_mount(mounts: Vec<String>) -> Option<String> {
    mounts
        .into_iter()
        .min_by_key(|mount| (mount.len() > 3, mount.clone()))
}

fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

fn nothing_there() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "there is nothing by this path")
}

fn unknown_volume() -> io::Error {
    io::Error::other("Windows does not tell which volume it is on")
}

#[cfg(test)]
mod tests {
    use unhoard_core::record::{Flags, Link, Record};
    use unhoard_core::tree::TreeBuilder;

    use super::*;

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
        assert!(error.to_string().contains("no drive letter"), "{error}");
    }

    #[test]
    fn a_drive_letter_is_taken_before_a_folder_of_the_same_volume() {
        let chosen = |mounts: &[&str]| chosen_mount(mounts.iter().map(|&m| m.into()).collect());
        assert_eq!(chosen(&[r"C:\mnt\data\", r"E:\"]).unwrap(), r"E:\");
        assert_eq!(chosen(&[r"F:\", r"E:\"]).unwrap(), r"E:\");
        assert_eq!(chosen(&[r"C:\z\", r"C:\a\"]).unwrap(), r"C:\a\");
        assert_eq!(chosen(&[]), None);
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
        let tree = tree.finish();
        assert_eq!(node(&tree, Path::new(r"C:\twice")), None);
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
