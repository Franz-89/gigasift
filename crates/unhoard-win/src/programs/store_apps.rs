//! The apps from the store that this user has.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

use unhoard_app::programs::{Program, ProgramId, ProgramKind, RemovalWay};
use windows::ApplicationModel::{Package, PackageSignatureKind};
use windows::Management::Deployment::PackageManager;
use windows::core::{HSTRING, Result};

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
    Ok(!package.IsFramework()?
        && !package.IsResourcePackage()?
        && !package.IsBundle()?
        && !package.IsOptional().unwrap_or(false)
        && package.SignatureKind()? != PackageSignatureKind::System)
}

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
