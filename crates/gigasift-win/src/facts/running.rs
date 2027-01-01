//! The names of the programs that run.

use std::io;
use std::mem;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

/// The executable of every process, those of other users too. `None` if the list cannot be read
/// to its end.
pub(super) fn running() -> Option<Vec<String>> {
    // SAFETY: a snapshot of the processes takes no pointer.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: the call succeeded, so the handle is open and owned by nobody else.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(handle) };
    // SAFETY: integers and an array of them.
    let mut process: PROCESSENTRY32W = unsafe { mem::zeroed() };
    process.dwSize = mem::size_of_val(&process) as u32;
    let mut names = Vec::new();
    // SAFETY: the snapshot is open and `process` is writable, with its size set.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut process) };
    while more != 0 {
        let name = &process.szExeFile;
        let length = name.iter().position(|&unit| unit == 0);
        names.push(String::from_utf16_lossy(
            &name[..length.unwrap_or(name.len())],
        ));
        // SAFETY: as for the first.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut process) };
    }
    let ended = io::Error::last_os_error().raw_os_error() == Some(ERROR_NO_MORE_FILES as i32);
    ended.then_some(names)
}
