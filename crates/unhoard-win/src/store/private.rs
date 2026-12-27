//! The folder of the saved scans: where it really is, and whose it is.
//!
//! The process may run elevated while any program of the user can replace a folder of the
//! profile with a link. Links higher up are followed, as people move their profile to another
//! disk that way, but only to local volumes; the program's own folders and files may not be
//! links at all.
//!
//! A check holds only for what was checked. So one path is resolved, to the folder above the
//! program's own; everything below is opened relative to an open folder, checked on its handle
//! and used only through it, and a folder or file swapped later has no effect.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::mem::{self, offset_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, FileRenameInformation,
    FileRenameInformationEx, NtCreateFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_NOT_SUPPORTED,
    HANDLE, LocalFree, NTSTATUS, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID,
    SetKernelObjectSecurity, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FileDispositionInfo,
    FileFullDirectoryInfo, FileFullDirectoryRestartInfo, GetDriveTypeW,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, QueryDosDeviceW, READ_CONTROL,
    SYNCHRONIZE, SetFileInformationByHandle, VOLUME_NAME_GUID, WRITE_DAC,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows_sys::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::{
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_NO_ROOT_DIR, DRIVE_REMOTE};

use crate::reparse::is_link;

const SYSTEM: &str = "S-1-5-18";
const ADMINISTRATORS: &str = "S-1-5-32-544";
/// Links followed on the way to the folder before giving up, as a loop would never end.
const MOST_LINKS: u32 = 32;
/// The most a reparse point can hold.
const REPARSE_BYTES: usize = 16 * 1024;

/// Every other program may keep using what is opened with this.
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
/// Without sharing deletion a folder cannot be renamed or removed while it is open.
const SHARE_FOLDER: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

/// The folder of the saved scans, open and checked.
pub(super) struct Folder {
    /// While it is open neither it nor any folder above can be renamed.
    handle: File,
    /// What it was asked for as, for messages.
    path: PathBuf,
}

/// Opens `dir`, whose last two folders are the program's own. With `make` those two are made
/// if missing, never anything above them, and `dir` is closed to other users.
pub(super) fn open_folder(dir: &Path, user: &str, make: bool) -> io::Result<Folder> {
    open_folder_if(dir, user, make, on_this_computer)
}

/// [`open_folder`], going on only if `accept` takes the folder above the program's own.
fn open_folder_if(
    dir: &Path,
    user: &str,
    make: bool,
    accept: fn(&File) -> io::Result<()>,
) -> io::Result<Folder> {
    let dir = std::path::absolute(dir)?;
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let above = dir.parent().ok_or_else(invalid)?;
    let base = above.parent().ok_or_else(invalid)?;
    let above_name = above.file_name().ok_or_else(invalid)?;
    let name = dir.file_name().ok_or_else(invalid)?;
    // Refused before the first of the two is made.
    child_name(above_name)?;
    child_name(name)?;

    let base = OpenOptions::new()
        .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_FOLDER)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(resolve_local(base)?)?;
    // Before anything is made or changed.
    accept(&base)?;

    let descriptor = if make {
        Some(Descriptor::private(user, "OICI")?)
    } else {
        None
    };
    let made = descriptor.as_ref();
    let outer = own_folder(&base, above_name, above, made, user, 0)?;
    let access = if make { WRITE_DAC } else { 0 };
    let inner = own_folder(&outer, name, &dir, made, user, access)?;
    if let Some(descriptor) = made {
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
        handle: inner,
        path: dir,
    })
}

/// Opens the folder `name` of `parent`, made with `descriptor` if that is given and it is
/// missing. `path` is for messages.
fn own_folder(
    parent: &File,
    name: &OsStr,
    path: &Path,
    descriptor: Option<&Descriptor>,
    user: &str,
    access: u32,
) -> io::Result<File> {
    let disposition = if descriptor.is_some() {
        FILE_OPEN_IF
    } else {
        FILE_OPEN
    };
    let folder = open_at(
        parent,
        name,
        FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | READ_CONTROL | access,
        SHARE_FOLDER,
        disposition,
        FILE_DIRECTORY_FILE,
        descriptor,
    )?;
    if folder.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refused(path, "is a link"));
    }
    if !trusted_owner(&owner(&folder)?, user) {
        return Err(refused(path, "belongs to another user"));
    }
    Ok(folder)
}

impl Folder {
    /// Opens a file of the folder for reading: a real one, of the user.
    pub(super) fn open_file(&self, name: &OsStr, user: &str) -> io::Result<File> {
        let file = open_at(
            &self.handle,
            name,
            FILE_GENERIC_READ,
            SHARE_ALL,
            FILE_OPEN,
            0,
            None,
        )?;
        if !is_own_file(&file, &file.metadata()?, user)? {
            return Err(refused(&self.path.join(name), "is not a file of this user"));
        }
        Ok(file)
    }

    /// A new file that only the user, the system and the administrators can open.
    pub(super) fn create_file(&self, name: &OsStr, user: &str) -> io::Result<Provisional> {
        let descriptor = Descriptor::private(user, "")?;
        let file = open_at(
            &self.handle,
            name,
            FILE_GENERIC_WRITE | DELETE,
            // It takes its final name while still open, and may be read under it at once.
            FILE_SHARE_READ,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
            Some(&descriptor),
        )?;
        Ok(Provisional {
            file,
            renamed: false,
        })
    }

    /// The names of what is in the folder.
    pub(super) fn names(&self) -> io::Result<Vec<OsString>> {
        const NAME: usize = offset_of!(FILE_FULL_DIR_INFO, FileName);
        const LENGTH: usize = offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
        // In 8-byte units, so that entries are aligned.
        let mut buffer = vec![0u64; 8 * 1024];
        let size = mem::size_of_val(&buffer[..]);
        let mut names = Vec::new();
        let mut class = FileFullDirectoryRestartInfo;
        loop {
            // SAFETY: the handle is open for listing and `buffer` is writable for `size` bytes.
            let read = unsafe {
                GetFileInformationByHandleEx(
                    self.handle.as_raw_handle(),
                    class,
                    buffer.as_mut_ptr().cast(),
                    size as u32,
                )
            };
            if read == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    return Ok(names);
                }
                return Err(error);
            }
            class = FileFullDirectoryInfo;
            // SAFETY: the buffer is initialized, and any bytes are valid as bytes.
            let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size) };
            let mut at = 0;
            loop {
                let entry = bytes.get(at..).ok_or(io::ErrorKind::InvalidData)?;
                let short = || io::Error::from(io::ErrorKind::InvalidData);
                let next = u32_at(entry, 0).ok_or_else(short)? as usize;
                let length = u32_at(entry, LENGTH).ok_or_else(short)? as usize;
                let name = entry.get(NAME..NAME + length).ok_or_else(short)?;
                let units: Vec<u16> = name
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&pair| u16::from_le_bytes(pair))
                    .collect();
                names.push(OsString::from_wide(&units));
                if next == 0 {
                    break;
                }
                at += next;
            }
        }
    }

    /// Removes the file `name` if it is a real one of the user that `wanted` accepts. All of
    /// this is judged and done on one handle, so nothing put there meanwhile is removed.
    pub(super) fn remove_if(
        &self,
        name: &OsStr,
        user: &str,
        wanted: impl FnOnce(&Metadata) -> bool,
    ) -> io::Result<()> {
        let file = open_at(
            &self.handle,
            name,
            DELETE | FILE_READ_ATTRIBUTES | READ_CONTROL,
            SHARE_ALL,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            None,
        )?;
        let metadata = file.metadata()?;
        if is_own_file(&file, &metadata, user)? && wanted(&metadata) {
            delete(&file)?;
        }
        Ok(())
    }
}

/// A file being written under a name of its own, removed unless it is renamed.
pub(super) struct Provisional {
    pub file: File,
    renamed: bool,
}

impl Provisional {
    /// Gives the file the name `name` in its folder, replacing in one step what has it.
    pub(super) fn rename(&mut self, name: &OsStr) -> io::Result<()> {
        // With POSIX semantics a file is replaced even while others read it.
        const POSIX: u32 = 0x2;
        match set_name(&self.file, name, FileRenameInformationEx, REPLACE | POSIX) {
            Err(error) if wants_plain_rename(&error) => self.rename_plain(name),
            result => {
                self.renamed = result.is_ok();
                result
            }
        }
    }

    /// The rename every file system knows, which fails while the file it replaces is open.
    fn rename_plain(&mut self, name: &OsStr) -> io::Result<()> {
        set_name(&self.file, name, FileRenameInformation, REPLACE)?;
        self.renamed = true;
        Ok(())
    }
}

/// Replace what has the name.
const REPLACE: u32 = 0x1;

/// Whether the newer rename failed for being unknown here, as on some file systems.
fn wants_plain_rename(error: &io::Error) -> bool {
    let unknown = [
        ERROR_INVALID_PARAMETER,
        ERROR_NOT_SUPPORTED,
        ERROR_INVALID_FUNCTION,
    ];
    error
        .raw_os_error()
        .is_some_and(|code| unknown.contains(&(code as u32)))
}

/// The UTF-16 of the name of an entry in a folder: nothing that would lead elsewhere, to the
/// folder itself or to a stream of a file.
fn child_name(name: &OsStr) -> io::Result<Vec<u16>> {
    let units: Vec<u16> = name.encode_wide().collect();
    let forbidden = ['\\', '/', ':', '\0'].map(|c| c as u16);
    if units.is_empty()
        || name == "."
        || name == ".."
        || units.iter().any(|unit| forbidden.contains(unit))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(units)
}

impl Drop for Provisional {
    fn drop(&mut self) {
        if !self.renamed {
            // What stays is removed once it is old.
            let _ = delete(&self.file);
        }
    }
}

/// Opens or creates the entry `name` of the open folder `parent`. A link there is opened
/// itself, never followed.
fn open_at(
    parent: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
    descriptor: Option<&Descriptor>,
) -> io::Result<File> {
    let mut name = child_name(name)?;
    let length =
        u16::try_from(2 * name.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: descriptor.map_or(ptr::null(), |d| d.0.cast_const().cast()),
        SecurityQualityOfService: ptr::null(),
    };
    let mut handle: HANDLE = ptr::null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the outputs are writable, `attributes` with the name, folder and descriptor it
    // points to outlives the call, and there are no extended attributes.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut status,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    nt_result(result)?;
    // SAFETY: the call succeeded, so this is a handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) }.into())
}

fn nt_result(status: NTSTATUS) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: takes any status.
    let error = unsafe { RtlNtStatusToDosError(status) };
    Err(io::Error::from_raw_os_error(error as i32))
}

/// What Windows takes to rename a file within its folder.
///
/// Passed to the native call: the Win32 one takes a bare name as relative to the current
/// folder of the process, and no folder to start from.
#[repr(C)]
struct RenameInformation {
    flags: u32,
    /// Null: the name is in the folder the file is in.
    root: HANDLE,
    /// In bytes.
    length: u32,
    name: [u16; 64],
}

fn set_name(file: &File, name: &OsStr, class: i32, flags: u32) -> io::Result<()> {
    let mut information = RenameInformation {
        flags,
        root: ptr::null_mut(),
        length: 0,
        name: [0; 64],
    };
    let units = child_name(name)?;
    information
        .name
        .get_mut(..units.len())
        .ok_or(io::ErrorKind::InvalidInput)?
        .copy_from_slice(&units);
    information.length = 2 * units.len() as u32;
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open with the right to delete, and `information` is readable for
    // its size and laid out as the class requires.
    let result = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut status,
            (&raw const information).cast(),
            mem::size_of::<RenameInformation>() as u32,
            class,
        )
    };
    nt_result(result)
}

/// Removes an open file, whatever its name is by now.
fn delete(file: &File) -> io::Result<()> {
    let information = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the handle is open with the right to delete, and `information` is readable for
    // the size passed.
    let set = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const information).cast(),
            mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn is_own_file(file: &File, metadata: &Metadata, user: &str) -> io::Result<bool> {
    Ok(metadata.is_file()
        && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
        && trusted_owner(&owner(file)?, user))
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
    let target = &target[..end];
    let starts = |prefix: &str| target.starts_with(&wide(prefix));
    if starts(r"\??\") {
        return nt_path(target).map(Root::Substitute);
    }
    let root = format!(r"{letter}:\");
    let terminated: Vec<u16> = root.encode_utf16().chain([0]).collect();
    // SAFETY: `terminated` is null-terminated.
    let kind = unsafe { GetDriveTypeW(terminated.as_ptr()) };
    if kind == DRIVE_REMOTE || starts(r"\Device\Mup") || starts(r"\Device\LanmanRedirector") {
        return Err(network());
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
        Err(network())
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
fn substitute_name(tag: u32, data: &[u8]) -> Option<(Vec<u16>, bool)> {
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
fn joined(parent: &Path, name: &[u16]) -> PathBuf {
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

/// Fails unless the open folder is on a volume this computer has: only those have a GUID.
fn on_this_computer(folder: &File) -> io::Result<()> {
    // Only whether there is such a path matters: too little room for one still says so.
    let mut path = [0u16; 1];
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
    Ok(())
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

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    data.get(at..at + 2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16_at(data, at)?) | u32::from(u16_at(data, at + 2)?) << 16)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};

    use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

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

    /// Makes the empty folder at `path` a junction to `target`, in place, as any program of
    /// the user may while others hold it open.
    fn turn_into_junction(path: &Path, target: &Path) {
        let folder = OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .unwrap();
        let name: Vec<u16> = std::ffi::OsStr::new(r"\??\")
            .encode_wide()
            .chain(target.as_os_str().encode_wide())
            .collect();
        let bytes = 2 * name.len() as u16;
        let mut data = Vec::new();
        data.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        for field in [bytes + 12, 0, 0, bytes, bytes + 2, 0] {
            data.extend(field.to_le_bytes());
        }
        data.extend(
            name.iter()
                .chain(&[0, 0])
                .flat_map(|unit| unit.to_le_bytes()),
        );
        let mut written = 0;
        // SAFETY: the handle is open for writing and `data` is readable for its length.
        let set = unsafe {
            DeviceIoControl(
                folder.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                data.as_ptr().cast(),
                data.len() as u32,
                ptr::null_mut(),
                0,
                &mut written,
                ptr::null_mut(),
            )
        };
        assert_ne!(set, 0, "{}", io::Error::last_os_error());
    }

    #[test]
    fn a_folder_turned_into_a_junction_after_the_check_leads_nowhere() {
        // Were the name of an entry appended to the target, the two would differ.
        for end in ["", r"\"] {
            let temporary = tempfile::TempDir::new().unwrap();
            let elsewhere = temporary.path().join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            let dir = temporary.path().join("Unhoard").join("scans");
            let user = current_user().unwrap();
            let folder = open_folder(&dir, &user, true).unwrap();
            // What an open or a removal that followed the junction would find.
            fs::write(elsewhere.join("kept"), "theirs").unwrap();
            // And what one that appended the name to the target would.
            let sibling = temporary.path().join("elsewherekept");
            fs::write(&sibling, "sibling").unwrap();
            let names = |path: &Path| {
                let mut names: Vec<_> = fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect();
                names.sort();
                names
            };
            let untouched = || {
                assert_eq!(names(&elsewhere), ["kept"], "{end:?}");
                assert_eq!(fs::read(elsewhere.join("kept")).unwrap(), b"theirs");
                let top = ["Unhoard", "elsewhere", "elsewherekept"];
                assert_eq!(names(temporary.path()), top, "{end:?}");
                assert_eq!(fs::read(&sibling).unwrap(), b"sibling", "{end:?}");
            };

            let mut target = elsewhere.clone().into_os_string();
            target.push(end);
            turn_into_junction(&dir, Path::new(&target));
            // The junction does lead there by path.
            assert_eq!(fs::read(dir.join("kept")).unwrap(), b"theirs", "{end:?}");

            // Failing is as good as staying in the folder that was checked.
            let created = folder.create_file(OsStr::new("probe"), &user);
            untouched();
            if let Ok(mut file) = created {
                let _ = file.rename(OsStr::new("kept"));
            }
            untouched();
            if let Ok(mut file) = folder.open_file(OsStr::new("kept"), &user) {
                let mut read = String::new();
                io::Read::read_to_string(&mut file, &mut read).unwrap();
                assert!(read != "theirs" && read != "sibling", "{end:?}: {read}");
            }
            let _ = folder.remove_if(OsStr::new("kept"), &user, |_| true);
            untouched();
        }
    }

    #[test]
    fn nothing_is_made_under_a_folder_that_is_not_accepted() {
        let temporary = tempfile::TempDir::new().unwrap();
        let dir = temporary.path().join("Unhoard").join("scans");
        let user = current_user().unwrap();

        // As for a volume without a GUID, such as some memory disks.
        let refuse = |_: &File| Err(io::Error::other("no GUID"));
        let result = open_folder_if(&dir, &user, true, refuse);

        assert!(result.is_err_and(|error| error.to_string() == "no GUID"));
        assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 0);
    }

    #[test]
    fn only_a_plain_name_of_an_entry_is_taken() {
        for name in ["scans", "0123.unhd", "...", ".a", "a b"] {
            assert_eq!(child_name(OsStr::new(name)).unwrap(), wide(name), "{name}");
        }
        for name in [
            "", ".", "..", r"a\b", r"\a", "a/b", "/", ":stream", "a::$DATA", "a\0b", "\0",
        ] {
            let error = child_name(OsStr::new(name)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
    }

    #[test]
    fn a_system_without_the_newer_rename_gets_the_plain_one() {
        for code in [
            ERROR_INVALID_PARAMETER,
            ERROR_NOT_SUPPORTED,
            ERROR_INVALID_FUNCTION,
        ] {
            assert!(wants_plain_rename(&io::Error::from_raw_os_error(
                code as i32
            )));
        }
        // A file in use or closed to this user: the older way would not help.
        for code in [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION] {
            assert!(!wants_plain_rename(&io::Error::from_raw_os_error(
                code as i32
            )));
        }
    }

    #[test]
    fn the_plain_rename_replaces_in_the_same_folder() {
        let temporary = tempfile::TempDir::new().unwrap();
        let dir = temporary.path().join("Unhoard").join("scans");
        let user = current_user().unwrap();
        let folder = open_folder(&dir, &user, true).unwrap();
        fs::write(dir.join("kept"), "old").unwrap();
        let mut provisional = folder.create_file(OsStr::new("new"), &user).unwrap();
        io::Write::write_all(&mut provisional.file, b"new").unwrap();

        provisional.rename_plain(OsStr::new("kept")).unwrap();
        drop(provisional);

        assert_eq!(fs::read(dir.join("kept")).unwrap(), b"new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn an_open_folder_keeps_the_way_to_it_from_being_renamed() {
        let temporary = tempfile::TempDir::new().unwrap();
        let top = temporary.path().join("top");
        let base = top.join("base");
        fs::create_dir_all(&base).unwrap();
        let dir = base.join("Unhoard").join("scans");
        let folder = open_folder(&dir, &current_user().unwrap(), true).unwrap();

        for held in [dir.as_path(), &base.join("Unhoard"), &base, &top] {
            assert!(
                fs::rename(held, held.with_extension("moved")).is_err(),
                "{held:?}"
            );
        }

        drop(folder);
        fs::rename(&top, temporary.path().join("moved")).unwrap();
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
