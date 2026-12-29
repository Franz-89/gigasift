//! Every word with which the command line tells what the libraries answer.
//!
//! Each state has a text for a person and, beside it, a `_name` for JSON. The names are a promise
//! to other programs: once published they do not change. The texts may.
//!
//! Texts start in lower case and have no full stop, so that they can follow a path or a label. Some
//! carry paths or messages of the system, which come from the disk: pass the whole text through
//! `printable` before it reaches the terminal. Sizes are written by the [`Sizes`] of the caller.

// Every match here names all the variants, so that a new one does not compile until it has its
// words.

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "goes with the first command that tells an outcome, a refusal or a suggestion"
    )
)]

use std::io;
use std::path::Path;

use unhoard_actions::{
    Action, Ending, Failure, ItemWarning, Loss, NoBin, NoZip, PlaceKind, Reason, Refusal, Skip,
    Status, Stop, Warning,
};
use unhoard_archive::{ErrorKind, Reason as ZipReason};
use unhoard_dupes::{KeepReason, Kind, Mismatch, UnreadCause, VerifyError};
use unhoard_rules::{Action as Proposed, Level, RuleId, Suggestion, Thresholds};
use unhoard_win::act::places::PlacesError;
use unhoard_win::act::{Altered, LeftOut, NotBegun, Unkept, Withheld};

#[cfg(test)]
mod tests;

/// Writes a number of bytes.
pub type Sizes = fn(u64) -> String;

fn counted(count: u64, one: &str, many: &str) -> String {
    let noun = if count == 1 { one } else { many };
    format!("{count} {noun}")
}

/// Where an item was looked at, which decides what helps when it is not as it should be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Context {
    /// On the disk, against the scan.
    Scan,
    /// In the Recycle Bin, against what was moved there.
    Bin,
}

impl Context {
    /// That of an action, as an entry of the log has it.
    pub fn of(action: Action) -> Self {
        match action {
            Action::DeleteFromBin => Self::Bin,
            Action::Recycle | Action::Zip { .. } | Action::DeleteForGood => Self::Scan,
        }
    }
}

fn days(count: u32) -> String {
    counted(count.into(), "day", "days")
}

// What became of an item.

pub fn status(status: &Status, context: Context, size: Sizes) -> String {
    match status {
        Status::InBin => in_bin(),
        Status::Deleted => deleted(),
        Status::Partial { left } => partial(*left),
        Status::SetAside(why) => set_aside(*why),
        Status::Skipped(why) => skipped(why, context, size),
        Status::Failed(why) => failed(why),
        Status::NotReached => "not reached, the operation stopped before it".to_owned(),
    }
}

pub fn status_name(status: &Status) -> &'static str {
    match status {
        Status::InBin => "in_bin",
        Status::Deleted => "deleted",
        Status::Partial { .. } => "partly_deleted",
        Status::SetAside(_) => "set_aside",
        Status::Skipped(_) => "skipped",
        Status::Failed(_) => "failed",
        Status::NotReached => "not_reached",
    }
}

/// An entry of the log. One with no ending was interrupted, or is still going on.
pub fn ending(ending: Option<&Ending>, context: Context, size: Sizes) -> String {
    let Some(ending) = ending else {
        return "not finished: interrupted, or still going on".to_owned();
    };
    match ending {
        Ending::InBin => in_bin(),
        Ending::Deleted => deleted(),
        Ending::Partial { left } => partial(*left),
        Ending::SetAside(why) => set_aside(*why),
        Ending::Skipped(why) => skipped(why, context, size),
        Ending::Failed(why) => failed(why),
    }
}

pub fn ending_name(ending: Option<&Ending>) -> &'static str {
    let Some(ending) = ending else {
        return "unfinished";
    };
    match ending {
        Ending::InBin => "in_bin",
        Ending::Deleted => "deleted",
        Ending::Partial { .. } => "partly_deleted",
        Ending::SetAside(_) => "set_aside",
        Ending::Skipped(_) => "skipped",
        Ending::Failed(_) => "failed",
    }
}

fn in_bin() -> String {
    "moved to the Recycle Bin, its space is not free yet".to_owned()
}

fn deleted() -> String {
    "deleted for good".to_owned()
}

/// `left` is a minimum: what cannot be listed cannot be counted.
fn partial(left: u64) -> String {
    let left = counted(left, "item is", "items are");
    format!("only partly deleted, at least {left} left")
}

fn set_aside(why: NoBin) -> String {
    format!("not moved: {}", no_bin(why))
}

fn skipped(why: &Skip, context: Context, size: Sizes) -> String {
    format!("skipped: {}", skip(why, context, size))
}

/// The system may have acted before it gave the error.
fn failed(why: &Failure) -> String {
    format!("failed, check whether it is still there: {}", failure(why))
}

pub fn no_bin(why: NoBin) -> &'static str {
    match why {
        NoBin::Disabled => "the Recycle Bin is turned off for this drive",
        NoBin::TooLarge => "it is too large for the Recycle Bin",
        NoBin::Full => {
            "the Recycle Bin would drop older items to make room, empty it and try again"
        }
        NoBin::PathTooLong => "its path is too long for the Recycle Bin",
        NoBin::Unsupported => "this drive has no Recycle Bin",
        NoBin::CloudOnly => {
            "its content is only in the cloud, and deleting it would delete it there too"
        }
        NoBin::Unknown => "there is no way to be sure that the Recycle Bin would keep it",
    }
}

pub fn no_bin_name(why: NoBin) -> &'static str {
    match why {
        NoBin::Disabled => "bin_off",
        NoBin::TooLarge => "too_large",
        NoBin::Full => "bin_full",
        NoBin::PathTooLong => "path_too_long",
        NoBin::Unsupported => "no_bin",
        NoBin::CloudOnly => "cloud_only",
        NoBin::Unknown => "bin_unsure",
    }
}

pub fn failure(why: &Failure) -> &str {
    match why {
        Failure::Missing => "it is not there",
        Failure::InUse => "another program is using it, close it and try again",
        Failure::Denied => "Windows denied access to it",
        Failure::Other(why) => why,
    }
}

pub fn failure_name(why: &Failure) -> &'static str {
    match why {
        Failure::Missing => "missing",
        Failure::InUse => "in_use",
        Failure::Denied => "access_denied",
        Failure::Other(_) => "system_error",
    }
}

/// Why an item was left alone. A zip made for it may be there all the same.
pub fn skip(why: &Skip, context: Context, size: Sizes) -> String {
    let in_bin = context == Context::Bin;
    let text = match why {
        Skip::Missing if in_bin => "it is not in the Recycle Bin any more",
        Skip::Missing => "it is not there any more",
        Skip::Replaced if in_bin => {
            "something else is in its place in the Recycle Bin, check there"
        }
        Skip::Replaced => "something else is in its place now, scan again",
        Skip::Changed if in_bin => {
            "it was written to after it went to the Recycle Bin, check it there"
        }
        Skip::Changed => "it was written to after the scan, scan again",
        Skip::Unexpected => "the folder holds something that the scan did not see, scan again",
        Skip::ContentChanged if in_bin => {
            "something in it changed after it went to the Recycle Bin, check it there"
        }
        Skip::ContentChanged => "something in the folder changed after the scan, scan again",
        Skip::Ambiguous => "two entries have the same path and cannot be told apart",
        Skip::Unreadable(why) => {
            return format!("the folder could not be listed: {}", failure(why));
        }
        Skip::NotCleared => "something inside it that had to be moved first is still there",
        // Read back from the log it is only the text that was written there.
        Skip::Refused(why) => {
            return if let Some(why) = why.downcast_ref::<Withheld>() {
                withheld(why, size)
            } else if let Some(why) = why.downcast_ref::<Unkept>() {
                unkept(why)
            } else {
                why.to_string()
            };
        }
        Skip::NoBin(why) => return format!("the original stays, as {}", no_bin(*why)),
        Skip::Cancelled => "cancelled before its turn",
        Skip::NoReceipt => {
            "it cannot be found in the Recycle Bin again, delete it from there yourself"
        }
    };
    text.to_owned()
}

pub fn skip_name(why: &Skip) -> &'static str {
    match why {
        Skip::Missing => "missing",
        Skip::Replaced => "replaced",
        Skip::Changed => "changed",
        Skip::Unexpected => "new_content",
        Skip::ContentChanged => "content_changed",
        Skip::Ambiguous => "ambiguous",
        Skip::Unreadable(_) => "unreadable",
        Skip::NotCleared => "not_cleared",
        Skip::Refused(_) => "check_failed",
        Skip::NoBin(_) => "no_bin",
        Skip::Cancelled => "cancelled",
        Skip::NoReceipt => "not_found_in_bin",
    }
}

/// Why an operation did not go through all, or could not write it down. With a log that cannot
/// be written, all may have been done nonetheless.
pub fn stop(why: &Stop) -> String {
    match why {
        Stop::Cancelled => "cancelled, what was already done stays done".to_owned(),
        Stop::Ledger { error, unrecorded } => match unrecorded {
            true => format!(
                "the log could not be written ({error}), and the last item acted on is not in it"
            ),
            false => format!("the log could not be written, it may be incomplete: {error}"),
        },
    }
}

pub fn stop_name(why: &Stop) -> &'static str {
    match why {
        Stop::Cancelled => "cancelled",
        Stop::Ledger {
            unrecorded: true, ..
        } => "last_not_logged",
        Stop::Ledger {
            unrecorded: false, ..
        } => "log_failed",
    }
}

// What is going to be done.

pub fn action(action: Action) -> &'static str {
    match action {
        Action::Recycle => "move to the Recycle Bin",
        Action::Zip { .. } => {
            "zip, then move the originals to the Recycle Bin (a zip does not keep owners, \
             permissions, or whether a file is read-only or hidden)"
        }
        Action::DeleteForGood => "delete for good, which cannot be undone",
        Action::DeleteFromBin => "delete for good from the Recycle Bin, which cannot be undone",
    }
}

pub fn action_name(action: Action) -> &'static str {
    match action {
        Action::Recycle => "recycle",
        Action::Zip { .. } => "zip",
        Action::DeleteForGood => "delete_for_good",
        Action::DeleteFromBin => "delete_from_bin",
    }
}

pub fn proposed_action(action: Proposed) -> &'static str {
    match action {
        Proposed::Delete => "move to the Recycle Bin",
        Proposed::Zip => "zip, then move the originals to the Recycle Bin",
        Proposed::EmptyRecycleBin => "empty the Recycle Bin",
        Proposed::Choose => "choose what to do with each one",
        Proposed::Explain => "nothing to delete here, only an explanation",
    }
}

pub fn proposed_action_name(action: Proposed) -> &'static str {
    match action {
        Proposed::Delete => "recycle",
        Proposed::Zip => "zip",
        Proposed::EmptyRecycleBin => "empty_bin",
        Proposed::Choose => "choose",
        Proposed::Explain => "explain",
    }
}

// What stays, and what to know before going on.

/// What a protected place is.
pub fn place_text(kind: PlaceKind) -> &'static str {
    match kind {
        PlaceKind::Locked => "a protected system file or folder",
        PlaceKind::RootOnly | PlaceKind::FreeInside => {
            "a folder that must stay, though what is in it may go"
        }
        PlaceKind::Program => "an installed program, which its uninstaller removes",
        PlaceKind::OtherProfile => "the folder of another user",
        PlaceKind::OwnData => "Unhoard or its data",
        PlaceKind::Synced => "a synced folder",
        PlaceKind::Free => "something that may be removed",
    }
}

pub fn place_name(kind: PlaceKind) -> &'static str {
    match kind {
        PlaceKind::Locked => "locked",
        PlaceKind::RootOnly => "contents_only",
        PlaceKind::Program => "program",
        PlaceKind::OtherProfile => "other_profile",
        PlaceKind::OwnData => "own_data",
        PlaceKind::Synced => "synced",
        PlaceKind::FreeInside => "contents_only_in_protected",
        PlaceKind::Free => "removable_in_protected",
    }
}

pub fn refusal(why: Refusal) -> String {
    let text = match why {
        Refusal::NotInTree => "it is not in the scan",
        Refusal::Root => "it is the whole folder that was scanned, scan the one above it",
        Refusal::Unplaced => "the scan does not know where on the disk it is",
        Refusal::Protected(found) => {
            let place = place_text(found.kind);
            return match found.kind {
                // These two protect the folder itself and nothing inside it.
                PlaceKind::RootOnly | PlaceKind::FreeInside => format!("it is {place}"),
                PlaceKind::Locked
                | PlaceKind::Program
                | PlaceKind::OtherProfile
                | PlaceKind::OwnData
                | PlaceKind::Synced
                | PlaceKind::Free => format!("it is, or is inside, {place}"),
            };
        }
        Refusal::Holds(found) => return format!("it holds {}", place_text(found.kind)),
        Refusal::ListedTwice => "a folder moved while it was being scanned, scan again",
    };
    text.to_owned()
}

pub fn refusal_name(why: Refusal) -> &'static str {
    match why {
        Refusal::NotInTree => "not_in_scan",
        Refusal::Root => "scanned_root",
        Refusal::Unplaced => "no_position",
        Refusal::Protected(_) => "protected",
        Refusal::Holds(_) => "holds_protected",
        Refusal::ListedTwice => "listed_twice",
    }
}

/// Why nothing will be done to something that was chosen.
pub fn refused(why: Reason) -> String {
    match why {
        Reason::Guard(why) => refusal(why),
        Reason::Conflict => {
            "both deleting and zipping were asked for it, choose one of the two".to_owned()
        }
        Reason::CannotZip(why) => no_zip(why).to_owned(),
    }
}

pub fn refused_name(why: Reason) -> &'static str {
    match why {
        Reason::Guard(why) => refusal_name(why),
        Reason::Conflict => "conflict",
        Reason::CannotZip(why) => no_zip_name(why),
    }
}

pub fn no_zip(why: NoZip) -> &'static str {
    match why {
        NoZip::NotAFolder => "only a folder can be zipped",
        NoZip::Link => "it is or holds a link, which a zip would not keep",
        NoZip::SeveralNames => "it holds a file with several names, which a zip would not keep",
        NoZip::Cloud => "some of it may be only in the cloud, download it first",
    }
}

pub fn no_zip_name(why: NoZip) -> &'static str {
    match why {
        NoZip::NotAFolder => "zip_needs_folder",
        NoZip::Link => "zip_link",
        NoZip::SeveralNames => "zip_several_names",
        NoZip::Cloud => "zip_cloud_only",
    }
}

pub fn warning(warning: Warning) -> &'static str {
    match warning {
        Warning::InSynced(_) => "it is synced, so removing it removes it from the cloud too",
        Warning::HoldsSynced(_) => {
            "it holds a synced folder, and what is removed there leaves the cloud too"
        }
    }
}

pub fn warning_name(warning: Warning) -> &'static str {
    match warning {
        Warning::InSynced(_) => "in_synced",
        Warning::HoldsSynced(_) => "holds_synced",
    }
}

pub fn item_warning(found: ItemWarning) -> &'static str {
    match found {
        ItemWarning::Guard(found) => warning(found),
        ItemWarning::CloudPlaceholder => "some of its content may be only in the cloud",
    }
}

pub fn item_warning_name(found: ItemWarning) -> &'static str {
    match found {
        ItemWarning::Guard(found) => warning_name(found),
        ItemWarning::CloudPlaceholder => "cloud_only",
    }
}

/// Why something set aside is left out of the second review.
pub fn loss(why: Loss) -> &'static str {
    match why {
        Loss::NotFound => "it cannot be found in the scan any more",
        Loss::Changed => "it changed after it was set aside, choose it again",
    }
}

pub fn loss_name(why: Loss) -> &'static str {
    match why {
        Loss::NotFound => "not_found",
        Loss::Changed => "changed",
    }
}

// Duplicates.

/// Why a copy is the one proposed to keep.
pub fn keep_reason(why: KeepReason) -> &'static str {
    match why {
        KeepReason::InsideKept => "it is inside a folder that is already being kept",
        KeepReason::SeveralNames => "it has other names, so deleting it would free nothing",
        KeepReason::OutsideTransient => {
            "it is not in a folder for passing files, such as Downloads"
        }
        KeepReason::Oldest => "it has gone unchanged the longest",
        KeepReason::ShortestPath => {
            "it lies in the fewest folders, or has the shortest name, or comes first by name"
        }
    }
}

pub fn keep_reason_name(why: KeepReason) -> &'static str {
    match why {
        KeepReason::InsideKept => "in_kept_folder",
        KeepReason::SeveralNames => "several_names",
        KeepReason::OutsideTransient => "outside_passing_folders",
        KeepReason::Oldest => "oldest",
        KeepReason::ShortestPath => "shortest_path",
    }
}

// The search for duplicates.

pub fn group_kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Files => "files",
        Kind::Folders => "folders",
    }
}

/// The heading of a group of copies; `each` is the size of one.
pub fn group_heading(
    kind: Kind,
    copies: usize,
    each: u64,
    recoverable: u64,
    size: Sizes,
) -> String {
    let kind = group_kind(kind);
    let (each, recoverable) = (size(each), size(recoverable));
    format!("{copies} {kind} of {each} each, {recoverable} recoverable")
}

pub fn proposed_to_stay(why: KeepReason) -> String {
    format!("proposed to stay: {}", keep_reason(why))
}

/// What all the groups together would give back.
pub fn groups_total(groups: usize, shown: usize, recoverable: u64, size: Sizes) -> String {
    if groups == 0 {
        return "no duplicates found".to_owned();
    }
    let groups_text = counted(groups as u64, "group", "groups");
    let recoverable = size(recoverable);
    let shown = if shown < groups {
        format!(", {shown} shown")
    } else {
        String::new()
    };
    format!("{groups_text}, {recoverable} recoverable in all{shown}")
}

pub fn unread_files(count: usize) -> String {
    format!(
        "{} could not be read",
        counted(count as u64, "file", "files")
    )
}

/// How far the comparison is: `most` is the most that may have to be read.
pub fn comparing(files: u64, read: u64, most: u64, size: Sizes) -> String {
    let (read, most) = (size(read), size(most));
    format!("Comparing: {files} files, {read} of at most {most}")
}

pub const SEARCH_STOPPED: &str = "stopped";

pub const SEARCH_STOPPED_AND_KEPT: &str = "stopped, what was read so far is kept";

pub fn scan_not_saved(why: &str) -> String {
    format!("the scan was not saved: {why}")
}

/// Why nothing can be kept between runs.
pub const NO_LOCAL_APP_DATA: &str = "LOCALAPPDATA does not name a folder";

pub fn fingerprints_not_saved(why: &str) -> String {
    format!("what was read is not kept for the next search: {why}")
}

pub const SEARCHING_LEFT_OUT: &str = "a search of a whole disk leaves this folder out, as \
                                      programs keep their data in it: a copy here may be needed";

/// Why nothing of a chosen folder is searched.
pub fn left_out(why: LeftOut) -> &'static str {
    match why {
        LeftOut::Software => {
            "nothing is searched here: the files of Windows and of programs are left alone, \
             copies included"
        }
        LeftOut::System => {
            "nothing is searched here: it is a Recycle Bin or a folder that Windows keeps \
             for itself"
        }
        LeftOut::OtherProfile => "nothing is searched here: it belongs to another user",
    }
}

/// Why a file could not be compared.
pub fn unread_cause(why: &UnreadCause) -> String {
    match why {
        UnreadCause::Changed => "it changed after the scan or while being read".to_owned(),
        UnreadCause::Io(error) => format!("it could not be read: {error}"),
    }
}

pub fn unread_name(why: &UnreadCause) -> &'static str {
    match why {
        UnreadCause::Changed => "changed",
        UnreadCause::Io(_) => "unreadable",
    }
}

/// How a copy fails to be what its group says, to follow the words for the copy.
fn mismatched(why: &Mismatch) -> String {
    match why {
        Mismatch::Changed => "has other content, or changed while being checked".to_owned(),
        Mismatch::Missing => "is missing".to_owned(),
        Mismatch::Io(error) => format!("cannot be read: {error}"),
        Mismatch::ExtraData => "holds extra data that the comparison does not cover".to_owned(),
        Mismatch::Listing => "does not hold the same names as when it was scanned".to_owned(),
    }
}

pub fn mismatch(why: &Mismatch) -> String {
    format!("the copy {}", mismatched(why))
}

pub fn mismatch_name(why: &Mismatch) -> &'static str {
    match why {
        Mismatch::Changed => "changed",
        Mismatch::Missing => "missing",
        Mismatch::Io(_) => "unreadable",
        Mismatch::ExtraData => "extra_data",
        Mismatch::Listing => "names_changed",
    }
}

/// Why nothing of a group may be deleted.
pub fn verify_error(why: &VerifyError) -> String {
    let text = match why {
        VerifyError::KeepNotMember => "the copy to keep is not one of the group",
        VerifyError::NothingDoomed => "no copy was chosen to delete",
        VerifyError::Repeated(_) => "a copy was chosen twice",
        VerifyError::KeepDoomed => "the copy to keep was also chosen to delete",
        VerifyError::NotMember(_) => "something chosen is not a copy of this group",
        VerifyError::Nested(_) => "a chosen copy holds the copy to keep, or lies inside it",
        VerifyError::Cancelled => "cancelled",
        VerifyError::Keep(why) => {
            return format!("the copy to keep {}", mismatched(why));
        }
    };
    text.to_owned()
}

pub fn verify_error_name(why: &VerifyError) -> &'static str {
    match why {
        VerifyError::KeepNotMember => "keep_not_in_group",
        VerifyError::NothingDoomed => "nothing_chosen",
        VerifyError::Repeated(_) => "chosen_twice",
        VerifyError::KeepDoomed => "keep_chosen",
        VerifyError::NotMember(_) => "not_in_group",
        VerifyError::Nested(_) => "nested",
        VerifyError::Cancelled => "cancelled",
        VerifyError::Keep(_) => "keep_failed",
    }
}

// The checks before something is moved, or freed from the Bin.

/// Why the check made before a move left an item where it was.
pub fn withheld(why: &Withheld, size: Sizes) -> String {
    match why {
        Withheld::NoCopyStays => "no other copy of it would stay, leave one out".to_owned(),
        Withheld::CopyGone => {
            "the copy that was to stay is gone or changed, review it again".to_owned()
        }
        Withheld::CopyUnread { path, why } => format!(
            "the copy that was to stay could not be checked, try again: {} {}",
            path.display(),
            altered(why)
        ),
        Withheld::Copy(why) => format!("this copy {}", mismatched(why)),
        Withheld::Kept(why) => format!("the copy that was to stay {}", mismatched(why)),
        Withheld::Group(why) => format!(
            "the duplicates found do not match what was chosen, search again: {}",
            verify_error(why)
        ),
        Withheld::Folder(why) => format!("the folder could not be opened: {}", failure(why)),
        Withheld::Unverifiable(why) => {
            format!("a change to the folder while zipping it could not be ruled out: {why}")
        }
        Withheld::Zip(error) => format!("no zip was made: {}", archive_error(error, size)),
        Withheld::Panicked(why) => {
            format!("the check stopped on an error in Unhoard: {why}")
        }
        Withheld::NotHeld(why) => {
            format!("the zip could not be protected from changes while the folder was moved: {why}")
        }
        Withheld::Partial { file, why } => format!(
            "an unfinished zip is left, delete it: {} ({})",
            file.display(),
            withheld(why, size)
        ),
        Withheld::ArchiveStays { archive, why } => format!(
            "the zip was made but the folder was not moved, delete the zip before trying again: \
             {} ({})",
            archive.display(),
            withheld(why, size)
        ),
    }
}

pub fn withheld_name(why: &Withheld) -> &'static str {
    match why {
        Withheld::NoCopyStays => "no_copy_stays",
        Withheld::CopyGone => "copy_gone",
        Withheld::CopyUnread { .. } => "copy_unchecked",
        Withheld::Copy(_) => "copy_differs",
        Withheld::Kept(_) => "kept_copy_differs",
        Withheld::Group(_) => "group_mismatch",
        Withheld::Folder(_) => "folder_unopened",
        Withheld::Unverifiable(_) => "zip_unverifiable",
        Withheld::Zip(_) => "zip_failed",
        Withheld::Panicked(_) => "program_error",
        Withheld::NotHeld(_) => "zip_unprotected",
        Withheld::Partial { .. } => "unfinished_zip_left",
        Withheld::ArchiveStays { .. } => "zip_left",
    }
}

/// Why an item stays in the Bin instead of being deleted for good.
pub fn unkept(why: &Unkept) -> String {
    match why {
        Unkept::Unknown => {
            "it stays in the Recycle Bin, as nothing is known to stand for it".to_owned()
        }
        Unkept::Archive { path, why } => format!(
            "it stays in the Recycle Bin, as its zip {} {}",
            path.display(),
            altered(why)
        ),
        Unkept::Copy { path, why } => format!(
            "it stays in the Recycle Bin, as the copy that stayed, {}, {}",
            path.display(),
            altered(why)
        ),
    }
}

pub fn unkept_name(why: &Unkept) -> &'static str {
    match why {
        Unkept::Unknown => "nothing_stands_for_it",
        Unkept::Archive { .. } => "zip_altered",
        Unkept::Copy { .. } => "copy_altered",
    }
}

/// What is wrong with a zip or a copy, to follow its path.
pub fn altered(why: &Altered) -> String {
    match why {
        Altered::Missing => "is missing".to_owned(),
        Altered::Changed => "has changed".to_owned(),
        Altered::InUse => "is in use by another program".to_owned(),
        Altered::Untellable => "is on a disk that cannot tell whether it changed".to_owned(),
        Altered::Unreadable(why) => format!("could not be checked ({why})"),
    }
}

pub fn altered_name(why: &Altered) -> &'static str {
    match why {
        Altered::Missing => "missing",
        Altered::Changed => "changed",
        Altered::InUse => "in_use",
        Altered::Untellable => "untellable",
        Altered::Unreadable(_) => "unreadable",
    }
}

// Zips.

fn cannot_keep(total: u64, first: Option<(&Path, ZipReason)>) -> String {
    let text = format!("a zip cannot keep {}", counted(total, "item", "items"));
    let Some((path, why)) = first else {
        return text;
    };
    // With one, it is that one; with more, it stands for the others.
    let join = if total == 1 { ":" } else { ", such as" };
    format!("{text}{join} {} ({})", path.display(), zip_reason(why))
}

/// Why a zip was not made. Of the entries that cannot be kept only the first is told.
pub fn archive_error(error: &unhoard_archive::Error, size: Sizes) -> String {
    let text = match &error.kind {
        ErrorKind::Refused(refusals) => {
            let first = refusals.listed().first();
            let first = first.map(|first| (first.path.as_path(), first.reason));
            cannot_keep(refusals.total(), first)
        }
        ErrorKind::Cancelled => "cancelled".to_owned(),
        ErrorKind::InUse(path) => format!(
            "another program is using a file, close it and try again: {}",
            path.display()
        ),
        ErrorKind::Changed(path) => {
            format!("something changed while being zipped: {}", path.display())
        }
        ErrorKind::NoSpace { needed, free } => format!(
            "not enough free space for the zip: {} needed, {} free",
            size(*needed),
            size(*free)
        ),
        ErrorKind::DiskFull => "the disk is full, free some space and try again".to_owned(),
        ErrorKind::Exists(path) => format!(
            "a file is already there with the name of the zip, move it first: {}",
            path.display()
        ),
        ErrorKind::Corrupt(path) => {
            format!("the zip did not pass the check: {}", path.display())
        }
        ErrorKind::Io { path, source } => {
            format!("could not read or write {}: {source}", path.display())
        }
    };
    match &error.leftover {
        Some(path) => format!(
            "{text} (an unfinished file is left, delete it: {})",
            path.display()
        ),
        None => text,
    }
}

pub fn archive_error_name(kind: &ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Refused(_) => "cannot_zip",
        ErrorKind::Cancelled => "cancelled",
        ErrorKind::InUse(_) => "in_use",
        ErrorKind::Changed(_) => "changed",
        ErrorKind::NoSpace { .. } => "no_space",
        ErrorKind::DiskFull => "disk_full",
        ErrorKind::Exists(_) => "zip_exists",
        ErrorKind::Corrupt(_) => "zip_corrupt",
        ErrorKind::Io { .. } => "io_error",
    }
}

/// Why a zip would not keep one entry as it is.
pub fn zip_reason(why: ZipReason) -> &'static str {
    match why {
        ZipReason::Link => "a link",
        ZipReason::SeveralNames => "a file with several names",
        ZipReason::Encrypted => "encrypted",
        ZipReason::Cloud => "only in the cloud",
        ZipReason::ExtraStreams => "holds hidden extra data that a zip would drop",
        ZipReason::NotUnicode => "its name is not valid text",
        ZipReason::AmbiguousName => "its name would not come out of a zip as it is",
        ZipReason::Special => "neither a file nor a folder",
        ZipReason::NameTooLong => "its path is too long for a zip",
    }
}

pub fn zip_reason_name(why: ZipReason) -> &'static str {
    match why {
        ZipReason::Link => "link",
        ZipReason::SeveralNames => "several_names",
        ZipReason::Encrypted => "encrypted",
        ZipReason::Cloud => "cloud_only",
        ZipReason::ExtraStreams => "extra_streams",
        ZipReason::NotUnicode => "not_unicode",
        ZipReason::AmbiguousName => "ambiguous_name",
        ZipReason::Special => "special",
        ZipReason::NameTooLong => "name_too_long",
    }
}

// Why nothing at all was done.

pub fn not_begun(why: &NotBegun) -> String {
    match why {
        NotBegun::OtherScan => "the list is from another scan, run the command again".to_owned(),
        NotBegun::OtherSearch => {
            "the duplicates are from an earlier scan, search for them again".to_owned()
        }
        NotBegun::OtherDisk => "this is not the disk or folder of the step before".to_owned(),
        NotBegun::Protected {
            path, refusal: why, ..
        } => format!(
            "something became protected, review the list again: {} ({})",
            path.display(),
            refusal(*why)
        ),
        NotBegun::Warned {
            path,
            warning: found,
            ..
        } => format!(
            "there is a new warning, review the list again: {} ({})",
            path.display(),
            warning(*found)
        ),
        NotBegun::Log(error) if error.kind() == io::ErrorKind::WouldBlock => {
            "another Unhoard operation is running, wait for it to end".to_owned()
        }
        NotBegun::Log(error) => {
            format!("nothing was done, as the log cannot be written: {error}")
        }
    }
}

pub fn not_begun_name(why: &NotBegun) -> &'static str {
    match why {
        NotBegun::OtherScan => "other_scan",
        NotBegun::OtherSearch => "other_search",
        NotBegun::OtherDisk => "other_disk",
        NotBegun::Protected { .. } => "now_protected",
        NotBegun::Warned { .. } => "new_warning",
        NotBegun::Log(error) if error.kind() == io::ErrorKind::WouldBlock => "operation_running",
        NotBegun::Log(_) => "log_unavailable",
    }
}

/// Why it could not be told what must be protected, so that nothing can be done.
pub fn places_error(why: &PlacesError) -> String {
    match why {
        PlacesError::Root(error) => format!("the scanned folder could not be read: {error}"),
        PlacesError::System(error) => {
            format!("Windows did not say which folders must be protected: {error}")
        }
        PlacesError::Unreadable(path) => format!(
            "nothing can be done here, as a protected folder cannot be checked: {}",
            path.display()
        ),
        PlacesError::NotInTree(path) => format!(
            "the scan is out of date, scan again: it lacks {}",
            path.display()
        ),
    }
}

pub fn places_error_name(why: &PlacesError) -> &'static str {
    match why {
        PlacesError::Root(_) => "root_unreadable",
        PlacesError::System(_) => "places_unknown",
        PlacesError::Unreadable(_) => "place_unreadable",
        PlacesError::NotInTree(_) => "scan_outdated",
    }
}

// Suggestions.

pub fn level(level: Level) -> &'static str {
    match level {
        Level::Safe => "safe to remove",
        Level::Review => "check before removing",
        Level::Info => "explained only, nothing is deleted here",
    }
}

pub fn level_name(level: Level) -> &'static str {
    match level {
        Level::Safe => "safe",
        Level::Review => "review",
        Level::Info => "info",
    }
}

/// The heading of the suggestions of a rule.
pub fn rule_title(rule: RuleId) -> &'static str {
    match rule {
        RuleId::TempFiles => "temporary files",
        RuleId::BrowserCache => "browser cache",
        RuleId::Thumbnails => "thumbnails",
        RuleId::GraphicsCache => "graphics cache",
        RuleId::CrashReports => "crash reports",
        RuleId::AppCache => "app cache",
        RuleId::Installers => "downloaded installers",
        RuleId::OldDownloads => "old downloads",
        RuleId::PhoneBackup => "phone backups",
        RuleId::RecycleBin => "the Recycle Bin",
        RuleId::Regenerable => "files a project can build again",
        RuleId::PackageCache => "package cache",
        RuleId::StillFolders => "folders left unchanged",
        RuleId::LargeFiles => "large files left unchanged",
        RuleId::VirtualMemory => "virtual memory",
        RuleId::Hibernation => "hibernation file",
        RuleId::PreviousWindows => "previous version of Windows",
        RuleId::WindowsComponents => "Windows components",
        RuleId::WindowsUpdates => "downloaded Windows updates",
        RuleId::VirtualDisk => "virtual disks",
    }
}

pub fn rule_name(rule: RuleId) -> &'static str {
    match rule {
        RuleId::TempFiles => "temp_files",
        RuleId::BrowserCache => "browser_cache",
        RuleId::Thumbnails => "thumbnails",
        RuleId::GraphicsCache => "graphics_cache",
        RuleId::CrashReports => "crash_reports",
        RuleId::AppCache => "app_cache",
        RuleId::Installers => "installers",
        RuleId::OldDownloads => "old_downloads",
        RuleId::PhoneBackup => "phone_backup",
        RuleId::RecycleBin => "recycle_bin",
        RuleId::Regenerable => "regenerable",
        RuleId::PackageCache => "package_cache",
        RuleId::StillFolders => "still_folders",
        RuleId::LargeFiles => "large_files",
        RuleId::VirtualMemory => "virtual_memory",
        RuleId::Hibernation => "hibernation",
        RuleId::PreviousWindows => "previous_windows",
        RuleId::WindowsComponents => "windows_components",
        RuleId::WindowsUpdates => "windows_updates",
        RuleId::VirtualDisk => "virtual_disk",
    }
}

/// What `suggest` says about the run as a whole. Headings and whole lines, unlike the rest.
pub const NOTHING_SUGGESTED: &str = "Nothing to suggest here.";
pub const CLOUD_DRIVE: &str = "This is a cloud drive, where deleting also deletes from the \
                               cloud, so nothing is suggested.";
pub const REMOVE_FIRST: &str = "first remove these, which are suggested above:";
pub const THEN_ZIP: &str = "then zip these:";
pub const SAFE_HEADING: &str = "Safe to delete";
pub const REVIEW_HEADING: &str = "For you to judge";
pub const INFORMATION_HEADING: &str = "For your information";
pub const NOTHING_REMOVED: &str = "Nothing was removed.";
pub const TO_DELETE: &[&str] = &[
    "To delete what is proposed for deletion:",
    "  unhoard delete <path>",
];
/// The line of the command that zips, once there is one: only the commands that exist are named.
pub const TO_ZIP: &[&str] = &[];
pub const TO_FIND_COPIES: &[&str] = &[
    "To look for copies of the same content:",
    "  unhoard duplicates <drive or folder>",
];
pub const ONLY_A_FOLDER: &str = "Only this folder was looked at, not a whole volume: temporary \
                                 files, the Recycle Bin, caches and the like outside it are not \
                                 judged.";
pub const ASKING_GIT: &str = "Asking Git what it tracks";
pub const SUGGESTING_STOPPED: &str = "stopped";

pub fn not_seen(places: u64, elevated: bool) -> String {
    let places = counted(places, "place", "places");
    let hint = match elevated {
        true => "",
        false => "; run as administrator to see more",
    };
    format!("{places} could not be read, and nothing in them can be suggested{hint}.")
}

pub fn not_estimated(folders: usize) -> String {
    let folders = counted(folders as u64, "folder", "folders");
    format!("There was no time to estimate a zip of {folders}.")
}

pub fn checking_use(items: usize) -> String {
    let items = counted(items as u64, "item", "items");
    format!("Checking what is in use: {items}")
}

pub fn estimating(done: usize, of: usize) -> String {
    format!("Estimating zips: {done} of {of}")
}

/// Why this is proposed.
pub fn why(suggestion: &Suggestion, thresholds: &Thresholds, size: Sizes) -> String {
    let t = thresholds;
    let app = suggestion.evidence.app;
    let named = app.unwrap_or("an app");
    let safe = suggestion.level == Level::Safe;
    let text = match suggestion.rule {
        RuleId::TempFiles if suggestion.evidence.use_unchecked => format!(
            "temporary files unchanged for at least {}, could not check whether a program is \
             using them",
            days(t.temp_review_days)
        ),
        RuleId::TempFiles if safe => format!(
            "temporary files unchanged for more than {} and not in use",
            days(t.temp_safe_days)
        ),
        RuleId::TempFiles => format!(
            "temporary files unchanged for at least {} and not in use",
            days(t.temp_review_days)
        ),
        RuleId::BrowserCache => format!("the cache of {named}, which is closed"),
        RuleId::Thumbnails => "small pictures and icons that Windows keeps ready".to_owned(),
        RuleId::GraphicsCache => {
            "files that the graphics driver prepared to start faster".to_owned()
        }
        RuleId::CrashReports => format!(
            "reports of crashes unchanged for more than {}",
            days(t.report_days)
        ),
        RuleId::AppCache => format!("the cache of {named}, which is closed"),
        RuleId::Installers => format!(
            "installers in Downloads unchanged for more than {}",
            days(t.installer_days)
        ),
        RuleId::OldDownloads => format!(
            "downloads of {} or more, unchanged for at least {}",
            size(t.old_download_bytes),
            days(t.old_download_days)
        ),
        RuleId::PhoneBackup => "a backup of a phone or tablet kept on this PC".to_owned(),
        RuleId::RecycleBin => "what is in the Recycle Bin still takes space".to_owned(),
        RuleId::Regenerable if safe => format!(
            "folders that can be built again, not in Git, of a {} project unchanged for more \
             than {}, with its versions pinned or needing none",
            app.unwrap_or("known"),
            days(t.project_still_days)
        ),
        RuleId::Regenerable => format!(
            "folders that can be built again, not in Git, of a {} project that may be in use or \
             has no pinned versions",
            app.unwrap_or("known")
        ),
        RuleId::PackageCache => format!("files that {named} downloaded and can download again"),
        RuleId::StillFolders => format!(
            "a folder of {} or more, unchanged for more than {}, that a zip would shrink by at \
             least {}%",
            size(t.still_folder_bytes),
            days(t.still_folder_days),
            t.zip_saving_percent
        ),
        RuleId::LargeFiles => format!(
            "files of {} or more, unchanged for more than {}",
            size(t.large_file_bytes),
            days(t.large_file_days)
        ),
        RuleId::VirtualMemory => "what Windows uses as extra memory".to_owned(),
        RuleId::Hibernation => "Windows saves the memory here when the PC hibernates".to_owned(),
        RuleId::PreviousWindows => {
            "an earlier installation of Windows, kept in Windows.old".to_owned()
        }
        RuleId::WindowsComponents => {
            "Windows keeps its own parts and their updates here".to_owned()
        }
        RuleId::WindowsUpdates => "updates that Windows Update downloaded".to_owned(),
        RuleId::VirtualDisk => format!(
            "a virtual disk of {} or more{}",
            size(t.virtual_disk_bytes),
            app.map(|app| format!(", used by {app}"))
                .unwrap_or_default()
        ),
    };
    let dated = matches!(
        suggestion.rule,
        RuleId::Installers
            | RuleId::OldDownloads
            | RuleId::PhoneBackup
            | RuleId::Regenerable
            | RuleId::StillFolders
            | RuleId::LargeFiles
    );
    match suggestion.evidence.days_still.filter(|_| dated) {
        Some(still) => {
            let still = match still {
                0 => "less than a day".to_owned(),
                _ => counted(still, "day", "days"),
            };
            format!("{text}, last changed {still} ago")
        }
        None => text,
    }
}

/// What happens if one accepts, or for what is only explained, how to free its space.
pub fn what_happens(suggestion: &Suggestion) -> String {
    let named = suggestion.evidence.app.unwrap_or("the app");
    let after = match suggestion.rule {
        RuleId::TempFiles => "programs no longer find them there".to_owned(),
        RuleId::BrowserCache => {
            format!("{named} downloads pages again as needed, cookies, passwords and history stay")
        }
        RuleId::Thumbnails => "Windows makes them again as you open folders".to_owned(),
        RuleId::GraphicsCache => {
            "they are made again, and games may start more slowly the first time".to_owned()
        }
        RuleId::CrashReports => {
            "you cannot use them any more to find out why it crashed".to_owned()
        }
        RuleId::AppCache => format!("{named} makes or downloads it again as needed"),
        RuleId::Installers => "to install again you have to download them again".to_owned(),
        RuleId::OldDownloads => {
            "check that you do not need them, they may not be downloadable again".to_owned()
        }
        RuleId::PhoneBackup => "you can no longer restore the device from this backup".to_owned(),
        RuleId::RecycleBin => {
            "emptying it deletes all of it for good and cannot be undone".to_owned()
        }
        // The user's own data, such as a development database, is often among these.
        RuleId::Regenerable if suggestion.level != Level::Safe => {
            "look inside first for data of your own, then build or install again".to_owned()
        }
        RuleId::Regenerable => "build or install again before working on the project".to_owned(),
        RuleId::PackageCache => {
            format!("{named} downloads them again when needed, close it first or run it again")
        }
        RuleId::StillFolders => {
            "unzip it when you need it again, a zip does not keep permissions".to_owned()
        }
        RuleId::LargeFiles => "keep or remove each one, you decide".to_owned(),
        RuleId::VirtualMemory => {
            "do not delete by hand, change the size in the virtual memory settings of Windows"
                .to_owned()
        }
        RuleId::Hibernation => "`powercfg /h off`, run as administrator, removes it and turns \
                                off hibernation and fast startup"
            .to_owned(),
        RuleId::PreviousWindows => "remove it with Disk Cleanup, under Clean up system files: \
                                    all that is in Windows.old is deleted, old personal files \
                                    too, and you cannot go back to that version"
            .to_owned(),
        RuleId::WindowsComponents => "do not delete it, run `Dism /Online /Cleanup-Image \
                                      /StartComponentCleanup` as administrator"
            .to_owned(),
        RuleId::WindowsUpdates => {
            "remove them with Disk Cleanup, under Clean up system files".to_owned()
        }
        RuleId::VirtualDisk => match suggestion.evidence.app {
            Some("Docker") => "`docker system prune` removes stopped containers, unused \
                               networks, dangling images and build cache, and the file shrinks \
                               only once compacted; deleting the file deletes all of Docker's data"
                .to_owned(),
            Some(_) => "free space inside it and compact it, deleting the file deletes all that \
                        is in it"
                .to_owned(),
            None => "deleting it deletes all that is in it, do so only if you need none of it, \
                     from the program that uses it"
                .to_owned(),
        },
    };
    let text = match suggestion.action {
        Proposed::Delete => format!("goes to the Recycle Bin, free once you empty it; {after}"),
        Proposed::Zip => {
            let first = match suggestion.after.is_empty() {
                true => "",
                false => "remove the folders inside that can be built again first; then it is ",
            };
            format!(
                "{first}zipped and checked, the original goes to the Recycle Bin, free once you \
                 empty it; {after}"
            )
        }
        Proposed::EmptyRecycleBin | Proposed::Choose | Proposed::Explain => after,
    };
    match suggestion.synced {
        true => format!("{text}; it is synced, so it is removed from the cloud too"),
        false => text,
    }
}
