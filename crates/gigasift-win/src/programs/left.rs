//! Where programs keep their data, and which of those folders are still there.

use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

use gigasift_app::programs::{Program, leftovers};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_LocalAppDataLow, FOLDERID_RoamingAppData,
};

use crate::act::places::system::known_folder;

/// [`leftovers`] of a program that was removed, as the disk is now.
pub fn left_behind(program: &Program, others: &[Program]) -> io::Result<Vec<String>> {
    let mut data = Vec::new();
    for id in [
        &FOLDERID_LocalAppData,
        &FOLDERID_LocalAppDataLow,
        &FOLDERID_RoamingAppData,
    ] {
        let folder = known_folder(id)?;
        data.extend(folder.and_then(|folder| folder.into_os_string().into_string().ok()));
    }
    Ok(leftovers(program, others, &data, find))
}

/// A folder that is there and is no link, spelled as on the disk. What cannot be read is as if it
/// were not there.
fn find(parent: &str, name: &str) -> Option<String> {
    // `C:` alone is the current folder there.
    let root = format!("{parent}\\");
    let parent = if parent.ends_with(':') { &root } else { parent };
    let path = Path::new(parent).join(name);
    let data = fs::symlink_metadata(&path).ok()?;
    if !data.is_dir() || data.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let wanted = name.to_lowercase();
    let entries = fs::read_dir(parent).ok()?.flatten();
    let mut names = entries.filter_map(|entry| entry.file_name().into_string().ok());
    // With two that differ only in the case, it is not clear which one it is.
    let first = names.by_ref().find(|name| name.to_lowercase() == wanted)?;
    if names.any(|name| name.to_lowercase() == wanted) {
        return None;
    }
    Path::new(parent)
        .join(first)
        .into_os_string()
        .into_string()
        .ok()
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use windows_sys::Win32::UI::Shell::FOLDERID_Windows;

    use super::*;

    #[test]
    fn only_a_real_folder_is_found_as_the_disk_spells_it() {
        let folder = tempfile::tempdir().unwrap();
        let parent = folder.path().to_str().unwrap();
        fs::create_dir(folder.path().join("Paper Kite")).unwrap();
        fs::write(folder.path().join("file"), "").unwrap();
        let link = folder.path().join("link");
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &folder.path().join("Paper Kite")])
            .output()
            .unwrap();
        assert!(made.status.success());

        let expected = format!(r"{parent}\Paper Kite");
        assert_eq!(find(parent, "paper KITE"), Some(expected));
        for other in ["file", "link", "gone"] {
            assert_eq!(find(parent, other), None, "{other}");
        }
    }

    #[test]
    fn a_folder_right_on_a_drive_is_found_there() {
        let windows = known_folder(&FOLDERID_Windows).unwrap().unwrap();
        let (drive, name) = windows.to_str().unwrap().split_once('\\').unwrap();
        let found = find(drive, name).unwrap();
        assert!(
            found.eq_ignore_ascii_case(windows.to_str().unwrap()),
            "{found}"
        );
    }
}
