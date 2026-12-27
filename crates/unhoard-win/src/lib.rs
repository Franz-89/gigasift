// Empty elsewhere, so that the whole workspace still checks on macOS.
#![cfg(windows)]

pub mod ntfs;
mod reparse;
pub mod scanner;
pub mod volume;
pub mod walk;
