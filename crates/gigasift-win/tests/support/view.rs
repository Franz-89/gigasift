//! A file mapped into memory and closed, as a program that reads one can leave it.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY,
    UnmapViewOfFile,
};

/// The content of a file that is not empty, for as long as this exists.
pub struct View(MEMORY_MAPPED_VIEW_ADDRESS);

impl View {
    pub fn of(path: &Path) -> Self {
        let file = File::open(path).unwrap();
        // SAFETY: the handle is open for reading, and the other pointers may be null.
        let mapping = unsafe {
            CreateFileMappingW(
                file.as_raw_handle(),
                ptr::null(),
                PAGE_READONLY,
                0,
                0,
                ptr::null(),
            )
        };
        assert!(!mapping.is_null(), "{}", io::Error::last_os_error());
        // SAFETY: the call succeeded, so this is a handle that nothing else owns.
        let mapping = unsafe { OwnedHandle::from_raw_handle(mapping) };
        // SAFETY: the mapping is open and allows reading.
        let view = unsafe { MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ, 0, 0, 0) };
        assert!(!view.Value.is_null(), "{}", io::Error::last_os_error());
        Self(view)
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: mapped by `of` and used by nothing else.
        unsafe { UnmapViewOfFile(self.0) };
    }
}
