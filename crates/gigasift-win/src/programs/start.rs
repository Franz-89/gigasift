//! Starts the uninstaller of a program as the user would from the desktop: through Explorer, and
//! so without the rights of an administrator that Gigasift can have. An uninstaller that needs
//! them asks for them.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use gigasift_app::display::printable;
use gigasift_app::programs::{ProgramId, UninstallError};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CoCreateInstance, IDispatch, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser,
    SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
use windows::core::{BSTR, Interface};
use windows_sys::Win32::UI::Shell::FOLDERID_System;

use super::command::UninstallCommand;
use super::registered::Entry;
use crate::act::places::system::known_folder;

/// What is handed to Explorer.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Launch {
    pub file: OsString,
    pub arguments: OsString,
    pub folder: PathBuf,
}

/// Starts nothing unless the entry is still the one that was listed.
pub(super) fn start(
    id: &ProgramId,
    entry: io::Result<Option<Entry>>,
    is_file: &dyn Fn(&Path) -> bool,
    launch: impl FnOnce(&Launch) -> Result<(), UninstallError>,
) -> Result<(), UninstallError> {
    let entry = entry.map_err(system)?.filter(Entry::is_shown);
    let entry = entry.ok_or(UninstallError::Missing)?;
    if entry.fingerprint() != id.fingerprint() {
        return Err(UninstallError::Changed);
    }
    let command = entry.command(is_file).ok_or(UninstallError::Unsupported)?;
    launch(&launch_of(command)?)
}

fn launch_of(command: UninstallCommand) -> Result<Launch, UninstallError> {
    let system_folder = || {
        let folder = known_folder(&FOLDERID_System).map_err(system)?;
        folder.ok_or(UninstallError::Unsupported)
    };
    Ok(match command {
        UninstallCommand::Msi(product) => {
            let folder = system_folder()?;
            Launch {
                file: folder.join("msiexec.exe").into(),
                // With its windows, so that the user can still say no.
                arguments: format!("/x{product}").into(),
                folder,
            }
        }
        UninstallCommand::File { path, arguments } => Launch {
            folder: path.parent().map(Path::to_path_buf).unwrap_or_default(),
            file: path.into(),
            arguments,
        },
        UninstallCommand::Address(address) => Launch {
            file: address.into(),
            arguments: OsString::new(),
            folder: system_folder()?,
        },
    })
}

fn system(error: io::Error) -> UninstallError {
    UninstallError::System(printable(&error.to_string()))
}

/// Explorer says nothing of how it went: it shows its own error to the user. COM must be there.
pub(super) fn through_explorer(launch: &Launch) -> Result<(), UninstallError> {
    let text = |text: &OsStr| {
        let text = text.to_str().ok_or(UninstallError::Unsupported)?;
        Ok(BSTR::from(text))
    };
    let file = text(&launch.file)?;
    let arguments = VARIANT::from(text(&launch.arguments)?);
    let folder = VARIANT::from(text(launch.folder.as_os_str())?);
    let desktop = desktop().map_err(|_| UninstallError::NoDesktop)?;
    // SAFETY: plain calls on objects that live through them. The first only lets what is started
    // come to the front, and does not matter if it fails.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        desktop.ShellExecute(
            &file,
            &arguments,
            &folder,
            &VARIANT::from(BSTR::from("open")),
            &VARIANT::from(SW_SHOWNORMAL.0),
        )
    }
    .map_err(|error| UninstallError::System(printable(&error.message())))
}

/// The object of the desktop that lives in Explorer, and not one made in this process, which
/// would start things with the rights of this process.
fn desktop() -> windows::core::Result<IShellDispatch2> {
    let none = VARIANT::default();
    let mut window = 0;
    // SAFETY: COM was entered by the caller, and all that is passed lives through the calls.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let found =
            windows.FindWindowSW(&none, &none, SWC_DESKTOP, &mut window, SWFO_NEEDDISPATCH)?;
        let browser: IShellBrowser = found
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        let view = browser.QueryActiveShellView()?;
        let background: IDispatch = view.GetItemObject(SVGIO_BACKGROUND)?;
        background
            .cast::<IShellFolderViewDual>()?
            .Application()?
            .cast()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KITE: &str = r"C:\Kite\unins.exe";

    fn entry() -> Entry {
        Entry {
            key: r"user\Kite".into(),
            name: "Kite".into(),
            uninstall: format!("\"{KITE}\" /x").into(),
            ..Entry::default()
        }
    }

    /// What was started, if anything.
    fn started(
        entry: Option<Entry>,
        listed: &Entry,
        answer: Result<(), UninstallError>,
    ) -> (Result<(), UninstallError>, Option<Launch>) {
        let id = ProgramId::new(listed.key.clone(), listed.fingerprint());
        let mut seen = None;
        let result = start(&id, Ok(entry), &|path| path == Path::new(KITE), |launch| {
            answer?;
            seen = Some(Launch {
                file: launch.file.clone(),
                arguments: launch.arguments.clone(),
                folder: launch.folder.clone(),
            });
            Ok(())
        });
        (result, seen)
    }

    #[test]
    fn the_uninstaller_is_started_as_it_is_written() {
        let launch = Launch {
            file: KITE.into(),
            arguments: "/x".into(),
            folder: r"C:\Kite".into(),
        };
        assert_eq!(
            started(Some(entry()), &entry(), Ok(())),
            (Ok(()), Some(launch))
        );
    }

    #[test]
    fn a_changed_entry_is_not_uninstalled() {
        let changed = Entry {
            uninstall: format!("\"{KITE}\" /other").into(),
            ..entry()
        };
        let hidden = Entry {
            system: true,
            ..entry()
        };
        for (now, error) in [
            (Some(changed), UninstallError::Changed),
            (Some(hidden), UninstallError::Missing),
            (None, UninstallError::Missing),
        ] {
            assert_eq!(started(now, &entry(), Ok(())), (Err(error), None));
        }
        let unclear = Entry {
            uninstall: r"C:\Gone\unins.exe".into(),
            ..entry()
        };
        let nothing = (Err(UninstallError::Unsupported), None);
        assert_eq!(started(Some(unclear.clone()), &unclear, Ok(())), nothing);
    }

    #[test]
    fn no_desktop_starts_nothing() {
        let answer = Err(UninstallError::NoDesktop);
        let nothing = (answer.clone(), None);
        assert_eq!(started(Some(entry()), &entry(), answer), nothing);
    }

    #[test]
    fn windows_installer_is_the_one_of_windows() {
        let launch = launch_of(UninstallCommand::Msi("{1}".into())).unwrap();
        assert!(Path::new(&launch.file).is_absolute());
        assert!(Path::new(&launch.file).ends_with("msiexec.exe"));
        assert_eq!(launch.arguments, "/x{1}");
    }
}
