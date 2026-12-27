//! The folder of the saved scans: where it really is, and whose it is.
//!
//! The process may run elevated while any program of the user can replace a folder of the
//! profile with a link. Links higher up are followed, as people move their profile to another
//! disk that way, but only to local volumes; the program's own folders and files may not be
//! links at all.

use std::ffi::{OsString, c_void};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::mem;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID,
    SECURITY_ATTRIBUTES, SetKernelObjectSecurity, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetFinalPathNameByHandleW, QueryDosDeviceW, READ_CONTROL, VOLUME_NAME_GUID, WRITE_DAC,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::{
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_NO_ROOT_DIR, DRIVE_REMOTE};

use crate::reparse::is_link;
use crate::volume::extended;

const SYSTEM: &str = "S-1-5-18";
const ADMINISTRATORS: &str = "S-1-5-32-544";
/// Links followed on the way to the folder before giving up, as a loop would never end.
const MOST_LINKS: u32 = 32;
/// The most a reparse point can hold.
const REPARSE_BYTES: usize = 16 * 1024;

/// The folder of the saved scans, open and checked.
pub(super) struct Folder {
    /// Free of links, so that one changed from now on has no effect.
    pub path: PathBuf,
    /// Keep the folder, the one above and with them the way to both from being renamed.
    _held: [File; 2],
}

/// Opens `dir`, whose last two folders are the program's own. With `make` those two are made
/// if missing, never anything above them, and `dir` is closed to other users.
pub(super) fn open_folder(dir: &Path, user: &str, make: bool) -> io::Result<Folder> {
    let dir = std::path::absolute(dir)?;
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let above = dir.parent().ok_or_else(invalid)?;
    let base = above.parent().ok_or_else(invalid)?;
    let above = resolve_local(base)?.join(above.file_name().ok_or_else(invalid)?);
    let path = above.join(dir.file_name().ok_or_else(invalid)?);

    let descriptor = Descriptor::private(user, "OICI")?;
    let made = make.then_some(&descriptor);
    let outer = own_folder(&above, made, user, 0)?;
    let access = if make { WRITE_DAC } else { 0 };
    let inner = own_folder(&path, made, user, access)?;
    if make {
        // It may have been there already, open to whoever its parent lets in.
        // SAFETY: the handle is open with the right to set the access list, and the
        // descriptor is a valid one.
        let set = unsafe {
            SetKernelObjectSecurity(
                inner.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                descriptor.0,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(Folder {
        path: final_path(&inner)?,
        _held: [outer, inner],
    })
}

/// Opens the folder at `path`, made with `descriptor` if that is given and it is missing.
fn own_folder(
    path: &Path,
    descriptor: Option<&Descriptor>,
    user: &str,
    access: u32,
) -> io::Result<File> {
    if let Some(descriptor) = descriptor {
        let wide = extended(path);
        let attributes = descriptor.attributes();
        // SAFETY: `wide` is null-terminated and `attributes` points to a live descriptor.
        if unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                return Err(error);
            }
        }
    }
    let folder = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL | access)
        // Without sharing deletion it cannot be renamed or removed while it is open.
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = folder.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refused(path, "is a link"));
    }
    if !metadata.is_dir() {
        return Err(refused(path, "is not a folder"));
    }
    if !trusted_owner(&owner(&folder)?, user) {
        return Err(refused(path, "belongs to another user"));
    }
    Ok(folder)
}

/// Opens a file of the folder for reading: a real one, of the user.
pub(super) fn open_file(path: &Path, user: &str) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        // Backup semantics so that a folder in its place is told apart from a denial.
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !metadata.is_file()
        || !trusted_owner(&owner(&file)?, user)
    {
        return Err(refused(path, "is not a file of this user"));
    }
    Ok(file)
}

/// A new file that only the user, the system and the administrators can open.
pub(super) fn create_file(path: &Path, user: &str) -> io::Result<File> {
    let descriptor = Descriptor::private(user, "")?;
    let attributes = descriptor.attributes();
    let wide = extended(path);
    // SAFETY: `wide` is null-terminated, `attributes` points to a live descriptor and there is
    // no template file.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so this is a handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) }.into())
}

fn refused(path: &Path, what: &str) -> io::Error {
    let path = path.to_string_lossy().replace(char::is_control, "?");
    io::Error::other(format!("{path} {what}"))
}

fn network() -> io::Error {
    io::Error::other("the folder of the saved scans leads to a network path")
}

/// An elevated process makes files that belong to the administrators.
fn trusted_owner(owner: &str, user: &str) -> bool {
    [user, ADMINISTRATORS, SYSTEM].contains(&owner)
}

/// Where `path`, an existing folder, really is, following links only to local volumes. Each
/// link is read and judged before anything behind it is opened.
fn resolve_local(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    let mut links = 0;
    'link: loop {
        let mut components = path.components();
        let mut done = match local_root(components.next())? {
            Root::Folder(root) => root,
            // A substituted drive stands for a folder, which may hold links itself.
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

enum Root {
    /// The root of a local volume, in the `\\?\` spelling.
    Folder(PathBuf),
    Substitute(PathBuf),
}

/// The volume a path starts on, refused without touching it if it is not a local one.
fn local_root(prefix: Option<Component<'_>>) -> io::Result<Root> {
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
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return Err(network()),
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
    let target = String::from_utf16_lossy(&target[..end]);
    if target.starts_with(r"\??\") {
        return nt_path(&target).map(Root::Substitute);
    }
    let redirected = [r"\Device\Mup", r"\Device\LanmanRedirector"];
    let root = format!(r"{letter}:\");
    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    // SAFETY: `wide` is null-terminated.
    let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
    if kind == DRIVE_REMOTE || redirected.iter().any(|with| target.starts_with(with)) {
        return Err(network());
    }
    if kind == DRIVE_NO_ROOT_DIR {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(Root::Folder(format!(r"\\?\{root}").into()))
}

/// The path a `\??\` name stands for, if it is on a local volume.
fn nt_path(name: &str) -> io::Result<PathBuf> {
    let rest = name.strip_prefix(r"\??\").unwrap_or_default();
    let drive = matches!(rest.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    if drive || rest.starts_with("Volume{") {
        Ok(format!(r"\\?\{rest}").into())
    } else if rest.starts_with(r"UNC\") {
        Err(network())
    } else {
        Err(io::Error::other(
            "a link leads to something that is not a volume",
        ))
    }
}

/// Where the link at `path`, an entry of `parent`, leads; `None` if it is not a link.
fn link_target(parent: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    let entry = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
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
fn substitute_name(tag: u32, data: &[u8]) -> Option<(String, bool)> {
    let (names, relative) = match tag {
        IO_REPARSE_TAG_MOUNT_POINT => (16, false),
        IO_REPARSE_TAG_SYMLINK => (20, u32_at(data, 16)? & 1 != 0),
        _ => return None,
    };
    let start = names + usize::from(u16_at(data, 8)?);
    let bytes = data.get(start..start + usize::from(u16_at(data, 10)?))?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    let name = OsString::from_wide(&units).into_string().ok()?;
    Some((name, relative))
}

/// A relative link followed from the folder that holds it.
fn joined(parent: &Path, name: &str) -> PathBuf {
    let mut path = parent.to_path_buf();
    if name.starts_with('\\') {
        // From the root of the same volume.
        while path.pop() {}
    }
    for part in name.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                path.pop();
            }
            part => path.push(part),
        }
    }
    path
}

/// The path of an open folder, on a volume this computer has: only those have a GUID.
fn final_path(folder: &File) -> io::Result<PathBuf> {
    let mut path = vec![0u16; 32 * 1024];
    // SAFETY: the handle is open and `path` is writable for the length passed.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            folder.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            VOLUME_NAME_GUID,
        )
    };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let path = path.get(..len as usize).ok_or(io::ErrorKind::InvalidData)?;
    Ok(OsString::from_wide(path).into())
}

/// A security descriptor allocated by Windows.
struct Descriptor(*mut c_void);

impl Descriptor {
    /// Owned by `user`, with access for them, the system and the administrators only, and
    /// nothing inherited.
    fn private(user: &str, inheritance: &str) -> io::Result<Self> {
        let entry = |who: &str| format!("(A;{inheritance};FA;;;{who})");
        let mine = if [SYSTEM, ADMINISTRATORS].contains(&user) {
            String::new()
        } else {
            entry(user)
        };
        let text = format!("O:{user}D:P{mine}{}{}", entry("SY"), entry("BA"));
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut descriptor = ptr::null_mut();
        // SAFETY: `text` is null-terminated, `descriptor` is writable and its size is not
        // wanted.
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if converted == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }

    /// Valid while the descriptor lives.
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows for this value, which is its only owner.
        unsafe { LocalFree(self.0) };
    }
}

/// The security id of the user this process runs as, as text.
pub(super) fn current_user() -> io::Result<String> {
    let mut token = ptr::null_mut();
    // SAFETY: the pseudo handle of this process is always valid and `token` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so `token` is a handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    // Room for the structure and the largest id, aligned for both.
    let mut buffer = [0u64; 32];
    let mut written = 0;
    // SAFETY: the token is open for querying and `buffer` is writable for the size passed.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            mem::size_of_val(&buffer) as u32,
            &mut written,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call filled the buffer with this structure, whose id points into it.
    unsafe { sid_text((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
}

fn owner(file: &File) -> io::Result<String> {
    let mut owner = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: the handle is open for reading its security, the two outputs are writable and
    // the others are not wanted.
    let error = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let descriptor = Descriptor(descriptor);
    // As on a file system that keeps none.
    if owner.is_null() {
        return Err(io::Error::other("a file of the saved scans has no owner"));
    }
    // SAFETY: `owner` points into the descriptor, which is still alive.
    let text = unsafe { sid_text(owner) };
    drop(descriptor);
    text
}

/// # Safety
///
/// `sid` must point to a valid security id.
unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = ptr::null_mut();
    // SAFETY: the caller vouches for `sid`, and `text` is writable.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    // SAFETY: the call returned a null-terminated text.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` units before the null were just read.
    let result = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    // SAFETY: allocated by the conversion, and no longer used.
    unsafe { LocalFree(text.cast()) };
    Ok(result)
}

/// Removes nothing that is not an ordinary file.
pub(super) fn is_plain_file(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    data.get(at..at + 2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16_at(data, at)?) | u32::from(u16_at(data, at + 2)?) << 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "S-1-5-21-1-2-3-1001";

    #[test]
    fn only_the_user_the_system_and_the_administrators_are_trusted_owners() {
        for owner in [USER, SYSTEM, ADMINISTRATORS] {
            assert!(trusted_owner(owner, USER), "{owner}");
        }
        // Another user, everyone, the users of this computer, nobody.
        for owner in ["S-1-5-21-1-2-3-1002", "S-1-1-0", "S-1-5-32-545", ""] {
            assert!(!trusted_owner(owner, USER), "{owner}");
        }
    }

    #[test]
    fn a_link_may_lead_only_to_a_volume_of_this_computer() {
        for (name, path) in [
            (r"\??\C:\Users", r"\\?\C:\Users"),
            (r"\??\Volume{0a}\", r"\\?\Volume{0a}\"),
        ] {
            assert_eq!(nt_path(name).unwrap(), Path::new(path), "{name}");
        }
        for name in [
            r"\??\UNC\server\share",
            r"\??\GLOBALROOT\Device\Mup\server",
            r"\Device\Mup\server\share",
            r"\\server\share",
            "",
        ] {
            assert!(nt_path(name).is_err(), "{name}");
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
            assert_eq!(joined(parent, name), Path::new(path), "{name}");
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
            Some((r"\??\C:\x".to_string(), false))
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
}
