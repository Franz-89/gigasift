//! What the worker knows of the programs, to tell them in what was scanned.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use gigasift_core::tree::{NodeId, Tree};

use super::{ListedProgram, LittleUse, ProgramId, little_used};
use crate::settings::nodes_at;

/// Those with a folder, as last listed.
#[derive(Debug, Default)]
pub(crate) struct Known(Vec<KnownProgram>);

#[derive(Debug)]
struct KnownProgram {
    folder: String,
    id: ProgramId,
    bytes: u64,
    little: bool,
}

/// The programs in one tree.
#[derive(Debug, Default)]
pub(crate) struct InTree {
    pub folders: HashMap<NodeId, ProgramId>,
    pub little: LittleUsed,
    pub little_folders: HashSet<NodeId>,
}

/// Those that take much and were not used for long.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct LittleUsed {
    pub count: u32,
    pub bytes: u64,
}

impl Known {
    pub fn new(programs: &[ListedProgram], from: LittleUse) -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |now| now.as_secs() as i64);
        let known = programs.iter().filter_map(|listed| {
            Some(KnownProgram {
                folder: listed.program.folder.clone()?,
                id: listed.program.id.clone(),
                bytes: listed.space.bytes().unwrap_or(0),
                little: little_used(&listed.program, listed.space, from, now),
            })
        });
        Self(known.collect())
    }

    /// A folder of two programs is of neither.
    pub fn find(&self, tree: &Tree) -> InTree {
        let mut found = InTree::default();
        let mut shared = Vec::new();
        for program in &self.0 {
            let nodes = nodes_at(tree, &program.folder);
            let &[node] = &nodes[..] else {
                continue;
            };
            if node == tree.root() {
                continue;
            }
            if found.folders.insert(node, program.id.clone()).is_some() {
                shared.push(node);
            }
            if program.little {
                found.little_folders.insert(node);
                found.little.count += 1;
                found.little.bytes = found.little.bytes.saturating_add(program.bytes);
            }
        }
        for node in shared {
            found.folders.remove(&node);
        }
        found
    }
}
