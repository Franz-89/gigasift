//! Finds files and folders with the same content. It never deletes anything.

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "nothing reads the files yet, so only tests select them"
    )
)]
mod bits;
mod options;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "nothing reads the files yet, so only tests select them"
    )
)]
mod select;

pub use options::Options;
