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
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_NAME_NORMALIZED, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileAttributeTagInfo, FileBasicInfo, FindClose, FindFirstFileW, GetDriveTypeW,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, OPEN_EXISTING, QueryDosDeviceW,
    VOLUME_NAME_DOS, VOLUME_NAME_GUID, WIN32_FIND_DATAW,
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

use super::{Mount, Pc, Source, Written};
use crate::reparse::is_link;
use crate::store::Store;
use crate::volume::volume_of;

/// Links followed from one place before giving up.
const MOST_LINKS: usize = 63;

/// Where a path really lies.
pub(super) enum Looked {
    /// Every link followed, under the names the disk gives, from the volume.
    Found { real: PathBuf, file: bool },
    /// Nothing is there.
    Absent,
    /// It cannot be told. It lies below `above`, or anywhere if that is not
    /// known.
    Blocked { above: Option<PathBuf> },
    /// On a server, which was not asked.
    Remote,
}

pub(super) struct Walked {
    pub looked: Looked,
    /// The real position of each link followed on the way.
    pub links: Vec<PathBuf>,
}

/// The servers that may be asked about a path.
#[derive(Clone)]
pub(super) enum Reach {
    /// Whichever it leads to.
    Any,
    /// Only these, and none for a scan of a local disk. What another one holds is not in the
    /// tree, and one that is off takes long to say nothing.
    Servers(Vec<OsString>),
}

impl Reach {
    /// The servers on the way to a scanned folder, by its spelling, the links followed and
    /// where it lies.
    pub(super) fn of<'a>(way: impl IntoIterator<Item = &'a Path>) -> Self {
        let mut servers = Vec::new();
        for path in way.into_iter().filter(|path| is_remote(path)) {
            match server_of(path) {
                Some(server) => servers.push(server),
                // Which one cannot be told, so none can be left out.
                None => return Self::Any,
            }
        }
        Self::Servers(servers)
    }

    fn allows(&self, path: &Path) -> bool {
        let Self::Servers(servers) = self else {
            return true;
        };
        if !is_remote(path) {
            return true;
        }
        match server_of(path) {
            Some(server) => servers.iter().any(|one| one.eq_ignore_ascii_case(&server)),
            None => !servers.is_empty(),
        }
    }
}

/// The server of a path of one, asked of nothing but this PC.
fn server_of(path: &Path) -> Option<OsString> {
    let mut path = path.to_path_buf();
    for _ in 0..=MOST_LINKS {
        path = known_case(path);
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return None;
        };
        match prefix.kind() {
            Prefix::UNC(server, _) | Prefix::VerbatimUNC(server, _) => {
                return Some(server.to_os_string());
            }
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => match substituted(&path) {
                Some(target) => path = target,
                None => return mapped_server(&device_of(letter)?),
            },
            _ => return None,
        }
    }
    None
}

/// The server in the device of a mapped drive, which reads
/// `\Device\LanmanRedirector\;Z:0000000000012345\server\share`.
pub(super) fn mapped_server(device: &OsStr) -> Option<OsString> {
    let units: Vec<u16> = device.encode_wide().collect();
    let mut parts = units.split(|&unit| unit == u16::from(b'\\'));
    parts.find(|part| part.first() == Some(&u16::from(b';')))?;
    let server = parts.next().filter(|server| !server.is_empty())?;
    Some(OsString::from_wide(server))
}

/// What a drive letter stands for, as Windows keeps it.
fn device_of(letter: u8) -> Option<OsString> {
    let drive = [u16::from(letter), u16::from(b':'), 0];
    let mut target = vec![0u16; 32 * 1024];
    // SAFETY: `drive` is null-terminated and `target` is writable for the length passed.
    let length =
        unsafe { QueryDosDeviceW(drive.as_ptr(), target.as_mut_ptr(), target.len() as u32) }
            as usize;
    let end = target[..length].iter().position(|&unit| unit == 0)?;
    Some(OsString::from_wide(&target[..end]))
}

/// The only place where a spelling becomes a position on the disk. It goes down
/// one entry at a time and follows the links itself, so that nothing is opened
/// before it is known where it leads: never to a server out of `reach`.
pub(super) fn resolve(path: &Path, reach: &Reach) -> Walked {
    let mut links = Vec::new();
    let looked = follow(path, reach, &mut links);
    Walked { looked, links }
}

fn follow(path: &Path, reach: &Reach, links: &mut Vec<PathBuf>) -> Looked {
    let unknown = Looked::Blocked { above: None };
    let Some(mut path) = normal(path) else {
        return unknown;
    };
    'link: for _ in 0..=MOST_LINKS {
        path = known_case(path);
        if !reach.allows(&path) {
            return Looked::Remote;
        }
        if let Some(target) = substituted(&path) {
            path = target;
            continue;
        }
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            return unknown;
        };
        // Other prefixes name devices, which may stand for anything.
        let volume = match prefix.kind() {
            Prefix::Verbatim(name) => names_volume(name),
            Prefix::DeviceNS(_) => false,
            _ => true,
        };
        if !volume || components.next() != Some(Component::RootDir) {
            return unknown;
        }
        let mut start = prefix.as_os_str().to_os_string();
        start.push("\\");
        let mut real = match volume_name_of(Path::new(&start)) {
            Ok(real) => real,
            Err(error) if is_absence(&error) => return Looked::Absent,
            Err(_) => return unknown,
        };
        let mut file = false;
        while let Some(component) = components.next() {
            let entry = match entry(&real.join(component)) {
                Ok(entry) => entry,
                Err(error) if is_absence(&error) => return Looked::Absent,
                Err(_) => return Looked::Blocked { above: Some(real) },
            };
            if entry.link {
                let at = real.join(&entry.name);
                links.push(at.clone());
                let Ok(target) = fs::read_link(&at) else {
                    return unknown;
                };
                let mut next = followed(&real, &target);
                next.extend(components);
                path = next;
                continue 'link;
            }
            real.push(entry.name);
            file = entry.attributes & FILE_ATTRIBUTE_DIRECTORY == 0;
        }
        return Looked::Found { real, file };
    }
    unknown
}

/// `\\?\UNC\` in the case the standard library knows it by: Windows takes any.
fn known_case(path: PathBuf) -> PathBuf {
    let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
    let start: Vec<u16> = r"\\?\".encode_utf16().collect();
    let share: Vec<u16> = r"UNC\".encode_utf16().collect();
    let upper = |unit: u16| match u8::try_from(unit) {
        Ok(byte) => u16::from(byte.to_ascii_uppercase()),
        Err(_) => unit,
    };
    let here = units.get(start.len()..start.len() + share.len());
    if !units.starts_with(&start)
        || !here.is_some_and(|here| here.iter().map(|&u| upper(u)).eq(share.iter().copied()))
    {
        return path;
    }
    units[start.len()..start.len() + share.len()].copy_from_slice(&share);
    PathBuf::from(OsString::from_wide(&units))
}

/// Whether a `\\?\` prefix names a volume.
fn names_volume(name: &OsStr) -> bool {
    let start = name.as_encoded_bytes().get(..b"Volume{".len());
    start.is_some_and(|start| start.eq_ignore_ascii_case(b"Volume{"))
}

/// The full path without `.`, `..` or forward slashes. `None` if Windows cannot
/// make one.
fn normal(path: &Path) -> Option<PathBuf> {
    let verbatim = path.as_os_str().as_encoded_bytes().starts_with(br"\\?\");
    let path = if verbatim {
        path.to_path_buf()
    } else {
        std::path::absolute(path).ok()?
    };
    Some(collapsed(&path))
}

/// `.` and `..` taken away by the text alone, which Windows does not do for a
/// `\\?\` path.
fn collapsed(path: &Path) -> PathBuf {
    let mut kept: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(kept.last(), Some(Component::Normal(_))) {
                    kept.pop();
                }
            }
            other => kept.push(other),
        }
    }
    kept.iter().collect()
}

/// The path a link in `folder` leads to.
fn followed(folder: &Path, target: &Path) -> PathBuf {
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
    collapsed(&folder.join(target))
}

/// What a drive letter made by `subst` stands for.
fn substituted(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return None;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return None;
    };
    let device: Vec<u16> = device_of(letter)?.encode_wide().collect();
    // A volume leads to a device, a substituted drive to another path.
    let nt: Vec<u16> = r"\??\".encode_utf16().collect();
    let target = device.strip_prefix(&nt[..])?;
    let share = target
        .get(..4)
        .filter(|start| OsString::from_wide(start).eq_ignore_ascii_case(r"UNC\"));
    let mut stands_for = match share.map(|share| &target[share.len()..]) {
        Some(rest) => {
            let mut path = OsString::from(r"\\");
            path.push(OsString::from_wide(rest));
            PathBuf::from(path)
        }
        None => PathBuf::from(OsString::from_wide(target)),
    };
    // Without the root of the drive, which the target replaces.
    stands_for.extend(components.skip(1));
    Some(stands_for)
}

pub(super) struct Entry {
    /// As the disk spells it.
    pub name: OsString,
    pub attributes: u32,
    /// Stands for another path: not a placeholder of a file in the cloud.
    pub link: bool,
}

impl Entry {
    fn new(name: OsString, attributes: u32, tag: u32) -> Self {
        let reparse = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        Self {
            name,
            attributes,
            link: reparse && is_link(tag),
        }
    }
}

/// What is at `path` itself, whose folder is already a real position. The
/// listing of the folder tells it, or else the entry opened by itself.
pub(super) fn entry(path: &Path) -> io::Result<Entry> {
    match listed(path) {
        Err(error) if !is_absence(&error) => opened(path),
        answer => answer,
    }
}

/// Opened without following it, and without asking for any access: the name can
/// be read of what may not be opened, and nothing is downloaded.
fn open(path: &Path, flags: u32) -> io::Result<OwnedHandle> {
    let name = verbatim(path);
    // SAFETY: `name` is null-terminated and the pointers may be null.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | flags,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so the handle is open and owned by nobody else.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn opened(path: &Path) -> io::Result<Entry> {
    opened_asking(path, &tag_info)
}

fn tag_info(handle: &OwnedHandle) -> io::Result<FILE_ATTRIBUTE_TAG_INFO> {
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: the handle is open and `tag` is writable for the size passed.
    let read = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut tag).cast(),
            mem::size_of_val(&tag) as u32,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(tag)
}

/// [`opened`], with the question about the reparse point handed in.
pub(super) fn opened_asking(
    path: &Path,
    ask: &dyn Fn(&OwnedHandle) -> io::Result<FILE_ATTRIBUTE_TAG_INFO>,
) -> io::Result<Entry> {
    let handle = open(path, FILE_FLAG_OPEN_REPARSE_POINT)?;
    let mut basic = FILE_BASIC_INFO::default();
    // SAFETY: the handle is open and `basic` is writable for the size passed.
    let read = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileBasicInfo,
            (&raw mut basic).cast(),
            mem::size_of_val(&basic) as u32,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    // Not asked for otherwise: a file system without reparse points refuses the question.
    let tag = if basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        0
    } else {
        ask(&handle)?.ReparseTag
    };
    let real = name_of(handle.as_raw_handle(), VOLUME_NAME_GUID)
        .or_else(|_| name_of(handle.as_raw_handle(), VOLUME_NAME_DOS))?;
    let name = real.file_name().unwrap_or_default().to_os_string();
    Ok(Entry::new(name, basic.FileAttributes, tag))
}

/// The real name of the root of a volume.
fn volume_name_of(root: &Path) -> io::Result<PathBuf> {
    let handle = open(root, 0)?;
    // A share has no volume name.
    name_of(handle.as_raw_handle(), VOLUME_NAME_GUID)
        .or_else(|_| name_of(handle.as_raw_handle(), VOLUME_NAME_DOS))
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
            // One spelling: no separator at the end but that of a root.
            return Ok(path.components().collect());
        }
        name.resize(length + 1, 0);
    }
}

/// The name an entry has in the listing of its folder, and its attributes.
fn listed(path: &Path) -> io::Result<Entry> {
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
    Ok(Entry::new(
        OsString::from_wide(name),
        data.dwFileAttributes,
        data.dwReserved0,
    ))
}

/// A path of a server, by its spelling or by its drive letter.
pub(super) fn is_remote(path: &Path) -> bool {
    let mut path = path.to_path_buf();
    for _ in 0..=MOST_LINKS {
        path = known_case(path);
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return false;
        };
        match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return true,
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => match substituted(&path) {
                Some(target) => path = target,
                None => {
                    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
                    // SAFETY: `root` is null-terminated.
                    return unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE };
                }
            },
            _ => return false,
        }
    }
    false
}

/// The path of a profile or of a synced folder. One whose variables are meant to
/// be expanded, and that names one that is not set, cannot be told: whoever has
/// it set may be led elsewhere than to a folder of that literal name.
pub(super) fn located(value: &Written) -> Result<Option<PathBuf>, ()> {
    if value.expands && names_unset_variable(&value.text) {
        return Err(());
    }
    cleaned(&value.text, value.expands)
}

/// Whether some `%name%` of the text stands for nothing, read as
/// `ExpandEnvironmentStringsW` reads it.
fn names_unset_variable(text: &OsStr) -> bool {
    let units: Vec<u16> = text.encode_wide().take_while(|&unit| unit != 0).collect();
    let percent = |unit: &u16| *unit == u16::from(b'%');
    let next = |from: usize| Some(from + units[from..].iter().position(percent)?);
    let mut opening = next(0);
    while let Some(start) = opening {
        let Some(end) = next(start + 1) else {
            break;
        };
        // Two signs side by side name nothing, and the second may open a name.
        if end == start + 1 {
            opening = Some(end);
            continue;
        }
        let variable = &units[start..=end];
        if expanded(variable).is_none_or(|value| value == variable) {
            return true;
        }
        opening = next(end + 1);
    }
    false
}

/// A path as programs write them in the registry: perhaps quoted, with forward
/// slashes or separators at the end, and with environment variables if
/// `expands`. `Ok(None)`
/// if it is empty or cannot be a path of this PC, and an error if it may be one
/// that cannot be told from here.
pub(super) fn cleaned(raw: &OsStr, expands: bool) -> Result<Option<PathBuf>, ()> {
    let mut units: Vec<u16> = raw.encode_wide().take_while(|&unit| unit != 0).collect();
    let space = |unit: &u16| *unit == u16::from(b' ') || *unit == u16::from(b'\t');
    let Some(start) = units.iter().position(|unit| !space(unit)) else {
        return Ok(None);
    };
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
    if units.is_empty() {
        return Ok(None);
    }
    let mut units = if expands {
        expanded(&units).ok_or(())?
    } else {
        units
    };
    for unit in &mut units {
        if *unit == u16::from(b'/') {
            *unit = u16::from(b'\\');
        }
    }
    let path = known_case(PathBuf::from(OsString::from_wide(&units)));
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        // From the root of the current drive it is somewhere; otherwise it is
        // no path at all.
        return if path.has_root() { Err(()) } else { Ok(None) };
    };
    // Not relative to a drive, and of the devices only the volumes.
    let named = match prefix.kind() {
        Prefix::DeviceNS(_) => false,
        Prefix::Verbatim(name) => names_volume(name),
        _ => true,
    };
    if !named || !path.has_root() {
        return Err(());
    }
    let whole = std::path::absolute(&path).map_err(|_| ())?;
    Ok(Some(whole.components().collect()))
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

/// What the registry names, and the folder Windows names for OneDrive.
pub(super) fn synced_folders(mut found: Vec<Written>, known: Option<PathBuf>) -> Vec<Written> {
    found.extend(known.map(|folder| Written {
        text: folder.into_os_string(),
        expands: false,
    }));
    found
}

/// Where the volumes are mounted whose own folders count.
pub(super) fn mounts(hops: &[PathBuf], windows: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let (links, folder) = hops.split_at(hops.len().saturating_sub(1));
    let paths = links.iter().map(PathBuf::as_path).chain([windows]);
    for path in paths.chain(folder.iter().map(PathBuf::as_path)) {
        let root = path.ancestors().last().unwrap_or(path).to_path_buf();
        if !found.contains(&root) {
            found.push(root);
        }
    }
    found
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
    fn pc(&self, hops: &[PathBuf]) -> io::Result<Pc> {
        let KnownFolders {
            windows,
            profile,
            local,
            program_files,
            folders,
            app_data,
        } = known_folders(&known_folder)?;

        let mut data = vec![local.join("Unhoard")];
        if let Some(scans) = Store::for_user() {
            data.extend(scans.dir.parent().map(Path::to_path_buf));
        }
        let program = std::env::current_exe()?;

        let synced = synced_folders(sync_roots()?, known_folder(&FOLDERID_SkyDrive)?);

        let volumes = mounts(hops, &windows)
            .into_iter()
            .map(|root| {
                let volume = volume_of(&root).map_err(io::Error::other)?;
                // Drives of cloud services that register no synced folder.
                let cloud = volume.label.starts_with("Google Drive")
                    || volume.file_system.starts_with("FUSE");
                Ok(Mount { root, cloud })
            })
            .collect::<io::Result<_>>()?;

        Ok(Pc {
            windows,
            volumes,
            program_files,
            folders,
            app_data,
            profile,
            profiles: profile_folders()?,
            installs: install_locations()?,
            synced,
            data,
            program: Some(program),
        })
    }
}

pub(super) struct KnownFolders {
    pub windows: PathBuf,
    pub profile: PathBuf,
    pub local: PathBuf,
    pub program_files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
    pub app_data: Vec<PathBuf>,
}

/// The folders Windows is asked for, through `find`.
pub(super) fn known_folders(
    find: &dyn Fn(&GUID) -> io::Result<Option<PathBuf>>,
) -> io::Result<KnownFolders> {
    let required = |id: &GUID| {
        find(id)?.ok_or_else(|| io::Error::other("Windows lacks one of its own folders"))
    };
    let windows = required(&FOLDERID_Windows)?;
    let profile = required(&FOLDERID_Profile)?;
    let local = required(&FOLDERID_LocalAppData)?;

    let mut program_files = vec![
        required(&FOLDERID_ProgramFiles)?,
        required(&FOLDERID_ProgramFilesX86)?,
    ];
    // Not told to a 32-bit process.
    program_files.extend(find(&FOLDERID_ProgramFilesX64)?);
    let mut app_data = vec![local.clone()];
    // The AppData around the three, unless Local was moved out of it.
    let around = local.parent().filter(|folder| {
        let name = folder.file_name();
        name.is_some_and(|name| name.eq_ignore_ascii_case("AppData"))
    });
    app_data.extend(around.map(Path::to_path_buf));
    let mut folders = vec![required(&FOLDERID_UserProfiles)?, local.clone()];
    folders.extend(around.map(Path::to_path_buf));
    for id in [
        &FOLDERID_ProgramData,
        &FOLDERID_RoamingAppData,
        &FOLDERID_LocalAppDataLow,
    ] {
        let folder = required(id)?;
        app_data.push(folder.clone());
        folders.push(folder);
    }
    for (id, name) in [
        (&FOLDERID_Desktop, "Desktop"),
        (&FOLDERID_Documents, "Documents"),
        (&FOLDERID_Downloads, "Downloads"),
        (&FOLDERID_Pictures, "Pictures"),
        (&FOLDERID_Music, "Music"),
        (&FOLDERID_Videos, "Videos"),
    ] {
        folders.push(find(id)?.unwrap_or_else(|| profile.join(name)));
    }
    Ok(KnownFolders {
        windows,
        profile,
        local,
        program_files,
        folders,
        app_data,
    })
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

    /// A value that is text; `None` if there is none, and `InvalidData` if it is
    /// of another type.
    fn text(&self, name: &OsStr) -> io::Result<Option<Written>> {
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
                    return value_text(kind, &data[..size as usize / 2])
                        .map_err(|()| io::ErrorKind::InvalidData.into());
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

/// The text of a value of the registry.
pub(super) fn value_text(kind: u32, data: &[u16]) -> Result<Option<Written>, ()> {
    if kind != REG_SZ && kind != REG_EXPAND_SZ {
        return if data.is_empty() { Ok(None) } else { Err(()) };
    }
    let end = data.iter().position(|&unit| unit == 0);
    let data = &data[..end.unwrap_or(data.len())];
    Ok(Some(Written {
        text: OsString::from_wide(data),
        expands: kind == REG_EXPAND_SZ,
    }))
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
                match program.text("InstallLocation".as_ref()) {
                    // One program that wrote it wrong must not stop the others.
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
                    folder => found.extend(folder?.map(|folder| folder.text)),
                }
                Ok(())
            })?;
        }
    }
    Ok(found)
}

fn profile_folders() -> io::Result<Vec<Written>> {
    let mut found = Vec::new();
    each_subkey(HKEY_LOCAL_MACHINE, PROFILES, KEY_WOW64_64KEY, |profile| {
        found.extend(profile.text("ProfileImagePath".as_ref())?);
        Ok(())
    })?;
    Ok(found)
}

fn sync_roots() -> io::Result<Vec<Written>> {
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
