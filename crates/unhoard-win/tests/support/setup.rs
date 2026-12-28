//! What the tests need on the disk that the standard library does not make.

use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use windows_sys::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;

/// The name of an entry, before any path is made with it: one that Windows could take for
/// something else, a device or another entry, ends the test.
#[allow(dead_code, reason = "not every test does")]
pub fn plain_name(name: &[u8]) -> &str {
    let name = str::from_utf8(name).unwrap();
    let special = |c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c);
    let plain = !name.is_empty() && !name.ends_with(['.', ' ']) && !name.contains(special);
    assert!(plain && !is_device(name), "{name:?}");
    name
}

/// Whether Windows may take this name for a device, in whatever folder and with any extension.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end().to_ascii_uppercase();
    let port = ["COM", "LPT"].iter().find_map(|at| stem.strip_prefix(at));
    let numbers = "0123456789¹²³";
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$"].contains(&stem.as_str())
        || port.is_some_and(|port| port.chars().count() == 1 && numbers.contains(port))
}

/// Makes a folder that was not there: through a link already there, what is then written into it
/// would go elsewhere.
#[allow(dead_code, reason = "not every test does")]
pub fn new_folder(path: &Path) {
    fs::create_dir(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
}

/// Makes a file one that was written an hour ago, however others have it open.
#[allow(dead_code, reason = "not every test does")]
pub fn make_old(path: &Path) {
    let file = OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .open(path)
        .unwrap();
    let hour = Duration::from_secs(3_600);
    file.set_modified(SystemTime::now() - hour).unwrap();
}

/// The path that Windows takes as it is, of any length.
#[allow(dead_code, reason = "not every test does")]
pub fn verbatim(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

#[allow(dead_code, reason = "not every test does")]
pub fn mklink(kind: &str, link: &Path, target: &Path) {
    let output = Command::new("cmd")
        .args(["/c", "mklink", kind])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(output.status.success(), "mklink {kind} failed");
}

/// Takes the right to list a folder, or what a link leads to, away from everyone, until dropped.
#[allow(dead_code, reason = "not every test does")]
pub struct Closed(PathBuf);

impl Closed {
    #[allow(dead_code, reason = "not every test does")]
    pub fn new(path: PathBuf) -> Self {
        Self::to(path, "(RD)")
    }

    /// Takes other rights away, as `icacls` writes them.
    #[allow(dead_code, reason = "not every test does")]
    pub fn to(path: PathBuf, rights: &str) -> Self {
        Self::icacls(&path, &["/deny", &format!("*S-1-1-0:{rights}"), "/L"]);
        Self(path)
    }

    fn icacls(path: &Path, args: &[&str]) {
        let output = Command::new("icacls").arg(path).args(args).output();
        assert!(output.unwrap().status.success(), "icacls {args:?}");
    }
}

impl Drop for Closed {
    fn drop(&mut self) {
        Self::icacls(&self.0, &["/remove:d", "*S-1-1-0", "/L"]);
    }
}
