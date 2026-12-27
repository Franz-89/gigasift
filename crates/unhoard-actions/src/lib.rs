//! Removes what the user chose to remove, and only that.
//!
//! [`Guard`] comes first: from the places the caller wants protected, it says of
//! every node of a scanned tree whether an action may take it away. [`Plan`]
//! turns a selection into the list the user reviews before anything happens.
//! [`run`] carries it out through a [`Platform`], checking each item on the disk
//! right before moving it, and writing it all down in a [`Ledger`].
//!
//! Nothing is deleted for good unless the user confirms it, with an
//! [`Irrevocable`], and only in two cases: what [`run`] set aside because the Bin
//! does not take it, reviewed again with [`review_set_aside`] and removed with
//! [`delete_for_good`]; and what an operation has just put in the Bin, with
//! [`free_now`].

mod contents;
mod forgood;
mod guard;
mod plan;
mod platform;
mod run;
#[cfg(test)]
mod testing;

pub use forgood::{
    Check, FinalPlan, Freed, Freeing, Irrevocable, Loss, Lost, delete_for_good, free_now,
    review_set_aside,
};
pub use guard::{Guard, Place, PlaceKind, Refusal, UnknownPlace, Verdict, Warning};
pub use plan::{
    Action, Choice, Included, Item, ItemWarning, NoZip, Plan, Reason, Refused, Request, Shared,
};
pub use platform::{Deletion, Entry, Failure, Kind, NoBin, Platform, RecycleError, Size, State};
pub use run::{
    Before, Binned, Done, Ending, InBin, Intent, Ledger, Outcome, Prepared, SetAside, Skip, Status,
    Stop, Ticket, run,
};
