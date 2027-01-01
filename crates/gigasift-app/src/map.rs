//! A folder as a map, on which everything is as large as the space it takes up.

mod kind;
mod layout;
#[cfg(test)]
mod tests;

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

pub use kind::FileKind;
pub use layout::{Area, LABEL};

use crate::display::display_name;
use crate::host::Host;
use crate::rows::{Row, RowKey, format_row};
use crate::selection::{CheckState, Selection};
use crate::text::{Locale, format_size};
use kind::{is_of_system, kind_of};
use layout::{Placed, What, place};

/// What the window asks of the map.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MapCommand {
    /// Shows the folder of the current item on a map of this size.
    Show { width: f32, height: f32 },
    /// Goes back to the rows, where the current item comes into view.
    Hide,
    /// Makes this item current, and its row one of those that are open.
    Current(RowKey),
    /// Shows this folder.
    Enter(RowKey),
    /// Shows the folder so many levels above, with the one it comes from as the current item.
    Up(u32),
}

// Sizes and places are never NaN.
impl Eq for MapCommand {}
impl Eq for Area {}
impl Eq for MapPage {}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TileKind {
    Folder,
    File(FileKind),
    /// So many items, too small to be drawn.
    Others(u64),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tile {
    /// Absent for what was put together.
    pub key: Option<RowKey>,
    pub kind: TileKind,
    /// The place in the list of the folder that holds it, if that is not the one of the map.
    pub inside: Option<usize>,
    pub area: Area,
    /// Whether what it holds is drawn in it, below its name.
    pub shows_inside: bool,
    /// Empty for what was put together.
    pub name: String,
    pub allocated: String,
    pub check: CheckState,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MapPage {
    pub generation: u64,
    /// The names of the folders down to the one shown, from the root.
    pub path: Vec<String>,
    pub width: f32,
    pub height: f32,
    /// Each folder comes before what it holds.
    pub tiles: Vec<Tile>,
    /// The current item, also if it has no tile of its own.
    pub current: Option<(Row, TileKind)>,
}

impl MapPage {
    pub(crate) fn suspend_checks(&mut self) {
        for tile in &mut self.tiles {
            tile.check = CheckState::Unavailable;
        }
        if let Some((row, _)) = &mut self.current {
            row.check = CheckState::Unavailable;
        }
    }

    /// The tile under a point: what a folder holds comes before the folder.
    pub fn tile_at(&self, x: f32, y: f32) -> Option<usize> {
        self.tiles.iter().rposition(|tile| tile.area.contains(x, y))
    }

    /// The folder to enter from a tile: itself, or else the one that is drawn around it.
    pub fn folder_at(&self, index: usize) -> Option<RowKey> {
        let tile = &self.tiles[index];
        if tile.kind == TileKind::Folder {
            tile.key
        } else {
            self.tiles[tile.inside?].key
        }
    }

    pub fn current_tile(&self) -> Option<usize> {
        let (row, _) = self.current.as_ref()?;
        self.tiles.iter().position(|tile| tile.key == Some(row.key))
    }

    /// The tile next to the current one in a direction, among those of the same folder. At the
    /// end of it, the one next to the folder.
    pub fn next(&self, towards: Towards) -> Option<usize> {
        let Some(mut from) = self.current_tile() else {
            return self.tiles.iter().position(|tile| tile.key.is_some());
        };
        loop {
            let tile = &self.tiles[from];
            let next = self.tiles.iter().enumerate().filter(|(index, other)| {
                *index != from && other.inside == tile.inside && other.key.is_some()
            });
            let next = next.filter_map(|(index, other)| {
                let (ahead, aside) = towards.distance(&tile.area, &other.area)?;
                Some((ahead, aside, index))
            });
            let next = next.min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
            match next {
                Some((_, _, index)) => return Some(index),
                None => from = tile.inside?,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Towards {
    Left,
    Right,
    Up,
    Down,
}

impl Towards {
    /// How far `to` is ahead and aside of `from`. `None` if it is not ahead at all, or nowhere
    /// level with it.
    fn distance(self, from: &Area, to: &Area) -> Option<(f32, f32)> {
        // Neighbours share a side, up to rounding.
        const SLACK: f32 = 0.5;
        let sideways = |a: (f32, f32), b: (f32, f32)| {
            let shared = a.1.min(b.1) - a.0.max(b.0);
            (shared > SLACK).then(|| (b.0 - a.0).abs())
        };
        let (rows, columns) = (
            sideways((from.top, from.bottom), (to.top, to.bottom)),
            sideways((from.left, from.right), (to.left, to.right)),
        );
        let (ahead, aside) = match self {
            Self::Left => (from.left - to.right, rows),
            Self::Right => (to.left - from.right, rows),
            Self::Up => (from.top - to.bottom, columns),
            Self::Down => (to.top - from.bottom, columns),
        };
        (ahead > -SLACK).then_some((ahead.max(0.0), aside?))
    }
}

/// The map in the worker, for as long as it is shown.
pub(crate) struct Map {
    width: f32,
    height: f32,
    folder: NodeId,
    /// How many levels below the folder the current item is.
    depth: u32,
    placed: Option<Vec<Placed>>,
}

impl Map {
    pub fn new(tree: &Tree, current: Option<NodeId>, width: f32, height: f32) -> Self {
        let parent = current.and_then(|node| tree.parent(node));
        Self {
            width,
            height,
            folder: parent.unwrap_or(tree.root()),
            depth: 1,
            placed: None,
        }
    }

    pub fn resize(&mut self, width: f32, height: f32) {
        if (self.width, self.height) != (width, height) {
            (self.width, self.height) = (width, height);
            self.placed = None;
        }
    }

    /// Goes to this folder. Gives what is then current: the largest item in it, or none if it
    /// holds nothing, and then the map stays as it is.
    pub fn enter(&mut self, tree: &Tree, folder: NodeId) -> Option<NodeId> {
        let first = tree.children(folder).max_by(|&a, &b| {
            let size = |node| tree.totals(node).allocated;
            size(a)
                .cmp(&size(b))
                .then_with(|| tree.name(b).cmp(tree.name(a)))
        })?;
        self.show(folder);
        Some(first)
    }

    /// Gives the folder it comes from, which is then current. `None` at the root.
    pub fn up(&mut self, tree: &Tree, levels: u32) -> Option<NodeId> {
        let mut from = None;
        let mut folder = self.folder;
        for _ in 0..levels {
            let Some(parent) = tree.parent(folder) else {
                break;
            };
            from = Some(folder);
            folder = parent;
        }
        if from.is_some() {
            self.show(folder);
        }
        from
    }

    fn show(&mut self, folder: NodeId) {
        self.folder = folder;
        self.depth = 1;
        self.placed = None;
    }

    /// Keeps the current item on the map, which goes elsewhere only if it has to.
    pub fn follow(&mut self, tree: &Tree, current: NodeId) {
        let above = std::iter::successors(tree.parent(current), |&node| tree.parent(node));
        match above.take(2).position(|node| node == self.folder) {
            Some(between) => self.depth = between as u32 + 1,
            None => self.show(tree.parent(current).unwrap_or(tree.root())),
        }
    }

    /// The tree is another one, where the current item was found again or was not.
    pub fn renew(&mut self, tree: &Tree, current: Option<NodeId>) {
        let depth = self.depth;
        let mut folder = current.unwrap_or(tree.root());
        for _ in 0..depth {
            folder = tree.parent(folder).unwrap_or(tree.root());
        }
        self.show(folder);
        self.depth = depth;
    }

    pub fn page(
        &mut self,
        tree: &Tree,
        generation: u64,
        current: Option<NodeId>,
        selection: Option<&Selection>,
        host: &dyn Host,
        locale: Locale,
    ) -> MapPage {
        let (width, height, folder) = (self.width, self.height, self.folder);
        let placed = self
            .placed
            .get_or_insert_with(|| place(tree, folder, width, height));
        let check = |node| {
            selection.map_or(CheckState::Unavailable, |selection| {
                selection.check_node(tree, node, locale)
            })
        };
        // Of the folder of the map, and then of each one in it.
        let in_system = is_of_system(tree, folder);
        let kind = |node, in_system| {
            if tree.flags(node).contains(Flags::DIRECTORY) {
                TileKind::Folder
            } else {
                TileKind::File(kind_of(tree, node, in_system))
            }
        };
        let mut systems = Vec::with_capacity(placed.len());
        let tiles = placed
            .iter()
            .map(|placed| {
                let system = placed.inside.map_or(in_system, |index| systems[index]);
                let (key, kind, name, check) = match placed.what {
                    What::Node(node) => {
                        systems.push(system || is_of_system(tree, node));
                        (
                            Some(RowKey::new(generation, node.0)),
                            kind(node, system),
                            display_name(tree.name(node)),
                            check(node),
                        )
                    }
                    What::Others(count) => {
                        systems.push(system);
                        let kind = TileKind::Others(count);
                        (None, kind, String::new(), CheckState::Unavailable)
                    }
                };
                Tile {
                    key,
                    kind,
                    inside: placed.inside,
                    area: placed.area,
                    shows_inside: placed.shows_inside,
                    name,
                    allocated: format_size(locale, placed.bytes),
                    check,
                }
            })
            .collect();
        let current = current.map(|node| {
            let key = RowKey::new(generation, node.0);
            let mut row = format_row(tree, key, 0, false, None, host, locale);
            row.check = check(node);
            let parent = tree.parent(node).unwrap_or(tree.root());
            (row, kind(node, is_of_system(tree, parent)))
        });
        MapPage {
            generation,
            path: tree.path(folder).into_iter().map(display_name).collect(),
            width,
            height,
            tiles,
            current,
        }
    }
}
