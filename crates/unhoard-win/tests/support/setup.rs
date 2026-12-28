//! What the tests need on the disk that the standard library does not make.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The path that Windows takes as it is, of any length.
pub fn verbatim(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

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
pub struct Closed(PathBuf);

impl Closed {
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
