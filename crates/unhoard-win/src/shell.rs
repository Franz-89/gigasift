//! Read-only Shell and clipboard commands.

use std::{
    ffi::{OsString, c_void},
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::Path,
    ptr::{null, null_mut},
    slice,
};

use crate::{act::disk_path, walk::verbatim};
use windows_sys::{
    Win32::{
        Foundation::{GlobalFree, HGLOBAL, HWND},
        Globalization::lstrlenW,
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::CF_UNICODETEXT,
            SystemServices::{SFGAO_FILESYSTEM, SFGAO_FOLDER},
        },
        UI::{
            Shell::{self, Common::ITEMIDLIST},
            WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, SW_SHOWNORMAL},
        },
    },
    w,
};

struct TaskMemory<T>(*mut T);

impl<T> Drop for TaskMemory<T> {
    fn drop(&mut self) {
        // SAFETY: The Shell allocated this buffer with the COM task allocator.
        unsafe { CoTaskMemFree(self.0.cast()) };
    }
}

fn status(result: i32) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::from_raw_os_error(result))
    } else {
        Ok(())
    }
}

fn file_system_path(id: &TaskMemory<ITEMIDLIST>) -> io::Result<OsString> {
    let mut name = TaskMemory::<u16>(null_mut());
    // SAFETY: The item ID is live and name is a writable output slot.
    status(unsafe { Shell::SHGetNameFromIDList(id.0, Shell::SIGDN_FILESYSPATH, &mut name.0) })?;
    if name.0.is_null() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: The Shell returned an owned, NUL-terminated UTF-16 string.
    Ok(unsafe { OsString::from_wide(slice::from_raw_parts(name.0, lstrlenW(name.0) as usize)) })
}

/// The calling thread owns the window and has initialized COM as an STA.
pub fn choose_folder(owner: HWND) -> io::Result<Option<Vec<u8>>> {
    let mut display = [0; 260];
    let request = Shell::BROWSEINFOW {
        hwndOwner: owner,
        pszDisplayName: display.as_mut_ptr(),
        ulFlags: Shell::BIF_NEWDIALOGSTYLE
            | Shell::BIF_NONEWFOLDERBUTTON
            | Shell::BIF_RETURNONLYFSDIRS
            | Shell::BIF_EDITBOX,
        ..Default::default()
    };
    // SAFETY: The request lives through the modal loop. It has no callback or borrowed UI data.
    let id = TaskMemory(unsafe { Shell::SHBrowseForFolderW(&request) });
    if id.0.is_null() {
        return Ok(None);
    }
    let path = file_system_path(&id).map_err(|_| io::ErrorKind::InvalidInput)?;
    if !Path::new(&path).is_absolute() || path.as_encoded_bytes().starts_with(br"\\.\") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(Some(path.into_encoded_bytes()))
}

struct Apartment;

impl Apartment {
    fn enter() -> io::Result<Self> {
        // SAFETY: This initializes COM on the calling thread. The reserved pointer is null.
        status(unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) })?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This balances successful initialization on this thread.
        unsafe { CoUninitialize() };
    }
}

fn shell_path(parts: &[Vec<u8>]) -> Vec<u16> {
    disk_path(parts)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect()
}

fn parse_item(path: &[u16], folder: bool) -> io::Result<TaskMemory<ITEMIDLIST>> {
    let mut id = TaskMemory(null_mut());
    let mut flags = 0;
    let want = SFGAO_FILESYSTEM | SFGAO_FOLDER;
    // SAFETY: The path is terminated and both output slots are writable.
    status(unsafe {
        Shell::SHParseDisplayName(path.as_ptr(), null_mut(), &mut id.0, want, &mut flags)
    })?;
    if id.0.is_null() || flags & SFGAO_FILESYSTEM == 0 || folder && flags & SFGAO_FOLDER == 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(id)
}

/// Opens a folder, or selects a file inside its containing folder. Call off the UI thread.
pub fn open_in_explorer(parts: &[Vec<u8>], folder: bool) -> io::Result<()> {
    let _apartment = Apartment::enter()?;
    let path = shell_path(parts);
    let id = parse_item(&path, folder).or_else(|error| {
        // Some Shell parsers only accept the DOS or UNC spelling.
        let prefix: Vec<_> = r"\\?\".encode_utf16().collect();
        let unc: Vec<_> = r"UNC\".encode_utf16().collect();
        let dos = path.strip_prefix(prefix.as_slice()).ok_or(error)?;
        let ordinary = if let Some(tail) = dos.strip_prefix(unc.as_slice()) {
            [u16::from(b'\\'); 2]
                .into_iter()
                .chain(tail.iter().copied())
                .collect()
        } else if dos.get(1) == Some(&u16::from(b':')) {
            dos.to_vec()
        } else {
            return Err(io::ErrorKind::NotFound.into());
        };
        parse_item(&ordinary, folder)
    })?;
    // Reject a Shell parser that silently normalized a name to another item.
    let returned = file_system_path(&id)?;
    if !verbatim(Path::new(&returned))
        .encode_wide()
        .chain([0])
        .eq(path)
    {
        return Err(io::ErrorKind::NotFound.into());
    }
    if !folder {
        // SAFETY: The absolute ID is live. A count of zero selects that single item.
        return status(unsafe { Shell::SHOpenFolderAndSelectItems(id.0, 0, null(), 0) });
    }
    let mut request = Shell::SHELLEXECUTEINFOW {
        cbSize: size_of::<Shell::SHELLEXECUTEINFOW>() as u32,
        fMask: Shell::SEE_MASK_IDLIST | Shell::SEE_MASK_NOASYNC | Shell::SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpIDList: id.0.cast(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: The request, absolute folder ID and verb stay live through the call.
    if unsafe { Shell::ShellExecuteExW(&mut request) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn clipboard_text(parts: &[Vec<u8>]) -> Vec<u16> {
    shell_path(parts)
}

struct ClipboardOwner(HWND);

impl Drop for ClipboardOwner {
    fn drop(&mut self) {
        // SAFETY: The service thread owns this message-only window.
        unsafe { DestroyWindow(self.0) };
    }
}

struct Clipboard;

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: This thread opened the clipboard.
        unsafe { CloseClipboard() };
    }
}

struct ClipboardData(HGLOBAL);

impl Drop for ClipboardData {
    fn drop(&mut self) {
        // SAFETY: This handle is unlocked and still owned here.
        unsafe { GlobalFree(self.0) };
    }
}

/// Copies the verbatim UTF-16 path. Call off the UI thread.
pub fn copy_path(parts: &[Vec<u8>]) -> io::Result<()> {
    let text = clipboard_text(parts);
    // SAFETY: The system class is static. No creation payload or callback is passed.
    let owner = ClipboardOwner(unsafe {
        CreateWindowExW(
            0,
            w!("STATIC"),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null::<c_void>(),
        )
    });
    if owner.0.is_null() {
        std::mem::forget(owner);
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The allocation size is the UTF-16 buffer size, including its terminator.
    let data = ClipboardData(unsafe { GlobalAlloc(GMEM_MOVEABLE, size_of_val(text.as_slice())) });
    if data.0.is_null() {
        std::mem::forget(data);
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The handle is live and on success provides room for all text units.
    unsafe {
        let buffer = GlobalLock(data.0).cast::<u16>();
        if buffer.is_null() {
            return Err(io::Error::last_os_error());
        }
        buffer.copy_from_nonoverlapping(text.as_ptr(), text.len());
        GlobalUnlock(data.0);
    }
    // SAFETY: The live owner belongs to this service thread.
    if unsafe { OpenClipboard(owner.0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _clipboard = Clipboard;
    // SAFETY: This thread holds the clipboard open. The buffer is unlocked and movable.
    if unsafe {
        EmptyClipboard() == 0 || SetClipboardData(u32::from(CF_UNICODETEXT), data.0).is_null()
    } {
        return Err(io::Error::last_os_error());
    }
    std::mem::forget(data);
    Ok(())
}

#[cfg(test)]
#[test]
fn shell_and_clipboard_keep_long_paths_trailing_dots_and_unpaired_surrogates() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    let name = OsString::from_wide(&[0xd800, b'.' as u16]);
    let directory = "a".repeat(270);
    let parts = vec![
        b"X:\\".to_vec(),
        directory.as_bytes().to_vec(),
        name.as_encoded_bytes().to_vec(),
    ];
    let mut expected: Vec<_> = format!(r"\\?\X:\{directory}\").encode_utf16().collect();
    expected.extend([0xd800, b'.' as u16, 0]);
    assert_eq!(shell_path(&parts), expected);
    assert_eq!(clipboard_text(&parts), expected);
}
