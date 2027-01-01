//! Builds trees from paths written with `/`.

// Each test binary uses its own part.
#![allow(dead_code)]

use std::collections::HashMap;

use gigasift_core::change::Change;
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};
use gigasift_rules::{Answer, Facts, Outcome, Place, PlaceKind, RuleId, Suggestion, Thresholds};

pub const NOW: i64 = 1_800_000_000;
pub const DAY: i64 = 86_400;
const ROOT_ID: u64 = 1;

/// Every folder on a path is made on first use, so old that only files set its age.
pub struct Fixture {
    builder: TreeBuilder,
    entries: HashMap<String, (NodeId, u64)>,
    nodes: u32,
    next_id: u64,
}

impl Fixture {
    pub fn new() -> Self {
        Self {
            builder: TreeBuilder::new(ROOT_ID, b"C:"),
            entries: HashMap::new(),
            nodes: 1,
            next_id: ROOT_ID + 1,
        }
    }

    /// Hidden and system, as the root of a Windows volume is.
    pub fn hidden_root(&mut self) -> &mut Self {
        self.builder.add(&Record {
            file_id: ROOT_ID,
            links: &[],
            logical: 0,
            allocated: 0,
            modified: NOW - 1000 * DAY,
            flags: Flags::DIRECTORY | Flags::HIDDEN | Flags::SYSTEM,
        });
        self
    }

    /// A file of `bytes`, last modified `age` days ago.
    pub fn file(&mut self, path: &str, bytes: u64, age: i64) -> &mut Self {
        self.entry(path, Flags::default(), bytes, NOW - age * DAY)
    }

    pub fn dir(&mut self, path: &str) -> &mut Self {
        self.entry(path, Flags::DIRECTORY, 0, NOW - 1000 * DAY)
    }

    pub fn entry(&mut self, path: &str, flags: Flags, bytes: u64, modified: i64) -> &mut Self {
        let id = self.next_id;
        self.next_id += 1;
        self.add(path, id, flags, bytes, modified);
        self
    }

    /// Another name of the file at `existing`.
    pub fn hard_link(&mut self, existing: &str, path: &str, bytes: u64) -> &mut Self {
        let id = self.entries[existing].1;
        self.add(path, id, Flags::default(), bytes, NOW - 100 * DAY);
        self
    }

    fn add(&mut self, path: &str, id: u64, flags: Flags, bytes: u64, modified: i64) {
        let (parent, name) = match path.rsplit_once('/') {
            Some((parent, name)) => {
                if !self.entries.contains_key(parent) {
                    self.dir(parent);
                }
                (self.entries[parent].1, name)
            }
            None => (ROOT_ID, path),
        };
        self.builder.add(&Record {
            file_id: id,
            links: &[Link {
                parent_id: parent,
                name: name.as_bytes(),
            }],
            logical: bytes,
            allocated: bytes,
            modified,
            flags,
        });
        self.entries
            .insert(path.to_owned(), (NodeId(self.nodes), id));
        self.nodes += 1;
    }

    pub fn build(&mut self) -> Scene {
        let builder = std::mem::replace(&mut self.builder, TreeBuilder::new(ROOT_ID, b"C:"));
        Scene {
            tree: builder.finish(),
            entries: std::mem::take(&mut self.entries),
            places: Vec::new(),
            running: Some(Vec::new()),
            ignored: Vec::new(),
            kept: Vec::new(),
            answers: Vec::new(),
            unreadable: Vec::new(),
            cloud_drive: false,
            whole_volume: true,
        }
    }
}

pub struct Scene {
    pub tree: Tree,
    entries: HashMap<String, (NodeId, u64)>,
    pub places: Vec<Place>,
    pub running: Option<Vec<&'static str>>,
    pub ignored: Vec<NodeId>,
    pub kept: Vec<NodeId>,
    pub answers: Vec<Answer>,
    pub unreadable: Vec<NodeId>,
    pub cloud_drive: bool,
    pub whole_volume: bool,
}

impl Scene {
    pub fn node(&self, path: &str) -> NodeId {
        self.entries[path].0
    }

    pub fn file_id(&self, path: &str) -> u64 {
        self.entries[path].1
    }

    /// Changes the tree as the disk did and finds the paths again.
    pub fn apply(&mut self, changes: &[Change]) {
        self.tree.apply(changes);
        self.entries.clear();
        let mut stack = vec![(self.tree.root(), String::new())];
        while let Some((folder, path)) = stack.pop() {
            for child in self.tree.children(folder) {
                let name = String::from_utf8_lossy(self.tree.name(child));
                let below = match path.as_str() {
                    "" => name.into_owned(),
                    _ => format!("{path}/{name}"),
                };
                self.entries
                    .insert(below.clone(), (child, self.tree.file_id(child)));
                stack.push((child, below));
            }
        }
    }

    pub fn place(&mut self, path: &str, kind: PlaceKind) -> &mut Self {
        let node = self.node(path);
        self.places.push(Place { node, kind });
        self
    }

    pub fn unused(&mut self, path: &str) -> &mut Self {
        let node = self.node(path);
        self.answers.push(Answer::InUse(node, false));
        self
    }

    pub fn suggest(&self) -> Outcome {
        gigasift_rules::suggest(
            &self.tree,
            &Facts {
                now: NOW,
                thresholds: Thresholds::default(),
                cloud_drive: self.cloud_drive,
                whole_volume: self.whole_volume,
                places: &self.places,
                running: self.running.as_deref(),
                ignored: &self.ignored,
                kept: &self.kept,
                answers: &self.answers,
                unreadable: &self.unreadable,
            },
        )
    }

    /// Paths of the nodes of every suggestion of a rule, sorted.
    pub fn proposed(&self, rule: RuleId) -> Vec<String> {
        let outcome = self.suggest();
        let mut paths: Vec<String> = outcome
            .suggestions
            .iter()
            .filter(|s| s.rule == rule)
            .flat_map(|s| self.paths(s))
            .collect();
        paths.sort();
        paths
    }

    pub fn paths(&self, suggestion: &Suggestion) -> Vec<String> {
        suggestion
            .nodes
            .iter()
            .map(|&n| {
                let parts = self.tree.path(n);
                String::from_utf8_lossy(&parts[1..].join(&b'/')).into_owned()
            })
            .collect()
    }
}
