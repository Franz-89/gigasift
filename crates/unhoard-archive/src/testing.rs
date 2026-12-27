//! A platform for unit tests with nothing special to report.

use std::fs::{self, Metadata};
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

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)?;
        fs::remove_file(from)
    }

    fn utc_offset(&self, _: i64) -> i32 {
        0
    }
}
