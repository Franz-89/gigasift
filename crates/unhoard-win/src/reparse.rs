//! What the tag of a reparse point says about an entry, the same for every way of scanning.

use windows_sys::Win32::System::SystemServices::{
    IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD_MASK, IO_REPARSE_TAG_DFS, IO_REPARSE_TAG_DFSR,
};

/// Set in the tags of reparse points that stand for another name, as links do.
const NAME_SURROGATE: u32 = 0x2000_0000;

/// Junctions, symbolic links and every other name surrogate, and the referrals of a
/// distributed file system, which lead to another server.
pub(crate) fn is_link(tag: u32) -> bool {
    tag & NAME_SURROGATE != 0 || matches!(tag, IO_REPARSE_TAG_DFS | IO_REPARSE_TAG_DFSR)
}

/// Placeholders of files kept in the cloud: each provider has its own variant of the tag.
pub(crate) fn is_cloud(tag: u32) -> bool {
    tag & !IO_REPARSE_TAG_CLOUD_MASK == IO_REPARSE_TAG_CLOUD
}
