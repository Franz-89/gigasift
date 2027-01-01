//! The folder that a trial may make: a new one, on a drive of this computer, reached through
//! nothing that leads elsewhere. All of it is judged before anything is made.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix, absolute};

use gigasift_win::volume::is_substituted;
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE};

/// The only argument.
pub(super) fn one(args: &[OsString]) -> Result<&Path, String> {
    match args {
        [given] if !given.is_empty() => Ok(Path::new(given)),
        _ => Err("Give exactly one folder.".to_owned()),
    }
}

/// The folder to make, if the arguments name one that can be made. `cwd` is where a relative
/// path starts.
pub(super) fn new_folder(args: &[OsString], cwd: &Path) -> Result<PathBuf, String> {
    let given = one(args)?;
    let shown = given.display();
    let root = || format!("{shown} is the root of a volume");
    // `C:` alone is the current folder of the drive to Windows, and the drive to whoever types it.
    if matches!(given.as_os_str().as_encoded_bytes(), [_, b':']) {
        return Err(root());
    }
    let elsewhere =
        || format!("{shown}: give a folder on a drive letter, in full or from the current folder");
    let full = match given.components().next() {
        Some(Component::Prefix(prefix)) => {
            if !matches!(prefix.kind(), Prefix::Disk(_)) || !given.has_root() {
                return Err(elsewhere());
            }
            given.to_owned()
        }
        Some(Component::RootDir) => return Err(elsewhere()),
        _ => cwd.join(given),
    };
    // Before Windows is given the path, which would quietly change some of it.
    check_parts(&full)?;
    let full = absolute(&full).map_err(|error| format!("{shown} is no path: {error}"))?;
    let letter = match full.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) => char::from(letter),
            _ => return Err(elsewhere()),
        },
        _ => return Err(elsewhere()),
    };
    let Some(parent) = full.parent() else {
        return Err(root());
    };
    if !is_local(letter) {
        return Err(format!("{shown} is not on a local drive"));
    }

    // From the drive down, so that nothing is asked through a link.
    let no_parent = || format!("the parent of {shown} is not a folder that exists");
    let mut above: Vec<&Path> = parent.ancestors().collect();
    above.reverse();
    for folder in above {
        let found = fs::symlink_metadata(folder).map_err(|_| no_parent())?;
        // What leads elsewhere, and not what a sync program keeps in the cloud.
        if found.file_type().is_symlink() {
            let folder = folder.display();
            return Err(format!("{folder} is a link"));
        }
        if !found.is_dir() {
            return Err(no_parent());
        }
    }
    match fs::symlink_metadata(&full) {
        Ok(_) => Err(format!("{shown} exists already")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(full),
        Err(error) => Err(format!("{shown} cannot be looked at: {error}")),
    }
}

/// Every name after the drive, as it was typed.
fn check_parts(path: &Path) -> Result<(), String> {
    let text = path.to_string_lossy();
    let drive = matches!(text.as_bytes(), [_, b':', ..]);
    let names = if drive { &text[2..] } else { &text[..] };
    for name in names.split(['\\', '/']) {
        let why = match name {
            "" | "." => continue,
            ".." => "has `..` in it",
            _ if name.contains(':') => "has a name with `:` in it",
            _ if name.ends_with(['.', ' ']) => "has a name that ends in a dot or a space",
            _ if is_device(name) => "has the name of a device in it",
            _ => continue,
        };
        return Err(format!("{text} {why}"));
    }
    Ok(())
}

/// Whether Windows takes the name for a device, whatever extension follows it.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|rest| {
            let mut rest = rest.chars();
            matches!(rest.next(), Some('0'..='9' | '¹' | '²' | '³')) && rest.next().is_none()
        })
    };
    let named = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    named.contains(&stem.as_str()) || numbered("COM") || numbered("LPT")
}

/// Whether the letter is that of a drive of this computer, and no other name for a folder.
/// Nothing is asked of the drive itself.
pub(super) fn is_local(letter: char) -> bool {
    let root = format!(r"{letter}:\");
    // First, as what a substituted drive stands for can be on a server.
    if is_substituted(&root) {
        return false;
    }
    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    // SAFETY: `wide` is null-terminated.
    let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
    matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK)
}
