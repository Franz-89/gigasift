//! Where a path really leads, found without asking anything of a server.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr;

use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    GetDriveTypeW, QueryDosDeviceW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::{
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_NO_ROOT_DIR, DRIVE_REMOTE};

use crate::reparse::is_link;

/// Links followed before giving up, as a loop would never end.
pub(crate) const MOST_LINKS: u32 = 32;
/// The most a reparse point can hold.
const REPARSE_BYTES: usize = 16 * 1024;

/// Where `path`, an existing folder, really is, following links only to local volumes. Each
/// link is read and judged before anything behind it is opened.
pub(crate) fn resolve_local(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    let mut links = 0;
    'link: loop {
        let mut components = path.components();
        let mut done = match local_root(components.next())? {
            Root::Folder(root) => root,
            // A substituted drive stands for a folder, which may hold links itself.
            Root::Network => return Err(network(&path)),
            Root::Substitute(target) => {
                links += 1;
                if links > MOST_LINKS {
                    return Err(refused(&path, "has too many links on the way"));
                }
                path = target.join(components.skip(1).collect::<PathBuf>());
                continue;
            }
        };
        while let Some(component) = components.next() {
            let name = match component {
                Component::RootDir | Component::CurDir => continue,
                Component::Normal(name) => name,
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            };
            let next = done.join(name);
            let Some(target) = link_target(&done, &next)? else {
                done = next;
                continue;
            };
            links += 1;
            if links > MOST_LINKS {
                return Err(refused(&next, "has too many links on the way"));
            }
            path = target.join(components.collect::<PathBuf>());
            continue 'link;
        }
        return Ok(done);
    }
}

pub(crate) enum Root {
    /// The root of a local volume, in the `\\?\` spelling.
    Folder(PathBuf),
    Substitute(PathBuf),
    /// Of a server, by its name or a letter that stands for it. Nothing has been asked of it.
    Network,
}

/// Whether a path itself names a place on a server, whatever links may lead to from others.
pub(crate) fn starts_on_server(path: &Path) -> io::Result<bool> {
    Ok(matches!(
        local_root(path.components().next())?,
        Root::Network
    ))
}

/// The volume a path starts on, told without touching it.
pub(crate) fn local_root(prefix: Option<Component<'_>>) -> io::Result<Root> {
    let Some(Component::Prefix(prefix)) = prefix else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => char::from(letter),
        Prefix::Verbatim(volume) if volume.to_string_lossy().starts_with("Volume{") => {
            let mut root = prefix.as_os_str().to_os_string();
            root.push("\\");
            return Ok(Root::Folder(root.into()));
        }
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return Ok(Root::Network),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };

    let device: Vec<u16> = format!("{letter}:\0").encode_utf16().collect();
    let mut target = vec![0u16; 32 * 1024];
    // SAFETY: `device` is null-terminated and `target` is writable for the length passed.
    let len = unsafe { QueryDosDeviceW(device.as_ptr(), target.as_mut_ptr(), target.len() as u32) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let end = target.iter().position(|&unit| unit == 0).unwrap_or(0);
    let target = &target[..end];
    let starts = |prefix: &str| target.starts_with(&wide(prefix));
    if starts(r"\??\UNC\") {
        return Ok(Root::Network);
    }
    if starts(r"\??\") {
        return nt_path(target).map(Root::Substitute);
    }
    let root = format!(r"{letter}:\");
    let terminated: Vec<u16> = root.encode_utf16().chain([0]).collect();
    // SAFETY: `terminated` is null-terminated.
    let kind = unsafe { GetDriveTypeW(terminated.as_ptr()) };
    if kind == DRIVE_REMOTE || starts(r"\Device\Mup") || starts(r"\Device\LanmanRedirector") {
        return Ok(Root::Network);
    }
    if kind == DRIVE_NO_ROOT_DIR {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(Root::Folder(format!(r"\\?\{root}").into()))
}

/// The path a `\??\` name stands for, if it is on a local volume.
fn nt_path(name: &[u16]) -> io::Result<PathBuf> {
    let rest = name.strip_prefix(&wide(r"\??\")[..]).unwrap_or_default();
    let drive = matches!(rest, [letter, colon, ..]
        if *colon == u16::from(b':') && u8::try_from(*letter).is_ok_and(|l| l.is_ascii_alphabetic()));
    if drive || rest.starts_with(&wide("Volume{")) {
        let mut path = OsString::from(r"\\?\");
        path.push(OsString::from_wide(rest));
        Ok(path.into())
    } else if rest.starts_with(&wide(r"UNC\")) {
        Err(network(&PathBuf::from(OsString::from_wide(name))))
    } else {
        Err(io::Error::other(
            "a link leads to something that is not a volume",
        ))
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// Where the link at `path`, an entry of `parent`, leads; `None` if it is not a link.
fn link_target(parent: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    let entry = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    target_of(&entry, parent, path)
}

/// Where `entry`, opened itself and not what it leads to, leads if it is a link: it is at `path`,
/// in `parent`.
pub(crate) fn target_of(entry: &File, parent: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    if entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(None);
    }
    let mut data = vec![0u8; REPARSE_BYTES];
    let mut written = 0;
    // SAFETY: the handle is open, `data` is writable for the length passed and the call
    // returns only when it has ended, as the handle is not one for overlapped use.
    let read = unsafe {
        DeviceIoControl(
            entry.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            ptr::null(),
            0,
            data.as_mut_ptr().cast(),
            data.len() as u32,
            &mut written,
            ptr::null_mut(),
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    data.truncate(written as usize);
    let unreadable = || refused(path, "is a link that cannot be read");
    let tag = u32_at(&data, 0).ok_or_else(unreadable)?;
    // Such as a folder kept in the cloud: it is where it seems to be.
    if !is_link(tag) {
        return Ok(None);
    }
    let (name, relative) = substitute_name(tag, &data).ok_or_else(unreadable)?;
    if !relative {
        return nt_path(&name).map(Some);
    }
    Ok(Some(joined(parent, &name)))
}

/// The name a junction or symbolic link leads to, and whether it is relative to its folder.
/// `None` for other links and for data that does not hold together.
pub(crate) fn substitute_name(tag: u32, data: &[u8]) -> Option<(Vec<u16>, bool)> {
    let (names, relative) = match tag {
        IO_REPARSE_TAG_MOUNT_POINT => (16, false),
        IO_REPARSE_TAG_SYMLINK => (20, u32_at(data, 16)? & 1 != 0),
        _ => return None,
    };
    let start = names + usize::from(u16_at(data, 8)?);
    let bytes = data.get(start..start + usize::from(u16_at(data, 10)?))?;
    let name = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    Some((name, relative))
}

/// A relative link followed from the folder that holds it.
pub(crate) fn joined(parent: &Path, name: &[u16]) -> PathBuf {
    let separator = u16::from(b'\\');
    let mut path = parent.to_path_buf();
    if name.first() == Some(&separator) {
        // From the root of the same volume.
        while path.pop() {}
    }
    for part in name.split(|&unit| unit == separator) {
        match OsString::from_wide(part) {
            part if part.is_empty() || part == "." => {}
            part if part == ".." => {
                path.pop();
            }
            part => path.push(part),
        }
    }
    path
}

fn refused(path: &Path, what: &str) -> io::Error {
    let path = path.to_string_lossy().replace(char::is_control, "?");
    io::Error::other(format!("{path} {what}"))
}

fn network(path: &Path) -> io::Error {
    refused(path, "leads to a network path")
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    data.get(at..at + 2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
}

pub(crate) fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16_at(data, at)?) | u32::from(u16_at(data, at + 2)?) << 16)
}

#[cfg(test)]
mod tests {
    use std::os::windows::ffi::OsStrExt;

    use super::*;

    #[test]
    fn a_link_may_lead_only_to_a_volume_of_this_computer() {
        for (name, path) in [
            (r"\??\C:\Users", r"\\?\C:\Users"),
            (r"\??\Volume{0a}\", r"\\?\Volume{0a}\"),
        ] {
            assert_eq!(nt_path(&wide(name)).unwrap(), Path::new(path), "{name}");
        }
        for name in [
            r"\??\UNC\server\share",
            r"\??\GLOBALROOT\Device\Mup\server",
            r"\Device\Mup\server\share",
            r"\\server\share",
            "",
        ] {
            assert!(nt_path(&wide(name)).is_err(), "{name}");
        }
    }

    #[test]
    fn a_path_of_a_server_is_refused_before_it_is_touched() {
        for path in [r"\\server.invalid\share\a", r"\\?\UNC\server.invalid\share"] {
            let error = resolve_local(Path::new(path)).unwrap_err();
            assert!(error.to_string().contains("network"), "{path}: {error}");
        }
    }

    #[test]
    fn a_relative_link_starts_at_its_folder() {
        let parent = Path::new(r"\\?\C:\a\b");
        for (name, path) in [
            ("c", r"\\?\C:\a\b\c"),
            (r"..\c\.\d", r"\\?\C:\a\c\d"),
            (r"\c", r"\\?\C:\c"),
            (r"..\..\..\..\c", r"\\?\C:\c"),
        ] {
            assert_eq!(joined(parent, &wide(name)), Path::new(path), "{name}");
        }
    }

    #[test]
    fn what_a_link_says_is_not_taken_on_trust() {
        let name: Vec<u8> = r"\??\C:\x"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut data = vec![0; 16];
        data[..4].copy_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        data[10..12].copy_from_slice(&(name.len() as u16).to_le_bytes());
        data.extend_from_slice(&name);

        assert_eq!(
            substitute_name(IO_REPARSE_TAG_MOUNT_POINT, &data),
            Some((wide(r"\??\C:\x"), false))
        );
        for short in 0..data.len() {
            assert_eq!(
                substitute_name(IO_REPARSE_TAG_MOUNT_POINT, &data[..short]),
                None
            );
            assert_eq!(
                substitute_name(IO_REPARSE_TAG_SYMLINK, &data[..short.min(19)]),
                None
            );
        }
        assert_eq!(substitute_name(0x2000_0001, &data), None);
    }

    #[test]
    fn a_link_may_have_a_name_that_is_not_unicode() {
        // Half of a surrogate pair, which NTFS allows.
        let name = [&wide(r"\??\C:\a")[..], &[0xD800]].concat();
        let path = nt_path(&name).unwrap();

        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        assert_eq!(units.last(), Some(&0xD800));
    }
}
