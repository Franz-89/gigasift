//! Creates the archive beside the folder: written under a temporary name, read
//! back, compared with a second survey and only then given its name.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};

use unhoard_core::scan::Progress;

use crate::error::{Error, ErrorKind, check_cancelled, io_failure};
use crate::estimate::Estimate;
use crate::names;
use crate::platform::Platform;
use crate::publish::{Temporary, check_free, sync_folder};
use crate::recheck::check_unchanged;
use crate::survey::{Entry, Survey};
use crate::verify::verify;
use crate::write::{Job, LARGE};

#[derive(Clone, Debug)]
pub struct Options {
    /// File name of the archive; `<folder>.zip` if absent.
    pub name: Option<String>,
    /// Bytes that must stay free on the volume.
    pub keep_free: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            name: None,
            keep_free: 512 << 20,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Archive {
    pub path: PathBuf,
    /// Size of the archive file.
    pub bytes: u64,
    pub files: u64,
    /// The archived folder included.
    pub directories: u64,
}

/// Archives the surveyed folder beside itself. The originals are only read, and
/// on any error no file is left behind, or [`Error::leftover`] names it.
///
/// The originals are still in use as far as this function knows: before moving
/// or deleting them, [`check_unchanged`] must be run again, as they can change
/// after the last look taken here.
///
/// Verification reads every byte again, so `progress` counts them twice.
pub fn create(
    survey: &Survey,
    estimate: &Estimate,
    options: &Options,
    platform: &dyn Platform,
    progress: &Progress,
) -> Result<Archive, Error> {
    create_with(survey, estimate, options, platform, progress, &System)
}

/// Where the archive is written.
pub(crate) trait Output: Write + Seek {
    fn sync(&mut self) -> io::Result<()>;
}

impl Output for File {
    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Stage {
    Written,
    Verified,
    /// The folder was found unchanged; the archive is about to get its name.
    Rechecked,
}

/// The system operations that tests replace, to make them fail at chosen moments.
pub(crate) trait Hooks {
    fn output(&self, file: File) -> Box<dyn Output> {
        Box::new(file)
    }

    fn reached(&self, _stage: Stage, _temporary: &Path) {}

    fn remove(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    /// Files of this size or more get the 64-bit fields.
    fn large_from(&self) -> u64 {
        LARGE
    }

    /// Bytes written between two looks at the free space.
    fn space_interval(&self) -> u64 {
        64 << 20
    }
}

struct System;

impl Hooks for System {}

fn create_with(
    survey: &Survey,
    estimate: &Estimate,
    options: &Options,
    platform: &dyn Platform,
    progress: &Progress,
    hooks: &dyn Hooks,
) -> Result<Archive, Error> {
    check_cancelled(progress)?;
    // A surveyed folder is never a volume root.
    let folder = survey.folder().parent().unwrap_or(survey.folder());
    let name = archive_name(survey, options, folder)?;
    let path = folder.join(&name);
    check_free(&path)?;
    check_space(estimate, options, folder, platform)?;
    progress.set_bytes_total(survey.bytes().saturating_mul(2));

    let (mut temporary, file) = Temporary::create(folder, &name, hooks)?;
    let job = Job {
        survey,
        platform,
        progress,
        hooks,
        keep_free: options.keep_free,
        archive: &path,
    };
    match build(&job, file, &mut temporary) {
        Ok(bytes) => {
            sync_folder(folder);
            Ok(Archive {
                bytes,
                files: survey.files(),
                directories: survey.directories(),
                path,
            })
        }
        Err(mut error) => {
            error.leftover = temporary.discard();
            Err(error)
        }
    }
}

/// Returns the size of the archive.
fn build(job: &Job, file: File, temporary: &mut Temporary) -> Result<u64, Error> {
    let failure = |e| io_failure(job.archive, e);
    let same = file.try_clone().map_err(failure)?;
    let records = job.write(file)?;
    let held = job.platform.written(temporary.path(), same);
    job.hooks.reached(Stage::Written, temporary.path());
    let stamp = |path: &Path| {
        let failure = |e| io_failure(job.archive, e);
        let metadata = fs::symlink_metadata(path).map_err(failure)?;
        Ok::<_, Error>((metadata.len(), metadata.modified().map_err(failure)?))
    };
    let verified = stamp(temporary.path())?;
    let checked = match held {
        Some(file) => file,
        None => File::open(temporary.path()).map_err(failure)?,
    };
    verify(&checked, job.archive, job.survey, &records, job.progress)?;
    job.hooks.reached(Stage::Verified, temporary.path());
    check_unchanged(job.survey, job.platform, job.progress)?;
    job.hooks.reached(Stage::Rechecked, temporary.path());
    check_cancelled(job.progress)?;
    // What gets the name must still be what was verified.
    if stamp(temporary.path())? != verified {
        return Err(ErrorKind::Corrupt(job.archive.to_owned()).into());
    }
    temporary.publish(job.archive, job.platform)?;
    Ok(verified.0)
}

fn archive_name(survey: &Survey, options: &Options, folder: &Path) -> Result<String, Error> {
    let Some(name) = &options.name else {
        let root = survey.entries().first().map_or("", Entry::archive_name);
        return Ok(format!("{}.zip", root.trim_end_matches('/')));
    };
    // Something must come before the extension.
    let ends_with_zip = name
        .len()
        .checked_sub(4)
        .filter(|&start| start > 0)
        .and_then(|start| name.get(start..))
        .is_some_and(|end| end.eq_ignore_ascii_case(".zip"));
    if ends_with_zip && names::check(OsStr::new(name)).is_ok() {
        Ok(name.clone())
    } else {
        let message = "the archive name must be a plain file name ending in .zip";
        let source = io::Error::new(io::ErrorKind::InvalidInput, message);
        Err(io_failure(&folder.join(name), source))
    }
}

fn check_space(
    estimate: &Estimate,
    options: &Options,
    folder: &Path,
    platform: &dyn Platform,
) -> Result<(), Error> {
    let expected = estimate.archive_bytes;
    // The estimate can fall short.
    let needed = expected
        .saturating_add(expected / 20)
        .saturating_add(options.keep_free);
    let free = platform
        .free_space(folder)
        .map_err(|e| io_failure(folder, e))?;
    if free < needed {
        return Err(ErrorKind::NoSpace { needed, free }.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
