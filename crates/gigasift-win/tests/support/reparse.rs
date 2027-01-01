//! Reparse points of any kind, as no command sets them.

use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

/// Gives a file a reparse point of the given tag, with its content and its date left as
/// they are.
pub fn set_reparse(path: &Path, tag: u32) {
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap();
    let modified = file.metadata().unwrap().modified().unwrap();
    let payload = [0u8; 16];
    let mut data = Vec::new();
    data.extend(tag.to_le_bytes());
    data.extend((payload.len() as u16).to_le_bytes());
    data.extend(0u16.to_le_bytes());
    // Only the tags of others than Microsoft name their owner.
    if tag & 0x8000_0000 == 0 {
        data.extend([7u8; 16]);
    }
    data.extend(payload);
    let mut written = 0;
    // SAFETY: the handle is open for writing and `data` is readable for its length.
    let set = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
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
    file.set_modified(modified).unwrap();
}
