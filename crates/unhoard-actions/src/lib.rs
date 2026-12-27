//! Removes what the user chose to remove, and only that.
//!
//! [`Guard`] comes first: from the places the caller wants protected, it says of
//! every node of a scanned tree whether an action may take it away.

mod guard;

pub use guard::{Guard, Place, PlaceKind, Refusal, UnknownPlace, Verdict, Warning};
