//! How the CLI describes a zip and its preflight refusals.

use gigasift_app::removal::ZipRefusal;
use gigasift_archive::ErrorKind;

use crate::show::size;
use crate::words;

/// Where the zip of this folder of the tree goes: beside it, under its name.
pub fn zip_of(folder: &str) -> String {
    format!("{folder}.zip")
}

pub fn refusal(path: &str, why: ZipRefusal) -> (&'static str, String) {
    let error = match why {
        ZipRefusal::Volume(why) => return (words::no_archive_name(why), words::no_archive(why)),
        ZipRefusal::Exists => ErrorKind::Exists(zip_of(path).into()).into(),
        ZipRefusal::CannotKeep(error) => error,
    };
    (
        words::archive_error_name(&error.kind),
        words::archive_error(&error, size),
    )
}
