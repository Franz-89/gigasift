//! What stands for what was moved, the archive of a folder or the copy of a duplicate, and the
//! check that it still does before the moved item is deleted for good.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use unhoard_actions::{
    Action, Binned, Ending, Failure, Freed, InBin, Intent, Irrevocable, Journal, Ledger, Platform,
    Ticket, free_now,
};
use unhoard_core::scan::Progress;
use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
};

use super::{JOURNAL_LIMIT, disk_path};
use crate::act::archive::{check_no_writer, reparse_holds_data, reparse_tag, standard_info};
use crate::act::item::{basic_info, is_away};
use crate::relative::SHARE_ALL;
use crate::store::hold_private;
use crate::volume::QuietErrors;
use crate::walk::{Identity, identity_of, os_name};

/// A file as it was at one moment. Where the disk gives no id, or keeps no time of the last
/// change, the rest is all there is to tell it by.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(super) struct Sight {
    identity: Option<Identity>,
    /// Sizes and times as Windows counts them, as in the stamps of the duplicates.
    pub(super) size: u64,
    created: i64,
    pub(super) modified: i64,
    pub(super) changed: i64,
}

/// Opens a file for reading, without reading it, and tells what it is. Fails for what is no
/// file, what is only in the cloud and what another program is writing.
pub(super) fn sight(path: &Path) -> io::Result<Sight> {
    let _quiet = QuietErrors::new();
    let open = |options: &mut OpenOptions| {
        options
            .share_mode(SHARE_ALL)
            .custom_flags(
                FILE_FLAG_BACKUP_SEMANTICS
                    | FILE_FLAG_OPEN_REPARSE_POINT
                    | FILE_FLAG_OPEN_NO_RECALL,
            )
            .open(path)
    };
    // Asked first, as nothing is to be read of what is only in the cloud.
    let asking = open(OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES))?;
    let attributes = basic_info(&asking)?.FileAttributes;
    if is_away(attributes) {
        return Err(io::Error::other("it is only in the cloud"));
    }
    let tag = reparse_tag(&asking, attributes)?;
    if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 || reparse_holds_data(attributes, tag) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "it is no longer a file",
        ));
    }
    let file = open(OpenOptions::new().read(true))?;
    check_no_writer(&file)?;
    let basic = basic_info(&file)?;
    Ok(Sight {
        identity: identity_of(&file),
        size: u64::try_from(standard_info(&file)?.EndOfFile)
            .map_err(|_| io::ErrorKind::InvalidData)?,
        created: basic.CreationTime,
        modified: basic.LastWriteTime,
        changed: basic.ChangeTime.max(0),
    })
}

/// One file that stands for something moved.
#[derive(Debug)]
pub(super) struct Stood {
    /// Its names, the root first.
    pub(super) names: Vec<Vec<u8>>,
    /// `Err` says why it could not be looked at when it was to be noted.
    pub(super) sight: Result<Sight, String>,
}

#[derive(Debug)]
pub(super) enum Standing {
    /// Nothing is needed to stand for it.
    Plain,
    Archive(Stood),
    /// Every file of the copies that stayed.
    Copy(Vec<Stood>),
}

/// What stands for each item an operation moved: see [`free_with`].
#[derive(Debug, Default)]
pub struct Kept {
    /// By the names of the item.
    pub(super) items: HashMap<Vec<Vec<u8>>, Standing>,
}

impl Kept {
    /// The archive made of the folder with these names, the root first, whether or not the
    /// folder was moved.
    pub fn archive<N: AsRef<[u8]>>(&self, item: &[N]) -> Option<PathBuf> {
        let names: Vec<Vec<u8>> = item.iter().map(|name| name.as_ref().to_vec()).collect();
        match self.items.get(&names)? {
            Standing::Archive(archive) => Some(shown(&archive.names)),
            Standing::Plain | Standing::Copy(_) => None,
        }
    }

    fn check<P: Platform>(&self, item: &InBin<P::Receipt>, platform: &P) -> Result<(), Unkept> {
        let zip = matches!(item.action(), Action::Zip { .. });
        match self.items.get(item.path()) {
            Some(Standing::Plain) if !zip => Ok(()),
            Some(Standing::Archive(archive)) if zip => {
                still_there(platform, archive).map_err(|why| Unkept::Archive {
                    path: shown(&archive.names),
                    why,
                })
            }
            Some(Standing::Copy(files)) if !zip => files.iter().try_for_each(|file| {
                still_there(platform, file).map_err(|why| Unkept::Copy {
                    path: shown(&file.names),
                    why,
                })
            }),
            _ => Err(Unkept::Unknown),
        }
    }
}

/// The path as it is shown to people.
pub(super) fn shown(names: &[Vec<u8>]) -> PathBuf {
    let path = disk_path(names);
    let text = path.as_os_str().as_encoded_bytes();
    match text.strip_prefix(br"\\?\UNC\") {
        Some(share) => PathBuf::from(os_name(&[br"\\", share].concat())),
        None => match text.strip_prefix(br"\\?\") {
            Some(plain) => PathBuf::from(os_name(plain)),
            None => path,
        },
    }
}

fn still_there<P: Platform>(platform: &P, stood: &Stood) -> Result<(), Altered> {
    let then = stood.sight.as_ref();
    let then = then.map_err(|why| Altered::Unreadable(why.clone()))?;
    let names: Vec<&[u8]> = stood.names.iter().map(Vec::as_slice).collect();
    // No link is followed on the way, and the folders there stay while it is looked at.
    let _held = platform.open(&names).map_err(|failure| match failure {
        Failure::Missing => Altered::Missing,
        Failure::InUse => Altered::InUse,
        Failure::Denied => Altered::Unreadable("access is denied".to_owned()),
        Failure::Other(why) => Altered::Unreadable(why),
    })?;
    let now = sight(&disk_path(&stood.names)).map_err(Altered::from)?;
    (now == *then).then_some(()).ok_or(Altered::Changed)
}

/// Why an item stays in the Bin. It is the error of
/// [`Skip::Refused`](unhoard_actions::Skip::Refused).
#[derive(Debug)]
pub enum Unkept {
    /// What is kept says nothing of this item.
    Unknown,
    /// The archive of the folder.
    Archive { path: PathBuf, why: Altered },
    /// A file of the copy of the duplicate.
    Copy { path: PathBuf, why: Altered },
}

/// How what was to stand for an item fails to.
#[derive(Debug)]
pub enum Altered {
    Missing,
    /// Written to, or another file is there.
    Changed,
    InUse,
    /// Whether it is as it was cannot be told.
    Unreadable(String),
}

impl From<io::Error> for Altered {
    fn from(error: io::Error) -> Self {
        let shared = [ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION];
        let code = error.raw_os_error().map(|code| code as u32);
        match error.kind() {
            _ if code.is_some_and(|code| shared.contains(&code)) => Self::InUse,
            io::ErrorKind::ResourceBusy => Self::InUse,
            io::ErrorKind::NotFound => Self::Missing,
            io::ErrorKind::InvalidData => Self::Changed,
            _ => Self::Unreadable(error.to_string()),
        }
    }
}

impl fmt::Display for Unkept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (what, path, why) = match self {
            Self::Unknown => return f.write_str("nothing is known to stand for it"),
            Self::Archive { path, why } => ("the archive", path, why),
            Self::Copy { path, why } => ("the copy that stayed", path, why),
        };
        write!(f, "{what} {} ", path.display())?;
        match why {
            Altered::Missing => f.write_str("is missing"),
            Altered::Changed => f.write_str("is not as it was"),
            Altered::InUse => f.write_str("is in use"),
            Altered::Unreadable(why) => write!(f, "cannot be checked: {why}"),
        }
    }
}

impl Error for Unkept {}

/// Deletes for good what an operation has just put in the Bin, as [`free_now`] does, and only
/// while what stands for each item is still as it was. It is looked at again for each item,
/// right before it. What is refused stays in the Bin, and can be tried again.
///
/// If the log cannot be written nothing is deleted, which [`Freed::stopped`] tells.
pub(crate) fn free_with<P: Platform>(
    bin: Binned<P::Receipt>,
    kept: &Kept,
    consent: Irrevocable,
    platform: &P,
    journal: &Path,
    progress: &Progress,
) -> Freed<P::Receipt> {
    // An error would take `bin` with it, and what is in the Bin could not be freed any more.
    let opened = journal
        .parent()
        .ok_or_else(|| io::ErrorKind::InvalidInput.into())
        .and_then(hold_private)
        .and_then(|held| Ok((held, Journal::open(journal, JOURNAL_LIMIT)?)));
    let mut check = |item: &InBin<P::Receipt>| Ok(kept.check(item, platform)?);
    let free =
        |ledger: &mut dyn Ledger| free_now(bin, consent, platform, &mut check, ledger, progress);
    match opened {
        Ok((_held, mut journal)) => free(&mut journal),
        Err(error) => free(&mut Unwritten(Some(error))),
    }
}

/// The ledger of a log that could not be opened: it says why, and so nothing is touched.
struct Unwritten(Option<io::Error>);

impl Ledger for Unwritten {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        Err(self.0.take().unwrap_or_else(|| io::ErrorKind::Other.into()))
    }

    fn settle(&mut self, _: Ticket, _: &Ending) -> io::Result<()> {
        Ok(())
    }
}
