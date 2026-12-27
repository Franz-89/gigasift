//! Removes what the user chose to remove, and only that.
//!
//! [`Guard`] comes first: from the places the caller wants protected, it says of
//! every node of a scanned tree whether an action may take it away. [`Plan`]
//! turns a selection into the list the user reviews before anything happens.
//! [`run`] carries it out through a [`Platform`], checking each item on the disk
//! right before moving it, and writing it all down in a [`Ledger`].

mod contents;
mod guard;
mod plan;
mod platform;
mod run;
#[cfg(test)]
mod testing;

pub use guard::{Guard, Place, PlaceKind, Refusal, UnknownPlace, Verdict, Warning};
pub use plan::{
    Action, Choice, Included, Item, ItemWarning, NoZip, Plan, Reason, Refused, Request, Shared,
};
pub use platform::{Entry, Failure, Kind, NoBin, Platform, RecycleError, Size, State};
pub use run::{
    Before, Done, Ending, InBin, Intent, Ledger, Outcome, Prepared, SetAside, Skip, Status, Stop,
    Ticket, run,
};
