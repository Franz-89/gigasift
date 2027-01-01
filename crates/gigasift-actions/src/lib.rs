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
//!
//! A [`Journal`] is the ledger to use: a file that [`read_journal`] shows afterwards,
//! with what was in progress if the operation was interrupted.
//!
//! # Example
//!
//! Three things are chosen: one is protected, one the Bin does not take and one
//! goes to it. The disk here is a stand-in: a real [`Platform`] asks the system.
//!
//! ```
//! # use std::ops::ControlFlow;
//! # use gigasift_actions::{Deletion, Entry, Failure, Kind, NoBin, Platform, RecycleError, Size, State};
//! use gigasift_actions::{Choice, Guard, Journal, Place, PlaceKind, Plan, Prepared, Request, Status, run};
//! use gigasift_core::record::{Flags, Link, Record};
//! use gigasift_core::scan::Progress;
//! use gigasift_core::tree::TreeBuilder;
//!
//! # struct Stand;
//! # impl Platform for Stand {
//! #     type Held = Vec<u8>;
//! #     type Receipt = ();
//! #     fn lasting_id(&self, _: u64) -> bool { true }
//! #     fn open(&self, path: &[&[u8]]) -> Result<Vec<u8>, Failure> { Ok(path[path.len() - 1].to_vec()) }
//! #     fn state(&self, name: &Vec<u8>) -> Result<State, Failure> {
//! #         let (file_id, logical) = if name == b"old.iso" { (2, 700) } else { (3, 9000) };
//! #         Ok(State { file_id, kind: Kind::File, logical, modified: 0, cloud: false })
//! #     }
//! #     fn contents(&self, _: &Vec<u8>, _: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>) -> Result<(), Failure> { Ok(()) }
//! #     fn bin_accepts(&self, _: &Vec<u8>, size: &Size) -> Result<(), NoBin> {
//! #         if size.logical > 1000 { Err(NoBin::TooLarge) } else { Ok(()) }
//! #     }
//! #     fn recycle(&self, _: Vec<u8>) -> Result<Option<()>, RecycleError> { Ok(Some(())) }
//! #     fn open_recycled(&self, (): &()) -> Result<Vec<u8>, Failure> { Err(Failure::Missing) }
//! #     fn delete(&self, _: Vec<u8>, _: &mut dyn FnMut(&Entry<'_>) -> bool) -> Result<Deletion, Failure> { Ok(Deletion::Whole) }
//! # }
//! # let disk = Stand;
//! // A scan gives the tree; here it is made by hand, the root with id 1.
//! let mut scan = TreeBuilder::new(1, b"D:");
//! for (file_id, name, logical) in [(2, "old.iso", 700), (3, "film.mkv", 9000), (4, "system", 0)] {
//!     let flags = if logical == 0 { Flags::DIRECTORY } else { Flags::default() };
//!     let links = [Link { parent_id: 1, name: name.as_bytes() }];
//!     scan.add(&Record { file_id, links: &links, logical, allocated: logical, modified: 0, flags });
//! }
//! let tree = scan.finish();
//! let chosen: Vec<_> = tree.children(tree.root()).collect();
//! let system = *chosen.iter().find(|&&node| tree.name(node) == b"system").unwrap();
//!
//! let guard = Guard::new(&tree, &[Place { node: system, kind: PlaceKind::Locked }])?;
//! let requests: Vec<_> = chosen.iter().map(|&node| Request { node, choice: Choice::Recycle }).collect();
//! let plan = Plan::new(&guard, &requests);
//! assert_eq!((plan.items().len(), plan.refused().len()), (2, 1));
//!
//! # let folder = tempfile::tempdir()?;
//! # let log = folder.path().join("operations.log");
//! // `log` is where the application keeps its data.
//! let mut journal = Journal::open(&log, 1 << 20)?;
//! let outcome = run(&plan, &disk, &mut |_| Ok(Prepared::default()), &mut journal, &Progress::default());
//! if let Err(error) = journal.finish() {
//!     println!("the end of the log may be lost if the power fails now: {error}");
//! }
//!
//! for (item, done) in plan.items().iter().zip(&outcome.results) {
//!     let name = String::from_utf8_lossy(tree.name(item.node));
//!     match &done.status {
//!         Status::InBin => println!("{name}: in the Bin"),
//!         Status::SetAside(why) => println!("{name}: still there, {why:?}"),
//!         other => println!("{name}: {other:?}"),
//!     }
//! }
//! assert_eq!((outcome.bin.items().len(), outcome.set_aside.len()), (1, 1));
//! assert_eq!(gigasift_actions::read_journal(&log)?.operations.len(), 2);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! What the Bin did not take, and what is now in it, can then be deleted for
//! good, only once the user says so with an [`Irrevocable`].
//! `outcome.set_aside` goes through [`review_set_aside`] for a new list to
//! show, then [`delete_for_good`]. `outcome.bin` goes to [`free_now`], which
//! frees what this operation moved and nothing else in the Bin. The same journal
//! writes all of it down.

mod contents;
mod forgood;
mod guard;
mod journal;
mod plan;
mod platform;
mod run;
mod shrink;
#[cfg(test)]
mod testing;

pub use forgood::{
    Check, FinalPlan, Freed, Freeing, Irrevocable, Loss, Lost, delete_for_good, free_now,
    review_set_aside,
};
pub use guard::{Guard, Place, PlaceKind, Refusal, UnknownPlace, Verdict, Warning};
pub use journal::{History, Journal, Logged, read_journal};
pub use plan::{
    Action, Choice, Included, Item, ItemWarning, NoZip, Plan, Reason, Refused, Request, Shared,
};
pub use platform::{Deletion, Entry, Failure, Kind, NoBin, Platform, RecycleError, Size, State};
pub use run::{
    Before, Binned, Done, Ending, InBin, Intent, Ledger, Outcome, Prepared, SetAside, Skip, Status,
    Stop, Ticket, removal_changes, run,
};
pub use shrink::{
    InPlace, InPlaceItem, InPlaceOutcome, InPlacePlan, InPlaceStop, Left, LeftFiles, Pressed,
    ROOM_TO_LEAVE, Resized, Unfit, Way, run_in_place,
};
