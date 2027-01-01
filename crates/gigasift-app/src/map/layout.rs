//! Rectangles as large as what they stand for.

use std::cmp::Reverse;

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

/// A place on the map, in the units of its size.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Area {
    pub fn width(&self) -> f32 {
        self.right - self.left
    }

    pub fn height(&self) -> f32 {
        self.bottom - self.top
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        (self.left..self.right).contains(&x) && (self.top..self.bottom).contains(&y)
    }
}

/// The name of a folder stands above what it holds.
pub const LABEL: f32 = 20.0;
/// Between a folder and what it holds.
const MARGIN: f32 = 3.0;
/// Less than this cannot be seen or pointed at.
const LEAST: f32 = 18.0 * 18.0;
/// A folder shows what it holds only if this is left for it.
const LEAST_INSIDE: (f32, f32) = (48.0, 30.0);
/// The most rectangles of the folder itself, of each of those in it, and of all.
const MOST: usize = 240;
const MOST_INSIDE: usize = 40;
const MOST_IN_ALL: usize = 700;

/// What a rectangle stands for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum What {
    Node(NodeId),
    /// All that is too small to be drawn by itself.
    Others(u64),
}

#[derive(Clone, Debug)]
pub(super) struct Placed {
    pub what: What,
    /// The place in the list of the folder that holds it, if that is not the one of the map.
    pub inside: Option<usize>,
    pub bytes: u64,
    pub area: Area,
    /// Whether what it holds is drawn in it.
    pub shows_inside: bool,
}

/// What `folder` holds, and what its folders hold, on a map of this size. Each folder comes
/// before what it holds.
pub(super) fn place(tree: &Tree, folder: NodeId, width: f32, height: f32) -> Vec<Placed> {
    let whole = Area {
        left: 0.0,
        top: 0.0,
        right: width,
        bottom: height,
    };
    let mut placed = level(tree, folder, whole, MOST, None);
    for index in 0..placed.len() {
        let What::Node(node) = placed[index].what else {
            continue;
        };
        if placed.len() >= MOST_IN_ALL || !tree.flags(node).contains(Flags::DIRECTORY) {
            continue;
        }
        let area = placed[index].area;
        let inner = Area {
            left: area.left + MARGIN,
            top: area.top + LABEL,
            right: area.right - MARGIN,
            bottom: area.bottom - MARGIN,
        };
        if inner.width() < LEAST_INSIDE.0 || inner.height() < LEAST_INSIDE.1 {
            continue;
        }
        let inside = level(tree, node, inner, MOST_INSIDE, Some(index));
        placed[index].shows_inside = !inside.is_empty();
        placed.extend(inside);
    }
    placed
}

fn level(
    tree: &Tree,
    folder: NodeId,
    area: Area,
    most: usize,
    inside: Option<usize>,
) -> Vec<Placed> {
    let parts = parts(tree, folder, area.width() * area.height(), most);
    let sizes: Vec<_> = parts.iter().map(|(bytes, _)| *bytes).collect();
    parts
        .iter()
        .zip(squarify(&sizes, area))
        .map(|(&(bytes, what), area)| Placed {
            what,
            inside,
            bytes,
            area,
            shows_inside: false,
        })
        .collect()
}

/// What takes up space in `folder`, the largest first, with what would get too little of
/// `room` put together.
fn parts(tree: &Tree, folder: NodeId, room: f32, most: usize) -> Vec<(u64, What)> {
    let mut children: Vec<_> = tree
        .children(folder)
        .map(|node| (tree.totals(node).allocated, node))
        .filter(|(bytes, _)| *bytes > 0)
        .collect();
    let total: u64 = children.iter().map(|(bytes, _)| bytes).sum();
    if room <= 0.0 || total == 0 {
        return Vec::new();
    }
    let mut others = (0, 0);
    let mut put_away = |(bytes, _): (u64, NodeId)| {
        others.0 += bytes;
        others.1 += 1;
    };
    let least = (total as f64 * f64::from(LEAST / room)).ceil() as u64;
    children.retain(|&child| {
        let drawn = child.0 >= least;
        if !drawn {
            put_away(child);
        }
        drawn
    });
    // By name too, so that the map is the same each time.
    let order = |&(bytes, node): &(u64, NodeId)| (Reverse(bytes), tree.name(node));
    children.sort_unstable_by(|a, b| order(a).cmp(&order(b)));
    children
        .drain(most.min(children.len())..)
        .for_each(put_away);

    let mut parts: Vec<_> = children
        .into_iter()
        .map(|(bytes, node)| (bytes, What::Node(node)))
        .collect();
    let (bytes, count) = others;
    if count > 0 {
        let place = parts.partition_point(|(other, _)| *other >= bytes);
        parts.insert(place, (bytes, What::Others(count)));
    }
    parts
}

/// Divides `area` in the proportions of `sizes`, none of which is zero, into rectangles as
/// square as can be. The largest comes first.
///
/// Rows are laid along the shorter side of what is left, each as long as that makes its
/// rectangles more square (Bruls, Huizing and van Wijk, 2000).
fn squarify(sizes: &[u64], area: Area) -> Vec<Area> {
    let mut placed = Vec::with_capacity(sizes.len());
    let (mut left, mut top) = (f64::from(area.left), f64::from(area.top));
    let (right, bottom) = (f64::from(area.right), f64::from(area.bottom));
    let mut rest = sizes;
    let mut bytes: f64 = sizes.iter().map(|&size| size as f64).sum();
    while let [largest, ..] = rest {
        let (width, height) = (right - left, bottom - top);
        let side = width.min(height);
        let scale = width * height / bytes;
        let largest = *largest as f64;
        // How far the worst rectangle of a row with this sum is from a square.
        let worst = |sum: f64, smallest: f64| {
            let (sum, side) = (sum * scale, side * side);
            (side * largest * scale / (sum * sum)).max(sum * sum / (side * smallest * scale))
        };
        let (mut count, mut sum) = (1, largest);
        while let Some(&next) = rest.get(count) {
            let next = next as f64;
            if worst(sum + next, next) > worst(sum, rest[count - 1] as f64) {
                break;
            }
            sum += next;
            count += 1;
        }
        let (row, after) = rest.split_at(count);
        // The last ones end where the area does, whatever was lost by rounding.
        let part = if after.is_empty() { 1.0 } else { sum / bytes };
        let across = width >= height;
        let (far_right, far_bottom) = if across {
            (left + width * part, bottom)
        } else {
            (right, top + height * part)
        };
        let mut before = 0.0;
        for &size in row {
            let from = before / sum;
            before += size as f64;
            let to = before / sum;
            placed.push(if across {
                Area {
                    left: left as f32,
                    top: (top + height * from) as f32,
                    right: far_right as f32,
                    bottom: (top + height * to) as f32,
                }
            } else {
                Area {
                    left: (left + width * from) as f32,
                    top: top as f32,
                    right: (left + width * to) as f32,
                    bottom: far_bottom as f32,
                }
            });
        }
        if across {
            left = far_right;
        } else {
            top = far_bottom;
        }
        bytes -= sum;
        rest = after;
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Area = Area {
        left: 10.0,
        top: 20.0,
        right: 810.0,
        bottom: 520.0,
    };

    fn surface(area: &Area) -> f64 {
        f64::from(area.width()) * f64::from(area.height())
    }

    fn check(sizes: &[u64]) {
        let placed = squarify(sizes, AREA);
        assert_eq!(placed.len(), sizes.len());
        let (all, total) = (surface(&AREA), sizes.iter().sum::<u64>() as f64);
        for (area, &size) in placed.iter().zip(sizes) {
            let expected = all * size as f64 / total;
            let off = (surface(area) - expected).abs();
            assert!(off < 0.5 + expected * 1e-3, "{area:?} for {size}");
            assert!(area.left >= AREA.left && area.right <= AREA.right + 1e-3);
            assert!(area.top >= AREA.top && area.bottom <= AREA.bottom + 1e-3);
        }
        for (index, a) in placed.iter().enumerate() {
            for b in &placed[index + 1..] {
                let width = a.right.min(b.right) - a.left.max(b.left);
                let height = a.bottom.min(b.bottom) - a.top.max(b.top);
                assert!(width <= 1e-3 || height <= 1e-3, "{a:?} over {b:?}");
            }
        }
        let covered: f64 = placed.iter().map(surface).sum();
        assert!((covered - all).abs() < 1.0, "{covered} of {all}");
    }

    #[test]
    fn areas_are_in_proportion_and_cover_all_without_overlapping() {
        assert!(squarify(&[], AREA).is_empty());
        check(&[7]);
        check(&[6, 6, 4, 3, 2, 2, 1]);
        check(&[1; 240]);
        check(&[1 << 50, 3, 2, 1]);
        let mut value = 88_172_645_463_325_252_u64;
        for count in [2, 3, 17, 240] {
            let mut sizes: Vec<_> = (0..count)
                .map(|_| {
                    value ^= value << 13;
                    value ^= value >> 7;
                    value ^= value << 17;
                    1 + value % (1 << (value % 40))
                })
                .collect();
            sizes.sort_unstable_by_key(|size| Reverse(*size));
            check(&sizes);
        }
    }

    #[test]
    fn rectangles_are_not_far_from_squares() {
        for area in squarify(&[6, 6, 4, 3, 2, 2, 1], AREA) {
            let ratio = area.width() / area.height();
            assert!((0.25..4.0).contains(&ratio), "{area:?}");
        }
    }
}
