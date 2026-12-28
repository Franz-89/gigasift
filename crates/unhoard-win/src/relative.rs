//! Opening by name within a folder that is already open, so that nothing swapped on the way to
//! that folder has any effect.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::mem;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT,
    FileRenameInformation, NtCreateFile, NtQueryDirectoryFile, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// Every other program may keep using what is opened with this.
pub(crate) const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
/// Without sharing deletion a folder cannot be renamed or removed while it is open. Windows
/// minds this only on a handle that may at least list the folder, not on one that only asks
/// about it.
pub(crate) const SHARE_FOLDER: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

/// The UTF-16 of the name of an entry in a folder: nothing that would lead elsewhere, to the
/// folder itself or to a stream of a file.
pub(crate) fn child_name(name: &OsStr) -> io::Result<Vec<u16>> {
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

/// Opens the entry `name` of the open folder `parent`. A link there is opened itself, never
/// followed.
pub(crate) fn open_at(
    parent: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    options: u32,
) -> io::Result<File> {
    // SAFETY: there is no descriptor.
    unsafe { open_or_make(parent, name, access, share, FILE_OPEN, options, ptr::null()) }
}

/// Opens the same file, folder or link once more, wherever it is by now: a name that is empty
/// stands for what the handle leads to.
pub(crate) fn reopen(file: &File, access: u32, share: u32, options: u32) -> io::Result<File> {
    reopen_through(file, access, share, options | FILE_OPEN_REPARSE_POINT)
}

/// [`reopen`], which unless the options say otherwise goes through the reparse point of a file,
/// so that the filter behind it gives the content. Without that filter it fails.
pub(crate) fn reopen_through(
    file: &File,
    access: u32,
    share: u32,
    options: u32,
) -> io::Result<File> {
    // SAFETY: there is no descriptor.
    unsafe {
        create_file(
            file,
            Vec::new(),
            access,
            share,
            FILE_OPEN,
            options,
            ptr::null(),
        )
    }
}

/// [`open_at`], which with another disposition also creates the entry.
///
/// # Safety
///
/// `descriptor` must be null or a valid security descriptor.
pub(crate) unsafe fn open_or_make(
    parent: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
    descriptor: *const c_void,
) -> io::Result<File> {
    let name = child_name(name)?;
    // SAFETY: as promised by the caller.
    unsafe {
        create_file(
            parent,
            name,
            access,
            share,
            disposition,
            options | FILE_OPEN_REPARSE_POINT,
            descriptor,
        )
    }
}

/// # Safety
///
/// `descriptor` must be null or a valid security descriptor.
unsafe fn create_file(
    from: &File,
    mut name: Vec<u16>,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
    descriptor: *const c_void,
) -> io::Result<File> {
    let name = unicode(&mut name)?;
    let attributes = OBJECT_ATTRIBUTES {
        Length: mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: from.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: descriptor.cast(),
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
            options | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    nt_result(result)?;
    // SAFETY: the call succeeded, so this is a handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) }.into())
}

/// Moves what `file` has open into the open folder `to`, as `name`, which must be free. `file` must
/// have been opened with the right to delete. Win32 cannot start from an open folder.
pub(crate) fn rename_into(file: &File, to: &File, name: &OsStr) -> io::Result<()> {
    const NAME: usize = mem::offset_of!(FILE_RENAME_INFORMATION, FileName);
    let name = child_name(name)?;
    let bytes = mem::size_of_val(&name[..]);
    // Never less than the structure, whose name has one character. Aligned for it.
    let size = (NAME + bytes).max(mem::size_of::<FILE_RENAME_INFORMATION>());
    let too_long = |_| io::Error::from(io::ErrorKind::InvalidInput);
    let length = u32::try_from(bytes).map_err(too_long)?;
    let whole = u32::try_from(size).map_err(too_long)?;
    let mut buffer = vec![0u64; size.div_ceil(8)];
    let information: *mut FILE_RENAME_INFORMATION = buffer.as_mut_ptr().cast();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the buffer is aligned and large enough for the structure and the name, and zeros are
    // a valid one, which replaces nothing. Both handles are open, and outlive the call.
    let result = unsafe {
        (*information).RootDirectory = to.as_raw_handle();
        (*information).FileNameLength = length;
        let start = (&raw mut (*information).FileName).cast();
        ptr::copy_nonoverlapping(name.as_ptr(), start, name.len());
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut status,
            information.cast_const().cast(),
            whole,
            FileRenameInformation,
        )
    };
    nt_result(result)
}

/// Borrows `units`, though its type does not say so. A pointer to no units must be null, as some
/// file systems look at it.
fn unicode(units: &mut [u16]) -> io::Result<UNICODE_STRING> {
    let length = u16::try_from(mem::size_of_val(units))
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    Ok(UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: if units.is_empty() {
            ptr::null_mut()
        } else {
            units.as_mut_ptr()
        },
    })
}

/// Lists what is called `name` in an open folder, in the layout of `class`. `first` starts the
/// listing, whose name then stays.
pub(crate) fn list_named(
    folder: &File,
    name: &OsStr,
    class: i32,
    first: bool,
    buffer: &mut [u64],
) -> io::Result<()> {
    let mut name = child_name(name)?;
    let name = unicode(&mut name)?;
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open and synchronous, so that the call returns only when it has
    // ended, `buffer` is writable for the size passed and the name outlives the call.
    let result = unsafe {
        NtQueryDirectoryFile(
            folder.as_raw_handle(),
            ptr::null_mut(),
            None,
            ptr::null(),
            &mut status,
            buffer.as_mut_ptr().cast(),
            mem::size_of_val(buffer) as u32,
            class,
            0,
            &name,
            first.into(),
        )
    };
    nt_result(result)
}

pub(crate) fn nt_result(status: NTSTATUS) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: takes any status.
    let error = unsafe { RtlNtStatusToDosError(status) };
    Err(io::Error::from_raw_os_error(error as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_name_is_a_null_pointer() {
        let mut name = [97, 98];
        let start = name.as_mut_ptr();
        let two = unicode(&mut name).unwrap();
        assert_eq!((two.Length, two.Buffer), (4, start));
        let none = unicode(&mut []).unwrap();
        assert_eq!((none.Length, none.MaximumLength), (0, 0));
        assert!(none.Buffer.is_null());
    }

    #[test]
    fn only_a_plain_name_of_an_entry_is_taken() {
        for name in ["scans", "0123.unhd", "...", ".a", "a b"] {
            let units: Vec<u16> = name.encode_utf16().collect();
            assert_eq!(child_name(OsStr::new(name)).unwrap(), units, "{name}");
        }
        for name in [
            "", ".", "..", r"a\b", r"\a", "a/b", "/", ":stream", "a::$DATA", "a\0b", "\0",
        ] {
            let error = child_name(OsStr::new(name)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
    }
}
