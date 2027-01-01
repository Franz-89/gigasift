//! Turns a folder into a link where it is, as no command does.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_ATTRIBUTES,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;

/// Makes a junction at `link`, where nothing is, to `target`, which need not be there.
#[allow(dead_code, reason = "not every test does")]
pub fn junction(link: &Path, target: &Path) {
    fs::create_dir(link).unwrap_or_else(|error| panic!("{}: {error}", link.display()));
    // A junction keeps its target without what makes a path verbatim. A name need not be text.
    let units: Vec<u16> = target.as_os_str().encode_wide().collect();
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    let plain = units.strip_prefix(&prefix[..]).unwrap_or(&units);
    turn_into_junction(link, Path::new(&OsString::from_wide(plain)));
}

/// Makes the empty folder at `path` a junction to `target`, in place, as any program of the
/// user may while others hold it open. `target` is what follows `\??\`.
#[allow(dead_code, reason = "not every test does")]
pub fn turn_into_junction(path: &Path, target: &Path) {
    let folder = OpenOptions::new()
        // No way of sharing the folder keeps anyone from this.
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap();
    set_junction(&folder, target).unwrap();
}

/// The same with a folder that is open, for writing or only for writing its attributes.
#[allow(dead_code, reason = "not every test does")]
pub fn set_junction(folder: &File, target: &Path) -> io::Result<()> {
    let name: Vec<u16> = r"\??\"
        .encode_utf16()
        .chain(target.as_os_str().encode_wide())
        .collect();
    let bytes = 2 * name.len() as u16;
    let mut data = Vec::new();
    data.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    for field in [bytes + 12, 0, 0, bytes, bytes + 2, 0] {
        data.extend(field.to_le_bytes());
    }
    let units = name.iter().chain(&[0, 0]);
    data.extend(units.flat_map(|unit| unit.to_le_bytes()));
    let mut written = 0;
    // SAFETY: the handle is open and `data` is readable for its length.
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
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
