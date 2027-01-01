//! Why an operation stopped.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use gigasift_core::scan::Progress;

use crate::refusal::Refusals;

#[derive(Debug)]
pub struct Error {
    pub kind: ErrorKind,
    /// A temporary file that could not be removed.
    pub leftover: Option<PathBuf>,
}

#[derive(Debug)]
pub enum ErrorKind {
    Refused(Refusals),
    Cancelled,
    InUse(PathBuf),
    Changed(PathBuf),
    NoSpace { needed: u64, free: u64 },
    DiskFull,
    Exists(PathBuf),
    Corrupt(PathBuf),
    Io { path: PathBuf, source: io::Error },
}

impl From<ErrorKind> for Error {
    fn from(kind: ErrorKind) -> Self {
        Self {
            kind,
            leftover: None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Refused(refusals) => {
                write!(f, "{} items cannot be archived", refusals.total())?;
            }
            ErrorKind::Cancelled => f.write_str("cancelled")?,
            ErrorKind::InUse(path) => write!(f, "in use: {}", path.display())?,
            ErrorKind::Changed(path) => {
                write!(f, "changed during the operation: {}", path.display())?;
            }
            ErrorKind::NoSpace { needed, free } => {
                write!(f, "not enough space: {needed} bytes needed, {free} free")?;
            }
            ErrorKind::DiskFull => f.write_str("the disk is full")?,
            ErrorKind::Exists(path) => write!(f, "already exists: {}", path.display())?,
            ErrorKind::Corrupt(path) => write!(f, "failed verification: {}", path.display())?,
            ErrorKind::Io { path, source } => write!(f, "{}: {source}", path.display())?,
        }
        match &self.leftover {
            Some(path) => write!(f, " (temporary file left behind: {})", path.display()),
            None => Ok(()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub(crate) fn check_cancelled(progress: &Progress) -> Result<(), Error> {
    if progress.is_cancelled() {
        Err(ErrorKind::Cancelled.into())
    } else {
        Ok(())
    }
}

/// Classifies a failed operation on `path`.
pub(crate) fn io_failure(path: &Path, source: io::Error) -> Error {
    let kind = match source.kind() {
        _ if is_sharing_violation(&source) => ErrorKind::InUse(path.to_owned()),
        io::ErrorKind::ResourceBusy => ErrorKind::InUse(path.to_owned()),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => ErrorKind::DiskFull,
        _ => ErrorKind::Io {
            path: path.to_owned(),
            source,
        },
    };
    kind.into()
}

/// Like [`io_failure`], for an entry that was already seen to be there.
pub(crate) fn entry_failure(path: &Path, source: io::Error) -> Error {
    match source.kind() {
        // A folder replaced by a file answers "not a directory".
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
            ErrorKind::Changed(path.to_owned()).into()
        }
        _ => io_failure(path, source),
    }
}

#[cfg(windows)]
fn is_sharing_violation(error: &io::Error) -> bool {
    // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
    matches!(error.raw_os_error(), Some(32 | 33))
}

#[cfg(not(windows))]
fn is_sharing_violation(_: &io::Error) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_of(source: io::Error) -> ErrorKind {
        io_failure(Path::new("p"), source).kind
    }

    #[test]
    fn classifies_busy_and_full() {
        let busy = kind_of(io::ErrorKind::ResourceBusy.into());
        assert!(matches!(busy, ErrorKind::InUse(_)));
        let full = kind_of(io::ErrorKind::StorageFull.into());
        assert!(matches!(full, ErrorKind::DiskFull));
        let other = kind_of(io::ErrorKind::PermissionDenied.into());
        assert!(matches!(other, ErrorKind::Io { .. }));
    }

    #[cfg(windows)]
    #[test]
    fn sharing_and_lock_violations_mean_in_use() {
        for code in [32, 33] {
            let kind = kind_of(io::Error::from_raw_os_error(code));
            assert!(matches!(kind, ErrorKind::InUse(_)));
        }
    }

    #[test]
    fn names_the_path_and_the_leftover() {
        let mut error = entry_failure(Path::new("gone"), io::ErrorKind::NotFound.into());
        error.leftover = Some("half.part".into());
        let text = error.to_string();
        assert!(
            text.contains("gone") && text.contains("half.part"),
            "{text}"
        );
    }
}
