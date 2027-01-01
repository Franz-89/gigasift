//! What a scan has for an entry, as the actions read it from the disk.

use gigasift_actions::{Kind, State};
use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

pub fn scanned_state(tree: &Tree, node: NodeId) -> State {
    let flags = tree.flags(node);
    let names = tree.nodes_of(tree.file_id(node));
    State {
        file_id: tree.file_id(node),
        kind: if flags.contains(Flags::LINK) {
            Kind::Link
        } else if flags.contains(Flags::DIRECTORY) {
            Kind::Directory
        } else {
            Kind::File
        },
        // The tree has the size of a file on one of its names.
        logical: names.iter().map(|&name| tree.own(name).logical).sum(),
        modified: tree.own(node).modified,
        cloud: flags.contains(Flags::CLOUD),
    }
}
