//! Removes what the user chose to remove, and only that.
//!
//! [`Guard`] comes first: from the places the caller wants protected, it says of
//! every node of a scanned tree whether an action may take it away. [`Plan`]
//! turns a selection into the list the user reviews before anything happens.

mod guard;
mod plan;
#[cfg(test)]
mod testing;

pub use guard::{Guard, Place, PlaceKind, Refusal, UnknownPlace, Verdict, Warning};
pub use plan::{
    Action, Choice, Included, Item, ItemWarning, NoZip, Plan, Reason, Refused, Request, Shared,
};
