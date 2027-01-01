//! The version and the icon Windows shows for the built program.

#![cfg(all(windows, target_env = "msvc"))]

use std::{os::windows::ffi::OsStrExt, path::Path, ptr};

use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::UI::Shell::ExtractIconExW;

#[test]
fn the_program_says_its_name_and_version() {
    let program = Path::new(env!("CARGO_BIN_EXE_gigasift-ui"));
    assert_eq!(said(program, "ProductName"), "Gigasift");
    assert_eq!(said(program, "FileVersion"), env!("CARGO_PKG_VERSION"));
    let file = program.file_name().unwrap().to_str().unwrap();
    assert_eq!(said(program, "OriginalFilename"), file);
}

#[test]
fn the_program_has_its_icon() {
    let program = Path::new(env!("CARGO_BIN_EXE_gigasift-ui"));
    let path: Vec<u16> = program.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The name is terminated, and no icon is asked for: only how many there are.
    let icons = unsafe { ExtractIconExW(path.as_ptr(), -1, ptr::null_mut(), ptr::null_mut(), 0) };
    assert_eq!(icons, 1);
}

fn said(program: &Path, name: &str) -> String {
    let path: Vec<u16> = program.as_os_str().encode_wide().chain([0]).collect();
    let query = format!("\\StringFileInfo\\040904B0\\{name}");
    let query: Vec<u16> = query.encode_utf16().chain([0]).collect();
    // SAFETY: Both names are terminated, the buffer has the size Windows asked for, and the value
    // lies in it with the length that is returned.
    unsafe {
        let size = GetFileVersionInfoSizeW(path.as_ptr(), ptr::null_mut());
        assert!(size > 0, "no version information");
        let mut block = vec![0_u8; size as usize];
        assert!(GetFileVersionInfoW(path.as_ptr(), 0, size, block.as_mut_ptr().cast()) != 0);
        let (mut value, mut length) = (ptr::null_mut(), 0);
        let found = VerQueryValueW(
            block.as_ptr().cast(),
            query.as_ptr(),
            &mut value,
            &mut length,
        );
        assert!(found != 0 && length > 0, "no {name}");
        let value = std::slice::from_raw_parts(value.cast::<u16>(), length as usize - 1);
        String::from_utf16(value).unwrap()
    }
}
