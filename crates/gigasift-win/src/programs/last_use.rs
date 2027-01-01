//! When a program was last used, from the traces that Windows keeps for its own purposes. None of
//! them is complete, so the latest one counts, and no trace says nothing.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};
use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY, REG_BINARY,
};
use windows_sys::core::GUID;

use super::folder::below;
use crate::act::places::system::known_folder;
use crate::ntfs::record::unix_time;
use crate::registry::{Key, each_subkey};
use crate::store::current_user;

const USER_ASSIST: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\UserAssist";
const BACKGROUND: &str = r"SYSTEM\CurrentControlSet\Services\bam\State\UserSettings";

/// Folders and files looked at in the folder of one program.
const MOST_ENTRIES: usize = 5_000;
const DEEPEST: usize = 4;

/// Unix seconds, for what ran.
#[derive(Default)]
pub(super) struct Traces {
    files: Vec<(PathBuf, i64)>,
    /// By the name of the program's file alone, in lower case.
    names: HashMap<String, i64>,
    /// By the family of the app, in lower case.
    apps: HashMap<String, i64>,
}

/// What is known of a program, to tell its traces.
pub(super) struct Used<'a> {
    pub folder: Option<&'a Path>,
    pub family: Option<&'a str>,
    /// Names of files that no other program has, in lower case.
    pub own_names: &'a HashSet<String>,
}

impl Traces {
    /// All that can be read. What cannot be is as if it were not there.
    pub fn read(windows: &Path) -> Self {
        let mut traces = Self::default();
        traces.read_user_assist();
        traces.read_background();
        traces.read_prefetch(&windows.join("Prefetch"));
        traces
    }

    /// Whether names of files are of any use.
    pub fn has_names(&self) -> bool {
        !self.names.is_empty()
    }

    pub fn last(&self, used: &Used<'_>, now: i64) -> Option<i64> {
        let files = used.folder.into_iter().flat_map(|folder| {
            let inside = self.files.iter().filter(|(file, _)| below(file, folder));
            inside.map(|&(_, time)| time)
        });
        let names = used
            .own_names
            .iter()
            .filter_map(|name| self.names.get(name));
        let family = used.family.map(str::to_lowercase);
        let app = family.and_then(|family| self.apps.get(&family));
        files
            .chain(names.copied())
            .chain(app.copied())
            // A wrong clock. One before the installation is kept, as many programs write there
            // the day of their last update.
            .filter(|&time| time <= now)
            .max()
    }

    fn add(&mut self, what: &Path, time: i64) {
        if is_use(what.file_name()) {
            self.files.push((what.to_path_buf(), time));
        }
    }

    /// What this user started from the desktop, the Start menu and the taskbar.
    fn read_user_assist(&mut self) {
        let view = KEY_WOW64_64KEY;
        let _ = each_subkey(HKEY_CURRENT_USER, USER_ASSIST, view, |group| {
            let Some(counts) = Key::open(group.0, "Count".as_ref(), view)? else {
                return Ok(());
            };
            for name in counts.value_names()? {
                let Ok(Some((REG_BINARY, data))) = counts.bytes(&name) else {
                    continue;
                };
                let (Some(name), Some(time)) = (name.to_str().map(unhidden), started(&data)) else {
                    continue;
                };
                self.started(&name, time);
            }
            Ok(())
        });
    }

    fn started(&mut self, name: &str, time: i64) {
        if let Some((family, _)) = name.split_once('!')
            && !name.contains('\\')
        {
            keep_latest(&mut self.apps, family.to_lowercase(), time);
            return;
        }
        let path = placed(name);
        let is = |kind: &str| {
            let extension = path.extension();
            extension.is_some_and(|extension| extension.eq_ignore_ascii_case(kind))
        };
        if is("exe") {
            self.add(&path, time);
        } else if is("lnk")
            && let Some(target) = target(&path)
        {
            self.add(&target, time);
        }
    }

    /// What ran for this user in the last days. Only an administrator can read it.
    fn read_background(&mut self) {
        let Ok(user) = current_user() else { return };
        let path = format!(r"{BACKGROUND}\{user}");
        let Ok(Some(key)) = Key::open(HKEY_LOCAL_MACHINE, path.as_ref(), KEY_WOW64_64KEY) else {
            return;
        };
        let drives = drives();
        for name in key.value_names().unwrap_or_default() {
            let Ok(Some((REG_BINARY, data))) = key.bytes(&name) else {
                continue;
            };
            let (Some(name), Some(time)) = (name.to_str(), time_at(&data, 0)) else {
                continue;
            };
            if !name.contains('\\') {
                keep_latest(&mut self.apps, name.to_lowercase(), time);
            } else if let Some(path) = on_drive(name, &drives) {
                self.add(&path, time);
            }
        }
    }

    /// What Windows prepares to start faster. The name of each file holds that of the program.
    fn read_prefetch(&mut self, folder: &Path) {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let time = entry.metadata().and_then(|data| data.modified()).ok();
            let time = time.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
            let name = entry.file_name();
            if let (Some(name), Some(time)) = (name.to_str().and_then(prefetched), time)
                && is_use(Some(name.as_ref()))
            {
                keep_latest(&mut self.names, name, time.as_secs() as i64);
            }
        }
    }
}

fn keep_latest(times: &mut HashMap<String, i64>, key: String, time: i64) {
    let kept = times.entry(key).or_insert(time);
    *kept = time.max(*kept);
}

/// To install, update or remove a program is not to use it.
fn is_use(name: Option<&OsStr>) -> bool {
    let name = name.map(|name| name.to_string_lossy().to_lowercase());
    name.is_some_and(|name| {
        !["unins", "setup", "install", "update", "crash", "report"]
            .iter()
            .any(|other| name.contains(other))
    })
}

/// The names there are written with each letter moved by thirteen.
fn unhidden(name: &str) -> String {
    let turned = |letter: char| {
        let first = match letter {
            'a'..='z' => b'a',
            'A'..='Z' => b'A',
            _ => return letter,
        };
        char::from((letter as u8 - first + 13) % 26 + first)
    };
    name.chars().map(turned).collect()
}

/// When what one value is about was last started.
fn started(data: &[u8]) -> Option<i64> {
    time_at(data, 60)
}

fn time_at(data: &[u8], offset: usize) -> Option<i64> {
    let bytes = data.get(offset..offset + 8)?;
    let time = u64::from_le_bytes(bytes.try_into().ok()?);
    (time != 0).then(|| unix_time(time))
}

/// A path that can start with the id of one of the folders of Windows.
fn placed(name: &str) -> PathBuf {
    let folder = name.get(..38).and_then(guid);
    let folder = folder.and_then(|id| known_folder(&id).ok().flatten());
    match folder {
        Some(folder) => folder.join(name[38..].trim_start_matches('\\')),
        None => name.into(),
    }
}

fn guid(text: &str) -> Option<GUID> {
    let digits = super::command::product_code(text)?.replace(['{', '}', '-'], "");
    u128::from_str_radix(&digits, 16).ok().map(GUID::from_u128)
}

/// `KITE.EXE-1A2B3C4D.pf`
fn prefetched(name: &str) -> Option<String> {
    let name = name.to_lowercase();
    let (program, hash) = name.strip_suffix(".pf")?.rsplit_once('-')?;
    let right = hash.len() == 8 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
    (right && program.ends_with(".exe")).then(|| program.to_owned())
}

/// The drives with the names that the kernel gives them.
fn drives() -> Vec<(String, char)> {
    let named = |letter: char| {
        let drive: Vec<u16> = format!("{letter}:\0").encode_utf16().collect();
        let mut target = [0u16; 512];
        // SAFETY: the name is null-terminated and the buffer is writable for the length passed.
        let read =
            unsafe { QueryDosDeviceW(drive.as_ptr(), target.as_mut_ptr(), target.len() as u32) };
        let end = target.iter().position(|&unit| unit == 0)?;
        (read != 0).then(|| (String::from_utf16_lossy(&target[..end]), letter))
    };
    ('A'..='Z').filter_map(named).collect()
}

fn on_drive(name: &str, drives: &[(String, char)]) -> Option<PathBuf> {
    drives.iter().find_map(|(device, letter)| {
        let rest = name.get(..device.len())?.eq_ignore_ascii_case(device);
        let rest = rest.then(|| &name[device.len()..])?;
        (rest.starts_with('\\')).then(|| format!("{letter}:{rest}").into())
    })
}

/// What a shortcut leads to, as it says: nothing is looked for. COM must be there.
fn target(shortcut: &Path) -> Option<PathBuf> {
    let mut path = [0u16; 1024];
    // SAFETY: COM was entered on this thread by whoever reads the traces, and the buffer is
    // writable. The data on the file is not wanted.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(shortcut.as_os_str()), STGM_READ)
            .ok()?;
        link.GetPath(&mut path, std::ptr::null_mut::<WIN32_FIND_DATAW>(), 0)
            .ok()?;
    }
    let end = path.iter().position(|&unit| unit == 0)?;
    (end > 0).then(|| String::from_utf16(&path[..end]).ok().map(PathBuf::from))?
}

/// The names of the files that can be started in a folder, in lower case.
pub(super) fn program_names(folder: &Path) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut folders = VecDeque::from([(folder.to_path_buf(), 0)]);
    let mut left = MOST_ENTRIES;
    while let Some((folder, depth)) = folders.pop_front() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let Some(less) = left.checked_sub(1) else {
                return names;
            };
            left = less;
            // A link is neither: its target can be of another program.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && depth < DEEPEST {
                folders.push_back((entry.path(), depth + 1));
            } else if kind.is_file() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.ends_with(".exe") {
                    names.insert(name);
                }
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;

    fn record(time: u64) -> Vec<u8> {
        let mut data = vec![0; 72];
        data[60..68].copy_from_slice(&time.to_le_bytes());
        data
    }

    fn last(traces: &Traces, folder: &str, names: &[&str]) -> Option<i64> {
        let used = Used {
            folder: Some(Path::new(folder)),
            family: Some("Kite.Paper_abc"),
            own_names: &names.iter().map(|&name| name.to_owned()).collect(),
        };
        traces.last(&used, 100 * DAY)
    }

    #[test]
    fn a_record_without_a_time_says_nothing() {
        let day = (11_644_473_600 + 5) * 10_000_000;
        assert_eq!(started(&record(day)), Some(5));
        assert_eq!(started(&record(0)), None);
        assert_eq!(started(&record(day)[..67]), None);
        assert_eq!(started(&[]), None);
    }

    #[test]
    fn names_are_read_back() {
        assert_eq!(unhidden(r"P:\Xvgr\xvgr.rkr"), r"C:\Kite\kite.exe");
        assert_eq!(unhidden("1 è!"), "1 è!");
        assert_eq!(
            prefetched("KITE.EXE-1A2B3C4D.pf").as_deref(),
            Some("kite.exe")
        );
        for name in [
            "KITE.EXE-1A2B.pf",
            "KITE-1A2B3C4D.pf",
            "Layout.ini",
            "AgRobust.db",
        ] {
            assert_eq!(prefetched(name), None, "{name}");
        }
        let drives = [(r"\Device\HarddiskVolume1".to_owned(), 'D')];
        let on = |name| on_drive(name, &drives);
        assert_eq!(
            on(r"\Device\HarddiskVolume1\Kite\kite.exe"),
            Some(r"D:\Kite\kite.exe".into())
        );
        assert_eq!(on(r"\Device\HarddiskVolume12\kite.exe"), None);
    }

    #[test]
    fn a_folder_of_windows_is_named_by_its_id() {
        let windows = placed(r"{F38BF404-1D43-42F2-9305-67DE0B28FC23}\kite.exe");
        assert!(windows.is_absolute() && windows.ends_with("kite.exe"));
        let unknown = r"{00000000-0000-0000-0000-000000000000}\kite.exe";
        assert_eq!(placed(unknown), Path::new(unknown));
    }

    #[test]
    fn the_latest_trace_counts_and_only_if_it_is_a_use() {
        let mut traces = Traces::default();
        assert_eq!(last(&traces, r"C:\Kite", &["kite.exe"]), None);
        traces.started(r"C:\Kite\kite.exe", 10 * DAY);
        traces.started(r"C:\Kite\unins000.exe", 50 * DAY);
        traces.started(r"C:\Kite\bin\KiteSetup.exe", 50 * DAY);
        traces.started(r"C:\Kite Two\two.exe", 60 * DAY);
        assert_eq!(last(&traces, r"c:\kite", &[]), Some(10 * DAY));
        traces.names.insert("kite.exe".into(), 20 * DAY);
        assert_eq!(last(&traces, r"C:\Kite", &[]), Some(10 * DAY));
        assert_eq!(last(&traces, r"C:\Kite", &["kite.exe"]), Some(20 * DAY));
        traces.started("Kite.Paper_abc!App", 30 * DAY);
        traces.started("Kite.Paper_abc!App", 25 * DAY);
        assert_eq!(last(&traces, r"C:\Kite", &[]), Some(30 * DAY));
    }

    #[test]
    fn a_time_that_cannot_be_is_left_out() {
        let mut traces = Traces::default();
        traces.started(r"C:\Kite\kite.exe", 101 * DAY);
        assert_eq!(last(&traces, r"C:\Kite", &[]), None);
        traces.started(r"C:\Kite\kite.exe", 10 * DAY);
        assert_eq!(last(&traces, r"C:\Kite", &[]), Some(10 * DAY));
    }

    #[test]
    fn only_files_that_start_are_named() {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir(folder.path().join("bin")).unwrap();
        for name in ["Kite.EXE", "kite.dll", r"bin\inner.exe"] {
            fs::write(folder.path().join(name), "").unwrap();
        }
        let expected = ["kite.exe", "inner.exe"].map(str::to_owned);
        assert_eq!(program_names(folder.path()), HashSet::from(expected));
    }
}
