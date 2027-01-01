//! The virtual disk that CI makes for these tests, and the check that it is that one.

use std::env;
use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use gigasift_win::volume::{Volume, is_elevated, volume_of};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, QueryDosDeviceW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

pub fn text(units: &[u16]) -> String {
    let end = units.iter().position(|&unit| unit == 0);
    String::from_utf16_lossy(&units[..end.unwrap_or(units.len())])
}

#[track_caller]
pub fn done(success: i32) {
    assert_ne!(success, 0, "{}", io::Error::last_os_error());
}

pub fn expected(variable: &str) -> String {
    env::var(variable).unwrap_or_else(|_| {
        panic!(
            "{variable} is not set: these tests run only on the virtual disks of CI \
             (.github/scripts/virtual-disk.ps1)"
        )
    })
}

/// The volume mounted at `mount`, by the name that stays its own whatever letter it has.
pub fn volume_name(mount: &str) -> io::Result<String> {
    let mount = wide(mount);
    let mut name = [0u16; 64];
    // SAFETY: `mount` is null-terminated and `name` is writable for the length passed.
    let read = unsafe {
        GetVolumeNameForVolumeMountPointW(mount.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(text(&name))
}

pub fn windows_volume() -> String {
    let mut folder = [0u16; 260];
    // SAFETY: `folder` is writable for the length passed.
    let length = unsafe { GetSystemWindowsDirectoryW(folder.as_mut_ptr(), folder.len() as u32) };
    assert!(length > 0 && (length as usize) < folder.len());
    let mut mount = [0u16; 260];
    // SAFETY: `folder` is null-terminated and `mount` is writable for the length passed.
    done(unsafe { GetVolumePathNameW(folder.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) });
    volume_name(&text(&mount)).unwrap()
}

/// Nothing here is meant for anyone's own PC, nor for a runner that someone looks after.
pub fn only_on_hosted_runners() {
    assert_eq!(expected("GITHUB_ACTIONS"), "true", "only in CI");
    assert_eq!(
        expected("RUNNER_ENVIRONMENT"),
        "github-hosted",
        "only on runners hosted by GitHub"
    );
}

/// The test drive, refused unless it is the volume the script made.
pub fn drive() -> (PathBuf, Volume) {
    only_on_hosted_runners();
    let drive = expected("GIGASIFT_TEST_DRIVE");
    let made = expected("GIGASIFT_TEST_VOLUME");
    let bytes = drive.as_bytes();
    assert!(
        bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':',
        "GIGASIFT_TEST_DRIVE must be a drive such as T:, not {drive}"
    );
    let mut target = [0u16; 512];
    // SAFETY: the name is null-terminated and `target` is writable for the length passed.
    let read = unsafe {
        QueryDosDeviceW(
            wide(&drive).as_ptr(),
            target.as_mut_ptr(),
            target.len() as u32,
        )
    };
    // Without administrator rights Windows may refuse to tell. The comparison of the volumes below
    // holds all the same.
    if read == 0 {
        let error = io::Error::last_os_error();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(!is_elevated(), "{error}");
    }
    assert!(
        !text(&target).starts_with(r"\??\"),
        "{drive} stands for a folder"
    );
    let root = format!("{}\\", drive.to_ascii_uppercase());
    let actual = volume_name(&root).unwrap();
    assert!(
        actual.eq_ignore_ascii_case(&made),
        "{drive} is {actual}, not the volume made for the test"
    );
    assert!(
        !actual.eq_ignore_ascii_case(&windows_volume()),
        "the volume of Windows is never written to"
    );
    let root = PathBuf::from(root);
    let volume = volume_of(&root).unwrap();

    // The job must get the disk it was meant to test.
    assert_eq!(volume.file_system, expected("GIGASIFT_TEST_FILE_SYSTEM"));
    let (mut sectors, mut bytes, mut free, mut total) = (0, 0, 0, 0);
    // SAFETY: the root is null-terminated and the four numbers are writable.
    done(unsafe {
        GetDiskFreeSpaceW(
            wide(&root).as_ptr(),
            &mut sectors,
            &mut bytes,
            &mut free,
            &mut total,
        )
    });
    assert_eq!(
        u64::from(sectors) * u64::from(bytes),
        expected("GIGASIFT_TEST_CLUSTER").parse::<u64>().unwrap(),
        "cluster size"
    );
    (root, volume)
}
