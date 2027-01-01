//! Read-only Shell and clipboard commands.

use std::{
    ffi::{OsStr, OsString, c_void},
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, Prefix},
    ptr::{null, null_mut},
    slice,
};

use crate::{
    act::{
        disk_path,
        places::system::{names_volume, same_name},
    },
    locate::loses_a_name,
    walk::{os_name, verbatim},
};
use windows::Win32::{
    Foundation::{ERROR_CANCELLED, HWND as ComWindow},
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::Shell::{
        FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST,
        FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    },
};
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

impl TaskMemory<u16> {
    fn path(&self) -> io::Result<OsString> {
        if self.0.is_null() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: The Shell returned an owned, NUL-terminated UTF-16 string.
        Ok(
            unsafe {
                OsString::from_wide(slice::from_raw_parts(self.0, lstrlenW(self.0) as usize))
            },
        )
    }
}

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
    name.path()
}

/// The calling thread owns the window and has initialized COM as an STA.
pub fn choose_folder(owner: HWND) -> io::Result<Option<Vec<u8>>> {
    let error = |e: windows::core::Error| io::Error::from_raw_os_error(e.code().0);
    // SAFETY: The calling thread is an STA and no outer COM object is supplied.
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }.map_err(error)?;
    // SAFETY: The dialog is live and owned by this STA.
    let options = unsafe { dialog.GetOptions() }.map_err(error)?;
    // SAFETY: The dialog is live and these flags apply to a file open dialog.
    unsafe {
        dialog.SetOptions(
            options
                | FOS_PICKFOLDERS
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_NOCHANGEDIR
                | FOS_DONTADDTORECENT,
        )
    }
    .map_err(error)?;
    // SAFETY: The owner is live at entry. No callback or borrowed UI state enters the modal loop.
    if let Err(failure) = unsafe { dialog.Show(Some(ComWindow(owner))) } {
        if failure.code() == ERROR_CANCELLED.to_hresult() {
            return Ok(None);
        }
        return Err(error(failure));
    }
    // SAFETY: Show succeeded. COM owns the returned item and transfers the path buffer.
    let name = unsafe {
        dialog
            .GetResult()
            .and_then(|item| item.GetDisplayName(SIGDN_FILESYSPATH))
    }
    .map_err(error)?;
    picked_path(TaskMemory(name.0).path()?).map(Some)
}

fn picked_path(name: OsString) -> io::Result<Vec<u8>> {
    let path = Path::new(&name);
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let disk = match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => path.is_absolute(),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            !server.is_empty() && !share.is_empty()
        }
        Prefix::Verbatim(volume) => {
            names_volume(volume) && path.components().nth(1) == Some(Component::RootDir)
        }
        Prefix::DeviceNS(_) => false,
    };
    if !disk {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(if needs_verbatim(path) {
        verbatim(path)
    } else {
        name
    }
    .into_encoded_bytes())
}

fn needs_verbatim(path: &Path) -> bool {
    loses_a_name(path)
        || std::path::absolute(path)
            .is_ok_and(|full| full.as_os_str().as_encoded_bytes().starts_with(br"\\.\"))
}

pub(crate) fn ordinary_path(path: &OsStr) -> Option<OsString> {
    let tail = path.as_encoded_bytes().strip_prefix(br"\\?\")?;
    if tail
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(br"UNC\"))
    {
        let mut path = OsString::from(r"\\");
        path.push(os_name(&tail[4..]));
        Some(path)
    } else {
        (tail.get(1) == Some(&b':')).then(|| os_name(tail))
    }
}

pub(crate) struct Apartment;

impl Apartment {
    pub fn enter() -> io::Result<Self> {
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
    let parse = |spelling: &[u16]| -> io::Result<_> {
        let id = parse_item(spelling, folder)?;
        // The parser can silently normalize the spelling to another item.
        if same_shell_path(&file_system_path(&id)?, &path) {
            Ok(id)
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    };
    let id = parse(&path).or_else(|error| {
        // Some Shell parsers only accept the DOS or UNC spelling.
        let exact = OsString::from_wide(&path[..path.len() - 1]);
        let ordinary = ordinary_path(&exact).ok_or(error)?;
        parse(&ordinary.encode_wide().chain([0]).collect::<Vec<_>>())
    })?;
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

/// Shows the Recycle Bin of Windows, where the user can look at it and empty it.
pub fn open_recycle_bin() -> io::Result<()> {
    open_place(w!("shell:RecycleBinFolder"))
}

/// Shows the installed programs in the settings of Windows, where they can be removed.
pub fn open_program_settings() -> io::Result<()> {
    open_place(w!("ms-settings:appsfeatures"))
}

/// `place` is static and terminated.
fn open_place(place: windows_sys::core::PCWSTR) -> io::Result<()> {
    let _apartment = Apartment::enter()?;
    let mut request = Shell::SHELLEXECUTEINFOW {
        cbSize: size_of::<Shell::SHELLEXECUTEINFOW>() as u32,
        fMask: Shell::SEE_MASK_NOASYNC | Shell::SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: place,
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: The request and its static, terminated strings stay live through the call.
    if unsafe { Shell::ShellExecuteExW(&mut request) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn same_shell_path(returned: &OsStr, path: &[u16]) -> bool {
    let returned = verbatim(Path::new(returned));
    let expected = OsString::from_wide(&path[..path.len() - 1]);
    // Ordinal Windows comparison changes only case, including on raw UTF-16 names.
    same_name(&returned, &expected)
}

fn clipboard_text(parts: &[Vec<u8>]) -> Vec<u16> {
    let path = disk_path(parts);
    if let Some(ordinary) = ordinary_path(path.as_os_str())
        && ordinary.encode_wide().count() < 260
        && !needs_verbatim(Path::new(&ordinary))
    {
        return ordinary.encode_wide().chain([0]).collect();
    }
    path.as_os_str().encode_wide().chain([0]).collect()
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

/// Copies the exact UTF-16 path. Call off the UI thread.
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

#[cfg(test)]
#[test]
fn picker_preserves_names_windows_would_normalize() {
    for (input, expected) in [
        (r"X:\normal", r"X:\normal"),
        (r"X:\dir.\child ", r"\\?\X:\dir.\child "),
        (r"\\server\share\dir.", r"\\?\UNC\server\share\dir."),
        (r"X:\work\NUL", r"\\?\X:\work\NUL"),
    ] {
        assert_eq!(
            picked_path(input.into()).unwrap(),
            expected.as_bytes(),
            "{input}"
        );
    }
    for invalid in [r"relative\dir", r"\\.\NUL", r"\\?\GLOBALROOT\Device"] {
        assert!(picked_path(invalid.into()).is_err(), "{invalid}");
    }
}

#[cfg(test)]
#[test]
fn explorer_compares_windows_case_without_losing_names() {
    let input = |path: &str| {
        verbatim(Path::new(path))
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    for (expected, returned) in [
        (r"x:\café\item.", r"X:\CAFÉ\ITEM."),
        (r"\\server\share\work\item ", r"\\SERVER\Share\WORK\Item "),
    ] {
        assert!(
            same_shell_path(OsStr::new(returned), &input(expected)),
            "{returned}"
        );
    }
    let path = input(r"x:\café\item.");
    for returned in [
        r"X:\CAFÉ\ITEM",
        r"X:\CAFE\ITEM.",
        r"X:\CAFÉ\.\ITEM.",
        r"X:\CAFÉ\\ITEM.",
    ] {
        assert!(!same_shell_path(OsStr::new(returned), &path), "{returned}");
    }
    let path: Vec<_> = input(r"x:\a")[..7]
        .iter()
        .copied()
        .chain([0xd800, 0])
        .collect();
    for (unit, equal) in [(0xd800, true), (0xd801, false), (0xfffd, false)] {
        let returned: Vec<_> = r"X:\".encode_utf16().chain([unit]).collect();
        assert_eq!(
            same_shell_path(&OsString::from_wide(&returned), &path),
            equal
        );
    }
}

#[cfg(test)]
#[test]
fn clipboard_uses_ordinary_paths_when_they_reach_the_item() {
    for (root, leaf, expected) in [
        (r"X:\work", "file.txt", r"X:\work\file.txt"),
        (r"\\?\X:\work", "file.txt", r"X:\work\file.txt"),
        (
            r"\\?\UNC\Server\Share",
            "file.txt",
            r"\\Server\Share\file.txt",
        ),
        (r"\\server\share", "file ", r"\\?\UNC\server\share\file "),
    ] {
        let parts = [root.as_bytes().to_vec(), leaf.as_bytes().to_vec()];
        assert_eq!(
            clipboard_text(&parts),
            expected.encode_utf16().chain([0]).collect::<Vec<_>>(),
            "{expected}"
        );
    }
    // Windows 10 takes NUL.txt for a device in any folder, later versions only a bare NUL.
    let ordinary = r"X:\work\NUL.txt";
    let device = std::path::absolute(ordinary).unwrap() != Path::new(ordinary);
    let prefix = if device { r"\\?\" } else { "" };
    assert_eq!(
        clipboard_text(&[br"X:\work".to_vec(), b"NUL.txt".to_vec()]),
        format!("{prefix}{ordinary}")
            .encode_utf16()
            .chain([0])
            .collect::<Vec<_>>()
    );
    for (length, prefix) in [(256, ""), (257, r"\\?\")] {
        let leaf = "a".repeat(length);
        let text = clipboard_text(&[b"X:\\".to_vec(), leaf.as_bytes().to_vec()]);
        assert_eq!(
            text,
            format!(r"{prefix}X:\{leaf}")
                .encode_utf16()
                .chain([0])
                .collect::<Vec<_>>()
        );
    }
}
