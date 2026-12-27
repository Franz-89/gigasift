//! What is asked of Windows: where a path really lies, and which places this PC
//! has.

use std::ffi::{OsStr, OsString, c_void};
use std::fs;
use std::io;
use std::mem;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr;
use std::slice;

use windows_sys::Win32::Foundation::{
    ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_BAD_PATHNAME, ERROR_DIRECTORY,
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_DRIVE, ERROR_INVALID_NAME, ERROR_MORE_DATA,
    ERROR_NO_MEDIA_IN_DRIVE, ERROR_NO_MORE_ITEMS, ERROR_NOT_READY, ERROR_PATH_NOT_FOUND,
    ERROR_SUCCESS, ERROR_UNRECOGNIZED_VOLUME, FVE_E_LOCKED_VOLUME, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FindClose, FindFirstFileW, GetDriveTypeW,
    GetFinalPathNameByHandleW, GetVolumePathNameW, OPEN_EXISTING, VOLUME_NAME_DOS,
    VOLUME_NAME_GUID, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData,
    FOLDERID_LocalAppDataLow, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile,
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX64,
    FOLDERID_ProgramFilesX86, FOLDERID_RoamingAppData, FOLDERID_SkyDrive, FOLDERID_UserProfiles,
    FOLDERID_Videos, FOLDERID_Windows, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use super::{Pc, Source};
use crate::store::Store;
use crate::volume::volume_of;

/// Where a path really lies.
pub(super) enum Looked {
    /// Every link followed, under the names the disk gives, from the volume.
    Found { real: PathBuf, file: bool },
    /// Nothing is there.
    Absent,
    /// Something is in the way of looking below `above`.
    Blocked { above: PathBuf },
}

pub(super) fn locate(path: &Path) -> Looked {
    let error = match final_path(path) {
        Ok((real, file)) => return Looked::Found { real, file },
        Err(error) => error,
    };
    if is_absence(&error) {
        return Looked::Absent;
    }
    // Closed to this user, perhaps: the listing of the folders above may still
    // tell the names.
    let mut names = Vec::new();
    let mut at = path;
    let mut real = loop {
        let (Some(parent), Some(name)) = (at.parent(), at.file_name()) else {
            return Looked::Blocked {
                above: path.ancestors().last().unwrap_or(path).to_path_buf(),
            };
        };
        names.push(name);
        at = parent;
        match final_path(at) {
            Ok((real, _)) => break real,
            Err(error) if is_absence(&error) => return Looked::Absent,
            Err(_) => {}
        }
    };
    let mut file = false;
    while let Some(name) = names.pop() {
        match listed(&real.join(name)) {
            Ok((name, attributes)) => {
                real.push(name);
                file = attributes & FILE_ATTRIBUTE_DIRECTORY == 0;
            }
            Err(error) if is_absence(&error) => return Looked::Absent,
            Err(_) => return Looked::Blocked { above: real },
        }
    }
    Looked::Found { real, file }
}

/// [`locate`], without following the last component.
pub(super) fn locate_entry(path: &Path) -> Looked {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return locate(path);
    };
    match locate(parent) {
        Looked::Found { real, .. } => match listed(&real.join(name)) {
            Ok((name, attributes)) => Looked::Found {
                real: real.join(name),
                file: attributes & FILE_ATTRIBUTE_DIRECTORY == 0,
            },
            Err(error) if is_absence(&error) => Looked::Absent,
            Err(_) => Looked::Blocked { above: real },
        },
        other => other,
    }
}

fn is_absence(error: &io::Error) -> bool {
    let absent = [
        ERROR_FILE_NOT_FOUND,
        ERROR_PATH_NOT_FOUND,
        ERROR_INVALID_DRIVE,
        ERROR_INVALID_NAME,
        ERROR_BAD_PATHNAME,
        ERROR_DIRECTORY,
        ERROR_NOT_READY,
        ERROR_NO_MEDIA_IN_DRIVE,
        ERROR_UNRECOGNIZED_VOLUME,
        ERROR_BAD_NETPATH,
        ERROR_BAD_NET_NAME,
    ];
    let code = error.raw_os_error().unwrap_or_default();
    code == FVE_E_LOCKED_VOLUME || absent.contains(&(code as u32))
}

pub(super) struct Link {
    pub at: PathBuf,
    /// Where the path goes on after the link.
    pub leads_to: PathBuf,
}

/// The outermost link or junction on the way to `path`.
pub(super) fn first_link(path: &Path) -> Option<Link> {
    let mut prefixes: Vec<&Path> = path.ancestors().collect();
    prefixes.reverse();
    // The first is the volume itself.
    prefixes.into_iter().skip(1).find_map(|at| {
        let metadata = fs::symlink_metadata(at).ok()?;
        if !metadata.file_type().is_symlink() {
            return None;
        }
        let target = fs::read_link(at).ok()?;
        let target = plain_target(at.parent()?, &target);
        let rest = path.strip_prefix(at).ok()?;
        Some(Link {
            at: at.to_path_buf(),
            leads_to: target.components().chain(rest.components()).collect(),
        })
    })
}

/// The target of a link, as a path that can be opened.
fn plain_target(folder: &Path, target: &Path) -> PathBuf {
    let units: Vec<u16> = target.as_os_str().encode_wide().collect();
    let nt: Vec<u16> = r"\??\".encode_utf16().collect();
    let target = match units.strip_prefix(&nt[..]) {
        Some(rest) => {
            let mut path = OsString::from(r"\\?\");
            path.push(OsString::from_wide(rest));
            PathBuf::from(path)
        }
        None => target.to_path_buf(),
    };
    let joined = folder.join(target);
    std::path::absolute(&joined).unwrap_or(joined)
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// The `\\?\` spelling, which has no length limit.
fn verbatim(path: &Path) -> Vec<u16> {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    let slash = u16::from(b'\\');
    let prefix = match units[..] {
        [a, b, c, ..] if a == slash && b == slash && c == u16::from(b'?') => "",
        [a, b, ..] if a == slash && b == slash => r"\\?\UNC",
        _ => r"\\?\",
    };
    let skip = usize::from(prefix == r"\\?\UNC");
    let prefix = prefix.encode_utf16();
    prefix
        .chain(units.into_iter().skip(skip))
        .chain([0])
        .collect()
}

/// The path of what `path` leads to, and whether that is a file.
fn final_path(path: &Path) -> io::Result<(PathBuf, bool)> {
    let name = verbatim(path);
    // No access is asked for: the name can be read of what may not be opened,
    // and nothing is downloaded.
    // SAFETY: `name` is null-terminated and the pointers may be null.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so the handle is open and owned by nobody else.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let file = fs::File::from(handle);
    let is_file = !file.metadata()?.is_dir();
    // A share has no volume name.
    let real = name_of(file.as_raw_handle() as HANDLE, VOLUME_NAME_GUID)
        .or_else(|_| name_of(file.as_raw_handle() as HANDLE, VOLUME_NAME_DOS))?;
    Ok((real, is_file))
}

fn name_of(handle: HANDLE, volume: u32) -> io::Result<PathBuf> {
    let mut name = vec![0u16; 512];
    loop {
        // SAFETY: the handle is open and `name` is writable for the length passed.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                name.as_mut_ptr(),
                name.len() as u32,
                FILE_NAME_NORMALIZED | volume,
            )
        } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length < name.len() {
            let path = PathBuf::from(OsString::from_wide(&name[..length]));
            // Without the separator that the root of a volume ends with.
            return Ok(path.components().collect());
        }
        name.resize(length + 1, 0);
    }
}

/// The name an entry has in the listing of its folder, and its attributes.
fn listed(path: &Path) -> io::Result<(OsString, u32)> {
    // They would ask for every name that matches.
    let wildcard = |unit: u16| "*?<>\"".encode_utf16().any(|c| c == unit);
    let name = path.file_name().unwrap_or_default();
    if name.encode_wide().any(wildcard) {
        return Err(io::Error::from_raw_os_error(ERROR_INVALID_NAME as i32));
    }
    let path = verbatim(path);
    // SAFETY: the structure is plain data, filled by the call below.
    let mut data: WIN32_FIND_DATAW = unsafe { mem::zeroed() };
    // SAFETY: `path` is null-terminated and `data` is writable.
    let search = unsafe { FindFirstFileW(path.as_ptr(), &mut data) };
    if search == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the search was just opened.
    unsafe { FindClose(search) };
    let length = data.cFileName.iter().position(|&unit| unit == 0);
    let name = &data.cFileName[..length.unwrap_or(data.cFileName.len())];
    Ok((OsString::from_wide(name), data.dwFileAttributes))
}

/// A path of a server, by its spelling or by its drive letter.
pub(super) fn is_remote(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
            // SAFETY: `root` is null-terminated.
            unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
        }
        _ => false,
    }
}

/// A path as programs write them in the registry: perhaps quoted, with
/// environment variables, forward slashes or separators at the end. `None` if it
/// does not name one place wherever it is read from.
pub(super) fn cleaned(raw: &OsStr) -> Option<PathBuf> {
    let mut units: Vec<u16> = raw.encode_wide().take_while(|&unit| unit != 0).collect();
    let space = |unit: &u16| *unit == u16::from(b' ') || *unit == u16::from(b'\t');
    let start = units.iter().position(|unit| !space(unit))?;
    units.drain(..start);
    let quote = u16::from(b'"');
    if units.first() == Some(&quote) {
        units.remove(0);
        let end = units.iter().position(|&unit| unit == quote);
        units.truncate(end.unwrap_or(units.len()));
    }
    while units.last().is_some_and(space) {
        units.pop();
    }
    let mut units = expanded(&units)?;
    for unit in &mut units {
        if *unit == u16::from(b'/') {
            *unit = u16::from(b'\\');
        }
    }
    let path = PathBuf::from(OsString::from_wide(&units));
    let prefix = match path.components().next() {
        Some(Component::Prefix(prefix)) => prefix.kind(),
        _ => return None,
    };
    // Not relative to a drive, and not a device.
    if !path.has_root() || matches!(prefix, Prefix::DeviceNS(_) | Prefix::Verbatim(_)) {
        return None;
    }
    Some(std::path::absolute(&path).ok()?.components().collect())
}

fn expanded(units: &[u16]) -> Option<Vec<u16>> {
    let source: Vec<u16> = units.iter().copied().chain([0]).collect();
    let mut buffer = vec![0u16; 512];
    loop {
        // SAFETY: `source` is null-terminated and `buffer` is writable for the length passed.
        let needed = unsafe {
            ExpandEnvironmentStringsW(source.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32)
        } as usize;
        // No path is longer than this.
        if needed == 0 || needed > 1 << 16 {
            return None;
        }
        if needed <= buffer.len() {
            buffer.truncate(needed - 1);
            return Some(buffer);
        }
        buffer.resize(needed, 0);
    }
}

/// This PC.
pub(super) struct Windows;

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const PROFILES: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";
const SYNC_ROOTS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
const ONEDRIVE: &str = r"SOFTWARE\Microsoft\OneDrive\Accounts";
/// The libraries of SharePoint and of teams, which OneDrive syncs apart.
const ONEDRIVE_MOUNTS: &str = r"SOFTWARE\SyncEngines\Providers\OneDrive";

impl Source for Windows {
    fn pc(&self, root: &Path) -> io::Result<Pc> {
        let windows = required(&FOLDERID_Windows)?;
        let profile = required(&FOLDERID_Profile)?;
        let local = required(&FOLDERID_LocalAppData)?;

        let mut program_files = vec![required(&FOLDERID_ProgramFiles)?];
        for id in [&FOLDERID_ProgramFilesX86, &FOLDERID_ProgramFilesX64] {
            program_files.extend(known_folder(id)?);
        }
        let mut folders = vec![required(&FOLDERID_UserProfiles)?, local.clone()];
        folders.extend(local.parent().map(Path::to_path_buf));
        for id in [
            &FOLDERID_ProgramData,
            &FOLDERID_RoamingAppData,
            &FOLDERID_LocalAppDataLow,
            &FOLDERID_Desktop,
            &FOLDERID_Documents,
            &FOLDERID_Downloads,
            &FOLDERID_Pictures,
            &FOLDERID_Music,
            &FOLDERID_Videos,
        ] {
            folders.extend(known_folder(id)?);
        }

        let mut data = vec![local.join("Unhoard")];
        if let Some(scans) = Store::for_user() {
            data.extend(scans.dir.parent().map(Path::to_path_buf));
        }
        let program = std::env::current_exe()?;

        let mut synced = sync_roots()?;
        synced.extend(known_folder(&FOLDERID_SkyDrive)?.map(PathBuf::into_os_string));

        let mount = volume_root(root)?;
        let volume = volume_of(root).map_err(io::Error::other)?;
        // Drives of cloud services that register no synced folder.
        let cloud_volume =
            volume.label.starts_with("Google Drive") || volume.file_system.starts_with("FUSE");

        Ok(Pc {
            windows,
            volume_root: mount,
            cloud_volume,
            program_files,
            folders,
            profile,
            profiles: profile_folders()?,
            installs: install_locations()?,
            synced,
            data,
            program_folder: program.parent().map(Path::to_path_buf),
        })
    }
}

fn volume_root(path: &Path) -> io::Result<PathBuf> {
    let path = wide(std::path::absolute(path)?.as_os_str());
    // The mount point is never longer than the path, plus a trailing separator.
    let mut root = vec![0u16; path.len() + 1];
    // SAFETY: `path` is null-terminated and `root` is writable for the length passed.
    let found = unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if found == 0 {
        return Err(io::Error::last_os_error());
    }
    let length = root.iter().position(|&unit| unit == 0).unwrap_or(0);
    Ok(PathBuf::from(OsString::from_wide(&root[..length])))
}

/// `None` if this Windows has no such folder.
fn known_folder(id: &GUID) -> io::Result<Option<PathBuf>> {
    let mut text = ptr::null_mut();
    // The folder is wanted even if it is not there, to be told as missing.
    // SAFETY: `id` and `text` are valid, and no token means this user.
    let result =
        unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY as u32, ptr::null_mut(), &mut text) };
    let path = (result >= 0).then(|| {
        let mut length = 0;
        // SAFETY: the call returned a null-terminated text.
        while unsafe { *text.add(length) } != 0 {
            length += 1;
        }
        // SAFETY: the `length` units before the null were just read.
        PathBuf::from(OsString::from_wide(unsafe {
            slice::from_raw_parts(text, length)
        }))
    });
    // SAFETY: the text is to be freed whether the call succeeded or not.
    unsafe { CoTaskMemFree(text.cast::<c_void>()) };
    // An unknown folder, or one with no path.
    let none = [0x8007_0002, 0x8007_0003, 0x8000_4005].map(|code: u32| code as i32);
    match path {
        Some(path) => Ok(Some(path)),
        None if none.contains(&result) => Ok(None),
        None => Err(io::Error::from_raw_os_error(result)),
    }
}

fn required(id: &GUID) -> io::Result<PathBuf> {
    known_folder(id)?.ok_or_else(|| io::Error::other("Windows lacks one of its own folders"))
}

/// An open key of the registry.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by `Key::open`, which is its only owner.
        unsafe { RegCloseKey(self.0) };
    }
}

fn registry_error(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

impl Key {
    /// `None` if there is no such key.
    fn open(parent: HKEY, path: &OsStr, view: u32) -> io::Result<Option<Self>> {
        let path = wide(path);
        let mut key = ptr::null_mut();
        // SAFETY: `parent` is open, `path` is null-terminated and `key` is writable.
        let code = unsafe { RegOpenKeyExW(parent, path.as_ptr(), 0, KEY_READ | view, &mut key) };
        match code {
            ERROR_SUCCESS => Ok(Some(Self(key))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            code => Err(registry_error(code)),
        }
    }

    fn subkeys(&self) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        // The longest name of a key, with its null.
        let mut name = [0u16; 256];
        for index in 0.. {
            let mut length = name.len() as u32;
            // SAFETY: the key is open, `name` is writable for `length` and the
            // other outputs are not wanted.
            let code = unsafe {
                RegEnumKeyExW(
                    self.0,
                    index,
                    name.as_mut_ptr(),
                    &mut length,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            match code {
                ERROR_SUCCESS => names.push(OsString::from_wide(&name[..length as usize])),
                ERROR_NO_MORE_ITEMS => break,
                code => return Err(registry_error(code)),
            }
        }
        Ok(names)
    }

    /// A value that is text; `None` if there is none.
    fn text(&self, name: &OsStr) -> io::Result<Option<OsString>> {
        let name = wide(name);
        let mut data = vec![0u16; 512];
        loop {
            let mut kind = 0;
            let mut size = (data.len() * 2) as u32;
            // SAFETY: the key is open, `name` is null-terminated and `data` is
            // writable for `size` bytes.
            let code = unsafe {
                RegQueryValueExW(
                    self.0,
                    name.as_ptr(),
                    ptr::null(),
                    &mut kind,
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            match code {
                ERROR_SUCCESS => {
                    let text = kind == REG_SZ || kind == REG_EXPAND_SZ;
                    let units = &data[..size as usize / 2];
                    let end = units.iter().position(|&unit| unit == 0);
                    let units = &units[..end.unwrap_or(units.len())];
                    return Ok(text.then(|| OsString::from_wide(units)));
                }
                ERROR_FILE_NOT_FOUND => return Ok(None),
                ERROR_MORE_DATA => data.resize(size as usize / 2 + 1, 0),
                code => return Err(registry_error(code)),
            }
        }
    }

    fn value_names(&self) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        // The longest name of a value, with its null.
        let mut name = vec![0u16; 16_384];
        for index in 0.. {
            let mut length = name.len() as u32;
            // SAFETY: the key is open, `name` is writable for `length` and the
            // data is not wanted.
            let code = unsafe {
                RegEnumValueW(
                    self.0,
                    index,
                    name.as_mut_ptr(),
                    &mut length,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            match code {
                ERROR_SUCCESS => names.push(OsString::from_wide(&name[..length as usize])),
                ERROR_NO_MORE_ITEMS => break,
                code => return Err(registry_error(code)),
            }
        }
        Ok(names)
    }
}

/// Each key below `path`, if it is there.
fn each_subkey(
    hive: HKEY,
    path: &str,
    view: u32,
    mut visit: impl FnMut(&Key) -> io::Result<()>,
) -> io::Result<()> {
    let Some(key) = Key::open(hive, path.as_ref(), view)? else {
        return Ok(());
    };
    for name in key.subkeys()? {
        if let Some(subkey) = Key::open(key.0, &name, view)? {
            visit(&subkey)?;
        }
    }
    Ok(())
}

/// The folders of the programs of all users and of this one.
fn install_locations() -> io::Result<Vec<OsString>> {
    let mut found = Vec::new();
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            each_subkey(hive, UNINSTALL, view, |program| {
                found.extend(program.text("InstallLocation".as_ref())?);
                Ok(())
            })?;
        }
    }
    Ok(found)
}

fn profile_folders() -> io::Result<Vec<OsString>> {
    let mut found = Vec::new();
    each_subkey(HKEY_LOCAL_MACHINE, PROFILES, KEY_WOW64_64KEY, |profile| {
        found.extend(profile.text("ProfileImagePath".as_ref())?);
        Ok(())
    })?;
    Ok(found)
}

fn sync_roots() -> io::Result<Vec<OsString>> {
    let mut found = Vec::new();
    let view = KEY_WOW64_64KEY;
    each_subkey(HKEY_LOCAL_MACHINE, SYNC_ROOTS, view, |provider| {
        // One value for each user, named by the user's id.
        let Some(users) = Key::open(provider.0, "UserSyncRoots".as_ref(), view)? else {
            return Ok(());
        };
        for user in users.value_names()? {
            found.extend(users.text(&user)?);
        }
        Ok(())
    })?;
    each_subkey(HKEY_CURRENT_USER, ONEDRIVE, view, |account| {
        found.extend(account.text("UserFolder".as_ref())?);
        Ok(())
    })?;
    each_subkey(HKEY_CURRENT_USER, ONEDRIVE_MOUNTS, view, |mount| {
        found.extend(mount.text("MountPoint".as_ref())?);
        Ok(())
    })?;
    Ok(found)
}
