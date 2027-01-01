//! Creates the archive beside the folder: written under a temporary name, read
//! back, compared with a second survey and only then given its name.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};

use gigasift_core::scan::Progress;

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

impl Options {
    /// Free space required before writing an archive of the expected size.
    pub fn space_needed(&self, expected: u64) -> u64 {
        // The estimate can fall short.
        expected
            .saturating_add(expected / 20)
            .saturating_add(self.keep_free)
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
    /// For each of [`Survey::entries`], the number of the file that its content was
    /// read from, as [`Platform::lasting_id`] tells it. `None` for folders.
    pub ids: Vec<Option<u64>>,
}

/// Archives the surveyed folder beside itself. The originals are only read, and
/// on any error no file is left behind, or [`Error::leftover`] names it.
///
/// A zip keeps the names, the contents and the dates of the last change. Who owns
/// a file or may open it, and whether it is read-only or hidden, are not kept: say
/// so before the originals go.
///
/// The name of the archive has to be free, also of one that an earlier try made and left
/// there: that one has to go first, or this fails with [`ErrorKind::Exists`].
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

    fn reached(&self, _stage: Stage, _temporary: &File) {}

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

    let mut temporary = Temporary::create(folder, &name, platform)?;
    let job = Job {
        survey,
        platform,
        progress,
        hooks,
        keep_free: options.keep_free,
        archive: &path,
    };
    match build(&job, &mut temporary) {
        Ok((bytes, ids)) => {
            sync_folder(folder);
            Ok(Archive {
                bytes,
                files: survey.files(),
                directories: survey.directories(),
                path,
                ids,
            })
        }
        Err(mut error) => {
            error.leftover = temporary.discard();
            Err(error)
        }
    }
}

/// Returns the size of the archive, and the numbers of the files in it.
fn build(job: &Job, temporary: &mut Temporary) -> Result<(u64, Vec<Option<u64>>), Error> {
    let failure = |e| io_failure(job.archive, e);
    let writing = temporary.file().and_then(File::try_clone);
    let records = job.write(writing.map_err(failure)?)?;
    temporary.written();
    let file = temporary.file().map_err(failure)?;
    job.hooks.reached(Stage::Written, file);
    let stamp = || {
        let metadata = file.metadata().map_err(failure)?;
        Ok::<_, Error>((metadata.len(), metadata.modified().map_err(failure)?))
    };
    let verified = stamp()?;
    verify(file, job.archive, job.survey, &records, job.progress)?;
    job.hooks.reached(Stage::Verified, file);
    check_unchanged(job.survey, job.platform, job.progress)?;
    job.hooks.reached(Stage::Rechecked, file);
    check_cancelled(job.progress)?;
    // What gets the name must still be as it was verified.
    if stamp()? != verified {
        return Err(ErrorKind::Corrupt(job.archive.to_owned()).into());
    }
    temporary.publish(job.archive)?;
    let ids = records.iter().map(|record| record.id).collect();
    Ok((verified.0, ids))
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
    let needed = options.space_needed(estimate.archive_bytes);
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
