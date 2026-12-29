//! Why an operation was not begun, for a program to tell apart.

use std::error::Error;
use std::path::PathBuf;
use std::{fmt, io};

use unhoard_actions::{Refusal, Warning};
use unhoard_core::tree::NodeId;

/// Why nothing at all was done. It is inside the [`io::Error`] that
/// [`operate`](super::operate) and [`delete_for_good`](super::delete_for_good) and the reviews
/// before them return, where [`NotBegun::of`] finds it. An error without one is of something else,
/// such as protected places that cannot be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum NotBegun {
    /// The platform was not made for the tree: both have to come from one scan.
    OtherScan,
    /// The groups of duplicates were found in another tree. After a new scan the duplicates have
    /// to be searched for again.
    OtherSearch,
    /// It is not the disk or folder of the operation or review before.
    OtherDisk,
    /// This item is protected by now. The plan has to be made again.
    Protected {
        node: NodeId,
        path: PathBuf,
        refusal: Refusal,
    },
    /// The plan that was shown did not have this warning about this item. It has to be made and
    /// shown again.
    Warned {
        node: NodeId,
        path: PathBuf,
        warning: Warning,
    },
    /// The log cannot be written. The error that this one is in has the same kind, which is
    /// [`io::ErrorKind::WouldBlock`] while another operation uses the log.
    Log(io::Error),
}

impl NotBegun {
    /// The reason in `error`, if it has one.
    pub fn of(error: &io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref()
    }
}

impl From<NotBegun> for io::Error {
    fn from(why: NotBegun) -> Self {
        let kind = match &why {
            NotBegun::Log(error) => error.kind(),
            _ => io::ErrorKind::InvalidInput,
        };
        Self::new(kind, why)
    }
}

impl fmt::Display for NotBegun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OtherScan => {
                f.write_str("the plan is not of the scan that this platform was made for")
            }
            Self::OtherSearch => {
                f.write_str("the duplicates are not of this scan: search for them again")
            }
            Self::OtherDisk => {
                f.write_str("the operation or review before was of another disk or folder")
            }
            Self::Protected { path, .. } => write!(
                f,
                "{} is protected now, so the plan must be made again",
                path.display()
            ),
            Self::Warned { path, warning, .. } => {
                let why = match warning {
                    Warning::InSynced(_) => "is in a synced folder",
                    Warning::HoldsSynced(_) => "holds a synced folder",
                };
                let path = path.display();
                write!(f, "{path} {why} now, so the plan must be made again")
            }
            Self::Log(error) => write!(f, "{error}"),
        }
    }
}

impl Error for NotBegun {}
