//! What is kept about a scan so that it can be saved and loaded again.

use std::error::Error;
use std::fmt;
use std::io;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SnapshotMeta {
    pub volume_id: u64,
    /// Unix seconds.
    pub taken_at: i64,
    /// Where a later refresh resumes from. Only the platform that wrote it reads it.
    pub cursor: Vec<u8>,
}

#[derive(Debug)]
pub enum SnapshotError {
    Io(io::Error),
    NotASnapshot,
    UnsupportedVersion(u32),
    Corrupt,
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "cannot access the saved scan: {error}"),
            Self::NotASnapshot => f.write_str("not a saved scan"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported saved scan version {version}")
            }
            Self::Corrupt => f.write_str("the saved scan is corrupt"),
        }
    }
}

impl Error for SnapshotError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}
