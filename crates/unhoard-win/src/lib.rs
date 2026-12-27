// Empty elsewhere, so that the whole workspace still checks on macOS.
#![cfg(windows)]

pub mod ntfs;
pub mod volume;

// Declared ahead of the code that uses them; this keeps Cargo from reporting them as unused.
use unhoard_core as _;
use windows_sys as _;
