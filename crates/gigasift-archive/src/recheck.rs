//! Looks at a surveyed folder again, for anything that has changed since.

use std::io;
use std::path::PathBuf;

use gigasift_core::scan::Progress;

use crate::error::{Error, ErrorKind};
use crate::platform::Platform;
use crate::survey::{Entry, Survey, survey_uncounted};

/// Fails with [`ErrorKind::Changed`] if anything in the surveyed folder was
/// added, removed or altered. `progress` only serves to cancel.
///
/// [`create`](crate::create) does this before naming the archive. Do it again
/// immediately before moving the originals away: the folder may have changed
/// since, and what changed is not in the archive.
pub fn check_unchanged(
    before: &Survey,
    platform: &dyn Platform,
    progress: &Progress,
) -> Result<(), Error> {
    let changed = |path: PathBuf| Error::from(ErrorKind::Changed(path));
    let after = survey_uncounted(before.folder(), platform, progress).map_err(|error| {
        match error.kind {
            ErrorKind::Refused(refusals) => {
                let first = refusals.listed().first();
                changed(first.map_or_else(|| before.folder().to_owned(), |r| r.path.clone()))
            }
            // The folder itself is gone or is no longer one.
            ErrorKind::Io { path, source }
                if matches!(
                    source.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                changed(path)
            }
            kind => kind.into(),
        }
    })?;
    match first_difference(before, &after) {
        Some(path) => Err(changed(path)),
        None => Ok(()),
    }
}

/// The first entry, in name order, that was added, removed or altered.
pub(crate) fn first_difference(before: &Survey, after: &Survey) -> Option<PathBuf> {
    let same = |a: &Entry, b: &Entry| {
        a.archive_name() == b.archive_name()
            && a.size() == b.size()
            && a.modified() == b.modified()
            && a.changed() == b.changed()
    };
    let (old, new) = (before.entries(), after.entries());
    let at = old
        .iter()
        .zip(new)
        .position(|(a, b)| !same(a, b))
        .unwrap_or(old.len().min(new.len()));
    match (old.get(at), new.get(at)) {
        // The smaller name is the one the other list lacks.
        (Some(a), Some(b)) if b.archive_name() < a.archive_name() => Some(after.path(b)),
        (Some(a), _) => Some(before.path(a)),
        (None, b) => b.map(|b| after.path(b)),
    }
}
