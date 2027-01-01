//! What the tag of a reparse point says about an entry, the same for every way of scanning.

use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE,
};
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

/// Whether not all of the content is on this disk: what a scan flags as in the cloud, and what
/// whoever acts asks again. `tag` is zero where it is not at hand, which leaves the holes untold.
///
/// The tag of a cloud alone does not say it, as it stays on a file that has been downloaded. Where
/// the filter of the cloud does not run, nothing asks for a recall, and all that tells of what is
/// missing is that the file is marked as sparse. A file can be marked so and have no hole: it
/// counts too, which is the safe side.
pub(crate) fn is_away(attributes: u32, tag: u32) -> bool {
    let away = FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_OFFLINE;
    let holes = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        && attributes & FILE_ATTRIBUTE_SPARSE_FILE != 0
        && is_cloud(tag);
    attributes & away != 0 || holes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_away_by_its_attributes_is_what_the_archive_takes_for_it() {
        // The same as `gigasift-archive` is tested with: the two go by the same bits.
        // Archive, and synced but kept on the disk.
        for here in [0x20, 0x8_0020] {
            assert!(!is_away(here, 0), "{here:x}");
        }
        // Offline, and what asks for a recall.
        for away in [0x1000, 0x4_0020, 0x40_0020, 0x50_0420] {
            assert!(is_away(away, 0), "{away:x}");
        }
    }
}
