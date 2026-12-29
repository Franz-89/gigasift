//! A platform for unit tests with nothing special to report.

use std::fs::{self, File, Metadata};
use std::io;
use std::path::Path;

use crate::platform::{Facts, Platform};

pub(crate) struct Plain;

impl Platform for Plain {
    fn facts(&self, _: &Path, _: &Metadata) -> io::Result<Facts> {
        Ok(Facts {
            names: 1,
            link: false,
            encrypted: false,
            cloud: false,
            extra_streams: false,
            changed: 0,
        })
    }

    fn free_space(&self, _: &Path) -> io::Result<u64> {
        Ok(u64::MAX)
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        check_leads(from, file)?;
        fs::hard_link(from, to)?;
        fs::remove_file(from)
    }

    fn remove(&self, file: &File, path: &Path) -> io::Result<()> {
        check_leads(path, file)?;
        fs::remove_file(path)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        number(&file.metadata().ok()?)
    }

    fn utc_offset(&self, _: i64) -> i32 {
        0
    }
}

/// Device and inode, which `std` does not tell on Windows.
fn place(metadata: &Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// `std` tells no number of a file on Windows.
fn number(metadata: &Metadata) -> Option<u64> {
    #[cfg(unix)]
    return Some(std::os::unix::fs::MetadataExt::ino(metadata));
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// Fails if another file has the name by now, where that can be told.
fn check_leads(path: &Path, file: &File) -> io::Result<()> {
    if place(&fs::symlink_metadata(path)?) == place(&file.metadata()?) {
        Ok(())
    } else {
        Err(io::ErrorKind::NotFound.into())
    }
}
