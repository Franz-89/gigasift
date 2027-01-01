//! What a scanner reports about one file or directory, independent of the system.

use std::ops::BitOr;

/// One name of a file: the directory that holds it and the name in that directory.
#[derive(Clone, Copy, Debug)]
pub struct Link<'a> {
    pub parent_id: u64,
    /// Bytes as the system gives them: WTF-8 on Windows, UTF-8 on macOS.
    pub name: &'a [u8],
}

#[derive(Clone, Copy, Debug)]
pub struct Record<'a> {
    pub file_id: u64,
    pub links: &'a [Link<'a>],
    pub logical: u64,
    pub allocated: u64,
    /// Unix seconds.
    pub modified: i64,
    pub flags: Flags,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Flags(pub u16);

impl Flags {
    pub const DIRECTORY: Self = Self(1 << 0);
    /// Symbolic link or junction. It is never followed.
    pub const LINK: Self = Self(1 << 1);
    /// The content, or some of it, is not on this disk: it is in the cloud or in other storage.
    /// A file that a cloud keeps in step and that is wholly here does not have it, unless it is
    /// marked as sparse: it has it then with or without holes, as nothing that is asked tells
    /// them apart everywhere. An index scan sets it on every folder synced with a cloud, as it
    /// cannot tell what such a folder lacks.
    pub const CLOUD: Self = Self(1 << 2);
    pub const COMPRESSED: Self = Self(1 << 3);
    pub const SYSTEM: Self = Self(1 << 4);
    pub const HIDDEN: Self = Self(1 << 5);
    /// A further name of a file already counted. Set by the tree.
    pub const EXTRA_NAME: Self = Self(1 << 6);
    /// A node that does not exist on the disk. Set by the tree.
    pub const SYNTHETIC: Self = Self(1 << 7);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Flags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}
