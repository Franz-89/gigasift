//! Which folder is the program's own.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use super::command::UninstallCommand;
use super::registered::Entry;
use crate::act::places::system::{
    KnownFolders, Looked, cleaned, known_folder, known_folders, resolve,
};
use crate::shell::ordinary_path;

/// The places that are never of one program.
pub(super) struct General {
    /// Nor anything in it.
    windows: PathBuf,
    folders: Vec<PathBuf>,
}

/// Folders where installers keep themselves, whichever program they belong to.
const SHARED: [&str; 4] = [
    "Package Cache",
    "InstallShield Installation Information",
    "Common Files",
    "Installer",
];

/// Folders inside that of a program, where its icon or its uninstaller can be.
const INNER: [&str; 7] = [
    "bin",
    "uninstall",
    "uninst",
    "_uninst",
    "resources",
    "app",
    "icons",
];

impl General {
    pub fn read() -> io::Result<Self> {
        let KnownFolders {
            windows,
            profile,
            program_files,
            folders,
            app_data,
            ..
        } = known_folders(&known_folder)?;
        let mut all = vec![profile];
        for folder in [program_files, folders, app_data].into_iter().flatten() {
            // Many install themselves there for one user only.
            all.push(folder.join("Programs"));
            all.push(folder);
        }
        Ok(Self {
            windows,
            folders: all,
        })
    }

    fn holds(&self, folder: &Path) -> bool {
        let same = |a: &OsStr, b: &OsStr| a.eq_ignore_ascii_case(b);
        folder.file_name().is_none()
            || below(folder, &self.windows)
            || self.folders.iter().any(|general| below(general, folder))
            || folder
                .iter()
                .any(|name| SHARED.iter().any(|shared| same(name, shared.as_ref())))
    }
}

/// Whether `path` is `folder` or lies in it, in any case of the letters.
pub(super) fn below(path: &Path, folder: &Path) -> bool {
    let mut names = path.iter();
    folder.iter().all(|name| {
        names.next().is_some_and(|other| {
            other.to_string_lossy().to_lowercase() == name.to_string_lossy().to_lowercase()
        })
    })
}

/// The real path of the folder, in the spelling of the disk. What the program says comes first,
/// then where its icon is, then where its uninstaller is.
pub(super) fn own_folder(
    entry: &Entry,
    command: Option<&UninstallCommand>,
    general: &General,
    look: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    let read = |text: &OsStr| cleaned(text, false).ok().flatten();
    let own = |folder: &Path| look(folder).filter(|folder| !general.holds(folder));
    if let Some(folder) = read(&entry.folder).and_then(|folder| own(&folder)) {
        return Some(folder);
    }
    let icon = read(&without_index(&entry.icon));
    let uninstaller = match command {
        Some(UninstallCommand::File { path, .. }) => Some(path.clone()),
        _ => None,
    };
    [icon, uninstaller].into_iter().flatten().find_map(|file| {
        let mut folder = file.parent()?;
        while let Some(name) = folder.file_name()
            && INNER.iter().any(|inner| name.eq_ignore_ascii_case(inner))
        {
            folder = folder.parent()?;
        }
        own(folder)
    })
}

/// The folder at `path`, if there is one on this computer, spelled as in a scan: with the letter of
/// its drive and the names of the disk.
pub(super) fn look(path: &Path) -> Option<PathBuf> {
    // Nothing is asked of a server.
    let Looked::Found { file: false, .. } = resolve(path, true).looked else {
        return None;
    };
    let real = path.canonicalize().ok()?;
    ordinary_path(real.as_os_str()).map(PathBuf::from)
}

/// An icon is written as `path,number`.
fn without_index(icon: &OsStr) -> OsString {
    let units: Vec<u16> = icon.encode_wide().collect();
    let comma = units.iter().rposition(|&unit| unit == u16::from(b','));
    let digit = |unit: &u16| matches!(*unit, 0x30..=0x39 | 0x2d | 0x20);
    let end = comma.filter(|&comma| units[comma + 1..].iter().all(digit));
    OsString::from_wide(&units[..end.unwrap_or(units.len())])
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, FOLDERID_Windows};

    use super::*;

    fn general() -> General {
        General {
            windows: r"C:\Windows".into(),
            folders: [
                r"C:\Program Files",
                r"C:\Users",
                r"C:\Users\a\AppData\Local\Programs",
            ]
            .map(PathBuf::from)
            .to_vec(),
        }
    }

    fn folder(folder: &str, icon: &str, uninstaller: &str) -> Option<String> {
        let entry = Entry {
            folder: folder.into(),
            icon: icon.into(),
            ..Entry::default()
        };
        let command = UninstallCommand::File {
            path: uninstaller.into(),
            arguments: OsString::new(),
        };
        let there = |path: &Path| (!path.ends_with("Gone")).then(|| path.to_path_buf());
        let found = own_folder(&entry, Some(&command), &general(), &there);
        found.map(|path| path.to_str().unwrap().to_owned())
    }

    #[test]
    fn the_folder_is_found_from_what_the_program_says() {
        let kite = Some(r"C:\Program Files\Kite".to_owned());
        assert_eq!(folder(r#""C:\Program Files\Kite\""#, "", ""), kite);
        assert_eq!(folder("", r"C:\Program Files\Kite\kite.exe,0", ""), kite);
        assert_eq!(
            folder("", r#""C:\Program Files\Kite\bin\kite.ico",-3"#, ""),
            kite
        );
        assert_eq!(
            folder("", "", r"C:\Program Files\Kite\uninstall\go.exe"),
            kite
        );
        assert_eq!(
            folder(r"C:\Gone", r"C:\Program Files\Kite\kite.exe", ""),
            kite
        );
    }

    #[test]
    fn a_real_folder_is_spelled_as_in_a_scan() {
        let windows = known_folder(&FOLDERID_Windows).unwrap().unwrap();
        let found = look(&windows.join("SYSTEM32")).unwrap();
        assert!(!found.to_str().unwrap().starts_with(r"\\"), "{found:?}");
        assert!(below(&found, &windows));
        let general = General::read().unwrap();
        let program_files = known_folder(&FOLDERID_ProgramFiles).unwrap().unwrap();
        assert!(general.holds(&look(&program_files).unwrap()));
        assert_eq!(look(&windows.join("explorer.exe")), None);
    }

    #[test]
    fn a_folder_too_general_is_not_measured() {
        for general in [
            r"C:\",
            r"C:\Program Files",
            r"c:\program files\",
            r"C:\Windows\Installer\{1}",
            r"C:\Users",
            r"C:\Users\a\AppData\Local\Programs",
            r"C:\Program Files\Common Files\Kite",
            r"C:\ProgramData\Package Cache\{1}",
            r"C:\Gone",
            "Kite",
            "",
        ] {
            assert_eq!(folder(general, "", ""), None, "{general}");
        }
    }
}
