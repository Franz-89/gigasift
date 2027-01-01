//! The programs that the registry lists for removal, as the settings of Windows show them.

use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::ffi::OsString;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::Path;

use gigasift_app::programs::{Program, ProgramId, ProgramKind, RemovalWay};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
};

use super::command::{UninstallCommand, parse_command, product_code};
use crate::act::places::system::UNINSTALL;
use crate::registry::{Key, Written};

/// Where a program is registered: its name, the hive and the view.
const SCOPES: [(&str, HKEY, u32); 3] = [
    ("machine64", HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
    ("machine32", HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
    // The same in both views.
    ("user", HKEY_CURRENT_USER, KEY_WOW64_64KEY),
];

/// What one key says. A value of a wrong type is as if it were not there.
#[derive(Clone, Debug, Default, Hash)]
pub(super) struct Entry {
    /// The scope and the name of the key.
    pub key: String,
    pub name: OsString,
    pub publisher: OsString,
    pub version: OsString,
    pub folder: OsString,
    pub icon: OsString,
    pub uninstall: OsString,
    pub date: OsString,
    /// The program that this one is an update of.
    pub parent: OsString,
    pub release: OsString,
    /// In thousands of 1024 bytes.
    pub kilobytes: Option<u32>,
    /// Hidden by Windows too.
    pub system: bool,
    pub cannot_be_removed: bool,
    pub windows_installer: bool,
}

impl Entry {
    fn read(key: &Key, name: String) -> io::Result<Self> {
        let text = |value: &str| {
            let found = match key.text(value.as_ref()) {
                Err(error) if error.kind() == io::ErrorKind::InvalidData => None,
                found => found?,
            };
            io::Result::Ok(found.map(Written::whole).unwrap_or_default())
        };
        let number = |value: &str| key.number(value.as_ref());
        Ok(Self {
            key: name,
            name: text("DisplayName")?,
            publisher: text("Publisher")?,
            version: text("DisplayVersion")?,
            folder: text("InstallLocation")?,
            icon: text("DisplayIcon")?,
            uninstall: text("UninstallString")?,
            date: text("InstallDate")?,
            parent: text("ParentKeyName")?,
            release: text("ReleaseType")?,
            kilobytes: number("EstimatedSize")?,
            system: number("SystemComponent")? == Some(1),
            cannot_be_removed: number("NoRemove")? == Some(1),
            windows_installer: number("WindowsInstaller")? == Some(1),
        })
    }

    pub fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        hasher.finish()
    }

    pub fn command(&self, is_file: &dyn Fn(&Path) -> bool) -> Option<UninstallCommand> {
        // The text of these is often the one that changes the program.
        let product = self.key.rsplit('\\').next().and_then(product_code);
        match product {
            Some(product) if self.windows_installer => Some(UninstallCommand::Msi(product)),
            _ => parse_command(&self.uninstall, is_file),
        }
    }

    pub fn is_shown(&self) -> bool {
        let removable = !self.uninstall.is_empty() || self.windows_installer;
        !self.name.to_string_lossy().trim().is_empty()
            && removable
            && !self.system
            && !self.cannot_be_removed
            && self.parent.is_empty()
            && !["Update", "Hotfix"]
                .iter()
                .any(|update| self.release.to_string_lossy().contains(update))
    }

    fn program(&self, is_file: &dyn Fn(&Path) -> bool) -> Program {
        let text = |text: &OsString| (!text.is_empty()).then(|| text.to_string_lossy().into());
        let name = self.name.to_string_lossy().into_owned();
        Program {
            id: ProgramId::new(self.key.clone(), self.fingerprint()),
            kind: if is_component(&name) {
                ProgramKind::Component
            } else {
                ProgramKind::Program
            },
            name,
            publisher: text(&self.publisher),
            version: text(&self.version),
            folder: None,
            declared: self
                .kilobytes
                .filter(|&size| size > 0)
                .map(|size| u64::from(size) * 1024),
            installed: day(&self.date.to_string_lossy()),
            last_used: None,
            removal: match self.command(is_file) {
                Some(_) => RemovalWay::Own,
                None => RemovalWay::SettingsOnly,
            },
        }
    }
}

/// The entry with the key of a listed program, if it is still there.
pub(super) fn entry(key: &str) -> io::Result<Option<Entry>> {
    let found = key.split_once('\\').and_then(|(scope, name)| {
        let (_, hive, view) = SCOPES.into_iter().find(|(known, ..)| *known == scope)?;
        Some((hive, view, name))
    });
    let Some((hive, view, name)) = found else {
        return Ok(None);
    };
    let Some(programs) = Key::open(hive, UNINSTALL.as_ref(), view)? else {
        return Ok(None);
    };
    let Some(own) = Key::open(programs.0, name.as_ref(), view)? else {
        return Ok(None);
    };
    Entry::read(&own, key.to_owned()).map(Some)
}

/// All the keys, in the order of the scopes.
pub(super) fn entries(mut go_on: impl FnMut() -> io::Result<()>) -> io::Result<Vec<Entry>> {
    let mut found = Vec::new();
    for (scope, hive, view) in SCOPES {
        let Some(programs) = Key::open(hive, UNINSTALL.as_ref(), view)? else {
            continue;
        };
        for name in programs.subkeys()? {
            go_on()?;
            // One that is being removed, or that cannot be read, must not stop the others.
            if let Ok(Some(key)) = Key::open(programs.0, &name, view) {
                let name = format!("{scope}\\{}", name.to_string_lossy());
                found.extend(Entry::read(&key, name));
            }
        }
    }
    Ok(found)
}

/// Those that the user can remove, each once.
pub(super) fn programs(
    entries: &[Entry],
    is_file: &dyn Fn(&Path) -> bool,
) -> Vec<(Program, Entry)> {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter(|entry| entry.is_shown())
        // Some register themselves in both views.
        .filter(|entry| seen.insert((&entry.name, &entry.version, &entry.uninstall)))
        .map(|entry| (entry.program(is_file), entry.clone()))
        .collect()
}

/// What other programs need, by the names that Microsoft and the makers of hardware give them.
fn is_component(name: &str) -> bool {
    let name = name.to_lowercase();
    let holds = |text: &&str| name.contains(text);
    let words = || name.split(|letter: char| !letter.is_alphanumeric());
    [
        "visual c++",
        "webview2",
        "microsoft .net",
        "asp.net",
        "directx",
    ]
    .iter()
    .any(holds)
        || words().any(|word| {
            matches!(
                word,
                "driver" | "drivers" | "redistributable" | "redistributables" | "runtime"
            )
        })
}

/// Noon of a day written as `20261231`, so that it is that day in most time zones.
fn day(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.len() != 8 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = |range: std::ops::Range<usize>| text[range].parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(4..6)?, number(6..8)?);
    if !(1980..=2200).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970, with the years starting in March.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = 365 * year + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day;
    Some((days - 719_469) * 86_400 + 43_200)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str, name: &str) -> Entry {
        Entry {
            key: key.into(),
            name: name.into(),
            uninstall: r"C:\Kite\unins.exe".into(),
            ..Entry::default()
        }
    }

    fn names(entries: &[Entry]) -> Vec<String> {
        let found = programs(entries, &|_| true);
        found.into_iter().map(|(program, _)| program.name).collect()
    }

    #[test]
    fn only_what_windows_shows_is_listed_and_once() {
        let plain = entry(r"machine64\kite", "Kite");
        let with = |change: fn(&mut Entry)| {
            let mut entry = entry(r"machine64\other", "Other");
            change(&mut entry);
            entry
        };
        let entries = [
            plain.clone(),
            Entry {
                key: r"machine32\kite".into(),
                ..plain.clone()
            },
            Entry {
                version: "2".into(),
                ..plain
            },
            with(|entry| entry.system = true),
            with(|entry| entry.cannot_be_removed = true),
            with(|entry| entry.parent = "Kite".into()),
            with(|entry| entry.release = "Security Update".into()),
            with(|entry| entry.name = "  ".into()),
            with(|entry| entry.uninstall = OsString::new()),
        ];
        assert_eq!(names(&entries), ["Kite", "Kite"]);
    }

    #[test]
    fn a_program_of_windows_installer_needs_no_text() {
        let code = "{0A1B2C3D-0000-1111-2222-333344445555}";
        let mut entry = entry(&format!(r"machine64\{code}"), "Paper");
        entry.uninstall = OsString::new();
        entry.windows_installer = true;
        let found = programs(std::slice::from_ref(&entry), &|_| false);
        assert_eq!(found[0].0.removal, RemovalWay::Own);
        let command = entry.command(&|_| false);
        assert_eq!(command, Some(UninstallCommand::Msi(code.into())));
    }

    #[test]
    fn an_unclear_command_leaves_only_the_settings() {
        let entry = entry(r"user\kite", "Kite");
        let found = programs(std::slice::from_ref(&entry), &|_| false);
        assert_eq!(found[0].0.removal, RemovalWay::SettingsOnly);
    }

    #[test]
    fn a_changed_entry_has_another_fingerprint() {
        let before = entry(r"user\kite", "Kite");
        let mut after = before.clone();
        assert_eq!(before.fingerprint(), after.fingerprint());
        after.uninstall = r"C:\Other\unins.exe".into();
        assert_ne!(before.fingerprint(), after.fingerprint());
    }

    #[test]
    fn shared_libraries_and_drivers_are_components() {
        for name in [
            "Microsoft Visual C++ 2022 Redistributable (x64)",
            "Microsoft Windows Desktop Runtime - 8.0.1 (x64)",
            "Microsoft Edge WebView2 Runtime",
            "Lantern Graphics Driver 31.0",
        ] {
            assert!(is_component(name), "{name}");
        }
        for name in ["Screwdriver", "Paper Kite", "Runtimes of the world"] {
            assert!(!is_component(name), "{name}");
        }
    }

    #[test]
    fn a_day_is_read_only_if_it_is_one() {
        assert_eq!(day("19800101"), Some(315_532_800 + 43_200));
        assert_eq!(day("20270101"), Some(1_798_761_600 + 43_200));
        assert_eq!(day("20240229"), Some(1_709_164_800 + 43_200));
        for text in ["", "01/01/2027", "20271301", "20270100", "2027010", "èèèè"] {
            assert_eq!(day(text), None, "{text}");
        }
    }
}
