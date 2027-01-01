//! What the crates answer, in words for a person.

use gigasift_actions::{Failure, NoBin, NoZip, PlaceKind, Reason, Refusal, Skip, Status, Stop};
use gigasift_win::volume::DriveKind;

pub(super) fn no_bin(why: NoBin) -> &'static str {
    match why {
        NoBin::Disabled => "the Recycle Bin is turned off for this drive",
        NoBin::TooLarge => "it is too large for the Recycle Bin",
        NoBin::Full => "the Recycle Bin has no room left for it",
        NoBin::PathTooLong => "its path is too long for the Recycle Bin",
        NoBin::Unsupported => "this drive has no Recycle Bin",
        NoBin::CloudOnly => "its content is only in the cloud",
        NoBin::Unknown => "it cannot be told that the Recycle Bin would keep it",
    }
}

pub(super) fn failure(why: &Failure) -> &str {
    match why {
        Failure::Missing => "it is missing",
        Failure::InUse => "another program uses it",
        Failure::Denied => "access is denied",
        Failure::Other(why) => why,
    }
}

fn skipped(why: &Skip) -> String {
    let text = match why {
        Skip::Missing => "it is not there any more",
        Skip::Replaced => "something else is in its place",
        Skip::Changed => "it was written to since the scan",
        Skip::Unexpected => "the folder holds something that the scan did not see",
        Skip::ContentChanged => "something in the folder is not as the scan saw it",
        Skip::Ambiguous => "two entries have one path and cannot be told apart",
        Skip::Unreadable(why) => return format!("it cannot be listed: {}", failure(why)),
        Skip::NotCleared => "what had to go first did not",
        Skip::Refused(why) => return why.to_string(),
        Skip::NoBin(why) => no_bin(*why),
        Skip::Cancelled => "cancelled",
        Skip::NoReceipt => "it cannot be found in the Recycle Bin again",
    };
    text.to_owned()
}

pub(super) fn told(status: &Status) -> String {
    match status {
        Status::InBin => "moved to the Recycle Bin".to_owned(),
        Status::Deleted => "deleted for good".to_owned(),
        Status::Partial { left } => format!("deleted only in part, {left} entries are left"),
        Status::SetAside(why) => format!("left where it is: {}", no_bin(*why)),
        Status::Skipped(why) => format!("left alone: {}", skipped(why)),
        Status::Failed(why) => format!("failed: {}", failure(why)),
        Status::NotReached => "not reached".to_owned(),
    }
}

pub(super) fn why_stopped(stop: &Stop) -> String {
    match stop {
        Stop::Cancelled => "It was cancelled.".to_owned(),
        Stop::Ledger { error, unrecorded } => {
            let last = match unrecorded {
                true => " The last item acted on is not written down.",
                false => "",
            };
            format!("It stopped, as the log cannot be written: {error}.{last}")
        }
    }
}

fn place(kind: PlaceKind) -> &'static str {
    match kind {
        PlaceKind::Locked => "a locked folder",
        PlaceKind::RootOnly => "a folder of which only the content may go",
        PlaceKind::Program => "an installed program",
        PlaceKind::OtherProfile => "the profile of another user",
        PlaceKind::OwnData => "the data of Gigasift",
        PlaceKind::Synced => "a synced folder",
        PlaceKind::FreeInside => "a folder of which only the content may go",
        PlaceKind::Free => "a free folder",
    }
}

pub(super) fn refused(why: Reason) -> String {
    let why = match why {
        Reason::Guard(Refusal::NotInTree) => "it is not in the scan",
        Reason::Guard(Refusal::Root) => "it is the whole folder that was scanned",
        Reason::Guard(Refusal::Unplaced) => "it has no position on the disk",
        Reason::Guard(Refusal::Protected(found)) => {
            return format!("it is or lies in {}", place(found.kind));
        }
        Reason::Guard(Refusal::Holds(found)) => return format!("it holds {}", place(found.kind)),
        Reason::Guard(Refusal::ListedTwice) => "the scan lists it twice",
        Reason::Conflict => "two different actions were asked for it",
        Reason::CannotZip(NoZip::NotAFolder) => "only a folder can be zipped",
        Reason::CannotZip(NoZip::Link) => "a zip would not keep a link",
        Reason::CannotZip(NoZip::SeveralNames) => "a zip would not keep a file with several names",
        Reason::CannotZip(NoZip::Cloud) => "some of it is only in the cloud",
    };
    why.to_owned()
}

pub(super) fn drive_kind(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::Fixed => "a fixed drive",
        DriveKind::Removable => "a removable drive",
        DriveKind::Network => "a network drive",
        DriveKind::Other => "a drive of another kind",
    }
}
