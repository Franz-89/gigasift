//! Small trees and repeatable random numbers for the tests.

use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::tree::{NodeId, Tree, TreeBuilder};

pub const ROOT: NodeId = NodeId(0);
/// File ids are the node index plus this, so that a parent is easy to name.
pub const FIRST_ID: u64 = 100;

pub struct Disk {
    pub builder: TreeBuilder,
    pub nodes: u32,
}

impl Disk {
    pub fn new() -> Self {
        Self {
            builder: TreeBuilder::new(FIRST_ID, b"root"),
            nodes: 1,
        }
    }

    pub fn add(&mut self, parent_id: u64, flags: Flags) -> NodeId {
        self.add_as(FIRST_ID + u64::from(self.nodes), parent_id, flags)
    }

    pub fn add_as(&mut self, file_id: u64, parent_id: u64, flags: Flags) -> NodeId {
        self.add_sized(file_id, parent_id, flags, 1, 1)
    }

    pub fn add_sized(
        &mut self,
        file_id: u64,
        parent_id: u64,
        flags: Flags,
        logical: u64,
        allocated: u64,
    ) -> NodeId {
        let node = NodeId(self.nodes);
        self.nodes += 1;
        let name = node.0.to_string();
        self.builder.add(&Record {
            file_id,
            links: &[Link {
                parent_id,
                name: name.as_bytes(),
            }],
            logical,
            allocated,
            modified: 0,
            flags,
        });
        node
    }

    pub fn dir(&mut self, parent: NodeId) -> NodeId {
        self.add(FIRST_ID + u64::from(parent.0), Flags::DIRECTORY)
    }

    /// The same folder listed again, as when it moves during the scan.
    pub fn twin(&mut self, of: NodeId, parent: NodeId) -> NodeId {
        let file_id = FIRST_ID + u64::from(of.0);
        let parent_id = FIRST_ID + u64::from(parent.0);
        self.add_as(file_id, parent_id, Flags::DIRECTORY)
    }

    pub fn file(&mut self, parent: NodeId) -> NodeId {
        self.add(FIRST_ID + u64::from(parent.0), Flags::default())
    }

    /// A file whose folder the scan never saw.
    pub fn lost_file(&mut self) -> NodeId {
        self.add(1, Flags::default())
    }

    pub fn finish(self) -> Tree {
        self.builder.finish()
    }
}

/// Small deterministic generator, so that a failure can be repeated.
pub struct Dice(pub u64);

impl Dice {
    pub fn below(&mut self, limit: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        ((self.0 >> 32) % u64::from(limit)) as u32
    }
}
