// Empty elsewhere, so that the whole workspace still checks on macOS.
#![cfg(windows)]

pub mod act;
#[cfg(test)]
#[path = "../tests/support/junction.rs"]
mod junction;
mod local;
pub mod ntfs;
mod relative;
mod reparse;
pub mod scanner;
pub mod store;
pub mod volume;
pub mod walk;
