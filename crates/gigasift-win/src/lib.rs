// Empty elsewhere, so that the whole workspace still checks on macOS.
#![cfg(windows)]

// A caller could make the actions see what is not on the disk.
#[cfg(all(feature = "test-hooks", not(debug_assertions)))]
compile_error!(
    "the feature test-hooks is only for tests, and no release has it: to run the tests optimized, \
     set CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true"
);

pub mod act;
pub mod app_actions;
mod app_duplicates;
pub mod app_host;
mod app_shrink;
mod app_suggest;
pub mod display;
pub mod duplicates;
pub mod elevation;
pub mod facts;
pub mod fingerprints;
#[cfg(test)]
#[path = "../tests/support/junction.rs"]
mod junction;
mod local;
pub mod locate;
pub mod ntfs;
pub mod programs;
mod registry;
mod relative;
mod reparse;
#[cfg(test)]
#[path = "../tests/support/reparse.rs"]
mod reparse_point;
pub mod running;
pub mod scanner;
pub mod settings;
#[cfg(test)]
#[path = "../tests/support/setup.rs"]
mod setup;
pub mod shell;
pub mod store;
#[cfg(test)]
#[path = "../tests/support/view.rs"]
mod view;
pub mod volume;
pub mod walk;
