//! The apps from the store that this user has.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use gigasift_app::display::printable;
use gigasift_app::programs::{Program, ProgramId, ProgramKind, RemovalWay, UninstallError};
use windows::ApplicationModel::{Package, PackageSignatureKind};
use windows::Management::Deployment::PackageManager;
use windows::core::{Error, HSTRING, Result};

use crate::ntfs::record::unix_time;

pub(super) const SCOPE: &str = "store";

pub(super) struct StoreApp {
    pub program: Program,
    /// The same for all its versions.
    pub family: String,
    pub folder: Option<PathBuf>,
}

/// Without what belongs to Windows and what only other apps need. An app that does not tell its
/// own name is skipped, and so is one that is being removed.
pub(super) fn store_apps(mut go_on: impl FnMut() -> bool) -> Result<Vec<StoreApp>> {
    let mut found = Vec::new();
    // No name means this user.
    for package in PackageManager::new()?.FindPackagesByUserSecurityId(&HSTRING::new())? {
        if !go_on() {
            break;
        }
        if is_shown(&package).unwrap_or(false) {
            found.extend(read(&package).ok());
        }
    }
    Ok(found)
}

fn is_shown(package: &Package) -> Result<bool> {
    Ok(Nature {
        // What only other apps need, or a part of another one.
        part: package.IsFramework()?
            || package.IsResourcePackage()?
            || package.IsBundle()?
            || package.IsOptional().unwrap_or(false),
        signature: package.SignatureKind()?,
    }
    .can_be_removed())
}

struct Nature {
    part: bool,
    signature: PackageSignatureKind,
}

impl Nature {
    fn can_be_removed(&self) -> bool {
        !self.part && self.signature != PackageSignatureKind::System
    }
}

/// Whether this user has the app, and whether it can go.
fn find(key: &str) -> Result<Option<bool>> {
    let Some(full) = full_name(key) else {
        return Ok(None);
    };
    let manager = PackageManager::new()?;
    match manager.FindPackageByUserSecurityIdPackageFullName(&HSTRING::new(), &full.into()) {
        Ok(package) => is_shown(&package).map(Some),
        // There is no such package: the call itself went well.
        Err(error) if error.code().is_ok() => Ok(None),
        Err(error) => Err(error),
    }
}

/// The full name holds the version, so that an updated app is not taken for the listed one.
fn full_name(key: &str) -> Option<&str> {
    key.strip_prefix(SCOPE)?.strip_prefix('\\')
}

pub(super) fn is_app(key: &str) -> bool {
    full_name(key).is_some()
}

pub(super) fn is_there(key: &str) -> Result<bool> {
    Ok(find(key)?.is_some())
}

/// Removes the app for this user alone, with its data. Nothing asks again. The answer comes from
/// a thread of its own, once Windows is done.
pub(super) fn remove(key: &str) -> std::result::Result<Receiver<Removed>, UninstallError> {
    let system = |error: Error| UninstallError::System(printable(&error.message()));
    match find(key).map_err(system)? {
        None => return Err(UninstallError::Missing),
        Some(false) => return Err(UninstallError::Refused),
        Some(true) => {}
    }
    let full = HSTRING::from(full_name(key).ok_or(UninstallError::Missing)?);
    let (tell, told) = mpsc::channel();
    thread::spawn(move || {
        let removed = PackageManager::new().and_then(|manager| {
            let result = manager.RemovePackageAsync(&full)?.join()?;
            let code = result.ExtendedErrorCode()?;
            let why = result.ErrorText()?.to_string_lossy();
            Ok(if code.is_ok() { Ok(()) } else { Err(why) })
        });
        // Nobody listens once the wait was stopped.
        let _ = tell.send(match removed {
            Ok(removed) => removed.map_err(|why| printable(why.trim())),
            Err(error) => Err(printable(&error.message())),
        });
    });
    Ok(told)
}

/// Or what Windows said.
pub(super) type Removed = std::result::Result<(), String>;

fn read(package: &Package) -> Result<StoreApp> {
    let id = package.Id()?;
    let full = id.FullName()?.to_string_lossy();
    let version = id.Version()?;
    let text = |text: Result<HSTRING>| {
        let text = text.ok()?.to_string_lossy();
        (!text.trim().is_empty()).then_some(text)
    };
    // Some texts are only in the files of the app, which can be damaged.
    let name =
        text(package.DisplayName()).map_or_else(|| id.Name().map(|n| n.to_string_lossy()), Ok)?;
    let installed = package.InstalledDate().ok();
    let installed = installed.and_then(|date| u64::try_from(date.universal_time).ok());
    let mut hasher = DefaultHasher::new();
    full.hash(&mut hasher);
    Ok(StoreApp {
        program: Program {
            id: ProgramId::new(format!("{SCOPE}\\{full}"), hasher.finish()),
            name,
            publisher: text(package.PublisherDisplayName()),
            version: Some(format!(
                "{}.{}.{}.{}",
                version.Major, version.Minor, version.Build, version.Revision
            )),
            folder: None,
            declared: None,
            // The day it was last updated: Windows keeps no other.
            installed: installed.map(unix_time),
            last_used: None,
            kind: ProgramKind::StoreApp,
            removal: RemovalWay::System,
        },
        family: id.FamilyName()?.to_string_lossy(),
        folder: text(package.InstalledPath()).map(PathBuf::from),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_of_windows_or_of_another_app_is_not_removed() {
        let can = |part, signature| Nature { part, signature }.can_be_removed();
        assert!(can(false, PackageSignatureKind::Store));
        assert!(can(false, PackageSignatureKind::Developer));
        assert!(!can(true, PackageSignatureKind::Store));
        assert!(!can(false, PackageSignatureKind::System));
    }

    #[test]
    fn an_app_that_is_not_there_is_not_removed() {
        let gone = r"store\Kite.Paper_1.0.0.0_x64__0000000000000";
        assert!(is_app(gone) && !is_there(gone).unwrap());
        assert!(matches!(remove(gone), Err(UninstallError::Missing)));
        assert!(!is_app(r"user\store"));
    }
}
