//! The page that shows a folder as a map.

use gigasift_app::{
    CheckState, RowKey,
    map::{Area, FileKind, LABEL, MapCommand, MapPage, Tile, TileKind},
    text::{MapNote, TextKey, map_details, map_up, text},
};

use crate::{
    chrome::{Hit, Visual, button, line, panel},
    gfx::{Graphics, Text, TextStyle},
    grid::paint_check,
    input::{Focus, InputIntent},
    metrics::{Dpi, Point, Rect},
    model::Model,
    theme::{Color, Theme},
    tooltip::Help,
    uia::{AccessBounds, AccessId, AccessKind, AccessNode},
};

const PATH: f32 = 28.0;
const GAP: f32 = 8.0;
const LINE: f32 = 18.0;
const TITLE: f32 = 24.0;
const DETAIL: f32 = TITLE + LINE + 2.0 * GAP;
const INSET: f32 = 14.0;
const CHECK: f32 = 16.0;
const SWATCH: f32 = 12.0;
const MORE: &str = "…";
/// The most folders in the path. Those further up are reached from the first.
const MOST_ABOVE: usize = 16;
/// Without this much height, the map comes before the legend.
const LEAST_WITH_LEGEND: f32 = 220.0;
/// A tile with less room has no name on it.
const LEAST_NAMED: f32 = 40.0;

/// A folder above the one on the map, or that one itself.
#[derive(Clone)]
struct Crumb {
    rect: Rect,
    label: String,
    name: String,
    levels: u32,
}

#[derive(Clone)]
pub(crate) struct MapLayout {
    path: Vec<Crumb>,
    pub body: Rect,
    legend: Vec<(Rect, FileKind, String)>,
    detail: Rect,
    title: String,
    facts: String,
    check: Option<Rect>,
}

impl MapLayout {
    pub fn new(bounds: Rect, dpi: Dpi, model: &Model, measure: &mut Text) -> Self {
        let locale = model.locale;
        let page = model.map();
        let detail = Rect {
            top: (bounds.bottom - DETAIL).max(bounds.top),
            ..bounds
        };
        let mut body = Rect {
            top: bounds.top + PATH + GAP,
            bottom: detail.top - GAP,
            ..bounds
        };
        let mut legend = Vec::new();
        if body.height() >= LEAST_WITH_LEGEND {
            let (mut left, mut lines) = (bounds.left, 1);
            for kind in FileKind::ALL {
                let note = TextKey::Map(MapNote::Kind(TileKind::File(kind)));
                let label = text(locale, note);
                let width = SWATCH + 6.0 + measure.width(&label).ceil();
                if left > bounds.left && left + width > bounds.right {
                    left = bounds.left;
                    lines += 1;
                }
                let top = (lines - 1) as f32 * LINE;
                legend.push((Rect::new(left, top, left + width, top + LINE), kind, label));
                left += width + INSET;
            }
            body.bottom -= lines as f32 * LINE + GAP;
            for (rect, _, _) in &mut legend {
                rect.top += body.bottom + GAP;
                rect.bottom += body.bottom + GAP;
            }
        }
        // Whole pixels, so that the edges of the map are sharp.
        let whole = |length| dpi.dips(dpi.pixels(length));
        let body = Rect {
            top: whole(body.top),
            bottom: whole(body.bottom).max(whole(body.top)),
            ..body
        };
        let current = page.and_then(|page| page.current.as_ref());
        let check = current
            .filter(|(row, _)| row.check != CheckState::Unavailable && model.can_use_rows())
            .map(|_| {
                let left = detail.left + INSET;
                let top = detail.top + GAP + (TITLE - CHECK) / 2.0;
                Rect::new(left, top, left + CHECK, top + CHECK)
            });
        Self {
            path: page.map_or_else(Vec::new, |page| path(page, bounds, measure)),
            body,
            legend,
            detail,
            title: current.map_or_else(String::new, |(row, _)| row.cells.name.clone()),
            facts: current.map_or_else(String::new, |(row, kind)| map_details(locale, row, *kind)),
            check,
        }
    }

    /// Where a place on the map is. The map may still be the one of another size.
    fn place(&self, page: &MapPage, area: &Area) -> Rect {
        let across = self.body.width() / page.width.max(1.0);
        let down = self.body.height() / page.height.max(1.0);
        Rect::new(
            self.body.left + area.left * across,
            self.body.top + area.top * down,
            self.body.left + area.right * across,
            self.body.top + area.bottom * down,
        )
    }

    fn tile_at<'a>(&self, page: &'a MapPage, point: Point) -> Option<(usize, &'a Tile)> {
        if !self.body.contains(point) {
            return None;
        }
        let x = (point.x - self.body.left) * page.width / self.body.width();
        let y = (point.y - self.body.top) * page.height / self.body.height();
        let index = page.tile_at(x, y)?;
        Some((index, &page.tiles[index]))
    }

    pub fn key_at(&self, model: &Model, point: Point) -> Option<RowKey> {
        self.tile_at(model.map()?, point)?.1.key
    }

    /// Where the menu of the current item opens from the keyboard.
    pub fn anchor(&self, model: &Model) -> Rect {
        let tile = model.map().and_then(|page| {
            let tile = &page.tiles[page.current_tile()?];
            Some(self.place(page, &tile.area))
        });
        tile.unwrap_or(self.detail)
    }

    pub fn controls(&self) -> impl Iterator<Item = Focus> {
        self.above().map(|crumb| Focus::MapUp(crumb.levels as u8))
    }

    fn above(&self) -> impl Iterator<Item = &Crumb> {
        self.path.iter().filter(|crumb| crumb.levels > 0)
    }

    pub fn goes_up(&self, levels: u8) -> bool {
        self.above().any(|crumb| crumb.levels == u32::from(levels))
    }

    pub fn hit(&self, point: Point) -> Option<Hit> {
        let crumb = self.above().find(|crumb| crumb.rect.contains(point))?;
        Some(Hit::MapUp(crumb.levels as u8))
    }

    /// What a click does.
    pub fn intent(&self, model: &Model, point: Point, add: bool) -> Option<InputIntent> {
        let page = model.map()?;
        let on_check = |check: Rect| {
            let around = Rect::new(
                self.detail.left,
                self.detail.top,
                check.right + 6.0,
                self.detail.bottom,
            );
            around.contains(point)
        };
        if self.check.is_some_and(on_check) {
            return Some(InputIntent::Check {
                row: page.current.as_ref()?.0.key,
                make_current: false,
            });
        }
        let row = self.tile_at(page, point)?.1.key?;
        Some(if add {
            InputIntent::Check {
                row,
                make_current: true,
            }
        } else {
            InputIntent::Current(row)
        })
    }

    pub fn double_intent(&self, model: &Model, point: Point) -> Option<InputIntent> {
        let page = model.map()?;
        let folder = page.folder_at(self.tile_at(page, point)?.0)?;
        Some(InputIntent::Map(MapCommand::Enter(folder)))
    }

    pub fn help_at(&self, model: &Model, point: Point, measure: &mut Text) -> Option<Help> {
        if self.detail.contains(point) {
            let room = self.detail.width() - 2.0 * INSET;
            let clipped = measure.width(&self.title) + CHECK + GAP > room
                || measure.width(&self.facts) > room;
            return clipped.then(|| Help {
                anchor: self.detail,
                message: format!("{}\n{}", self.title, self.facts),
            });
        }
        let page = model.map()?;
        let (_, tile) = self.tile_at(page, point)?;
        let kind = text(model.locale, TextKey::Map(MapNote::Kind(tile.kind)));
        Some(Help {
            anchor: self.place(page, &tile.area),
            message: if tile.key.is_some() {
                format!("{}\n{}  ·  {kind}", tile.name, tile.allocated)
            } else {
                format!("{kind}\n{}", tile.allocated)
            },
        })
    }

    pub fn paint(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        theme: Theme,
        hovered: Option<Hit>,
        pressed: Option<Hit>,
    ) -> windows_core::Result<()> {
        for crumb in &self.path {
            if crumb.levels == 0 {
                let style = TextStyle::Header;
                gfx.styled(&crumb.label, crumb.rect.inset(6.0, 4.0), style, theme.text)?;
                continue;
            }
            let levels = crumb.levels as u8;
            let visual = Visual::new(Hit::MapUp(levels), true, hovered, pressed);
            let focused = model.focus_indicator(Focus::MapUp(levels));
            button(gfx, crumb.rect, &crumb.label, theme, visual, focused)?;
        }
        if let Some(page) = model.map() {
            self.paint_tiles(gfx, model, page, theme)?;
        }
        for (rect, kind, label) in &self.legend {
            let top = rect.top + (LINE - SWATCH) / 2.0;
            let swatch = Rect::new(rect.left, top, rect.left + SWATCH, top + SWATCH);
            // Without the colors there is nothing to explain.
            if !theme.high_contrast {
                panel(
                    gfx,
                    swatch,
                    3.0,
                    kind_color(theme, *kind),
                    theme.secondary,
                    1.0,
                );
                let words = Rect {
                    left: swatch.right + 6.0,
                    right: rect.right + 2.0,
                    ..*rect
                };
                gfx.text(label, words, theme.text)?;
            }
        }
        panel(gfx, self.detail, 10.0, theme.surface, theme.border, 1.0);
        let inner = self.detail.inset(INSET, GAP);
        let mut title = line(inner, 0.0, TITLE);
        let current = model.map().and_then(|page| page.current.as_ref());
        if let (Some(check), Some((row, _))) = (self.check, current) {
            paint_check(gfx, check, &row.check, theme);
            title.left = check.right + GAP;
        }
        gfx.styled(&self.title, title, TextStyle::Header, theme.text)?;
        gfx.text(&self.facts, line(inner, TITLE, LINE), theme.text)
    }

    fn paint_tiles(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        page: &MapPage,
        theme: Theme,
    ) -> windows_core::Result<()> {
        if page.tiles.is_empty() {
            let note = text(model.locale, TextKey::Map(MapNote::Empty));
            let place = line(self.body.inset(INSET, 0.0), GAP, LINE);
            return gfx.text(&note, place, theme.secondary);
        }
        for tile in &page.tiles {
            // The gap between two tiles is half of each.
            let area = self.place(page, &tile.area).inset(0.5, 0.5);
            let fill = tile_color(theme, tile.kind);
            let chosen = is_chosen(tile) && !within_chosen(page, tile);
            let bare = theme.high_contrast || !matches!(tile.kind, TileKind::File(_));
            if chosen {
                gfx.fill(area, theme.accent);
                gfx.fill(area.inset(2.0, 2.0), fill);
            } else if bare {
                gfx.fill(area, theme.border);
                gfx.fill(area.inset(1.0, 1.0), fill);
            } else {
                gfx.fill(area, fill);
            }
            self.paint_words(gfx, model, page, tile, area, theme)?;
        }
        if let Some(index) = page.current_tile() {
            let tile = &page.tiles[index];
            let area = self.place(page, &tile.area).inset(0.5, 0.5);
            // Seen on any color, and next to any other tile.
            gfx.focus_ring(area, 0.0, theme.text);
            if theme.high_contrast {
                // There every tile has a line around it.
                gfx.focus_ring(area.inset(2.0, 2.0), 0.0, theme.text);
            }
            if model.focus_indicator(Focus::List) {
                gfx.focus_ring(area.inset(2.0, 2.0), 0.0, theme.background);
                gfx.focus_ring(area.inset(4.0, 4.0), 0.0, theme.text);
            }
        }
        Ok(())
    }

    fn paint_words(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        page: &MapPage,
        tile: &Tile,
        area: Rect,
        theme: Theme,
    ) -> windows_core::Result<()> {
        // Clear of the mark of the keyboard.
        let mut inner = area.inset(8.0, 1.0);
        let shown =
            is_chosen(tile) && !within_chosen(page, tile) || tile.check == CheckState::Mixed;
        if shown && area.width() >= CHECK + 8.0 && area.height() >= CHECK + 4.0 {
            let (right, top) = (area.right - 4.0, area.top + 2.0);
            let check = Rect::new(right - CHECK, top, right, top + CHECK);
            paint_check(gfx, check, &tile.check, theme);
            inner.right = check.left - 4.0;
        }
        if inner.width() < LEAST_NAMED || area.height() < LABEL - 2.0 {
            return Ok(());
        }
        let name = if tile.key.is_some() {
            &tile.name
        } else {
            &text(model.locale, TextKey::Map(MapNote::Kind(tile.kind)))
        };
        let first = line(inner, 0.0, LINE);
        if tile.shows_inside {
            return gfx.text(&format!("{name}  ·  {}", tile.allocated), first, theme.text);
        }
        gfx.text(name, first, theme.text)?;
        if inner.height() >= 2.0 * LINE {
            gfx.text(&tile.allocated, line(inner, LINE, LINE), theme.text)?;
        }
        Ok(())
    }

    pub fn access_nodes(
        &self,
        model: &Model,
        screen: impl Fn(Rect) -> AccessBounds,
    ) -> Vec<AccessNode> {
        let locale = model.locale;
        let mut nodes = Vec::new();
        for crumb in self.above() {
            let focus = Focus::MapUp(crumb.levels as u8);
            let mut node = AccessNode::new(
                AccessId::Control(focus),
                AccessKind::Button,
                map_up(locale, &crumb.name),
                screen(crumb.rect),
            );
            node.tab = Some(focus);
            nodes.push(node);
        }
        let mut list = AccessNode::new(
            AccessId::Map,
            AccessKind::Tree,
            text(locale, TextKey::Map(MapNote::Tab)),
            screen(self.body),
        );
        list.tab = Some(Focus::List);
        nodes.push(list);
        let Some(page) = model.map() else {
            return nodes;
        };
        let mut say = |index, name: String, rect| {
            let id = AccessId::Text(index);
            nodes.push(AccessNode::new(id, AccessKind::Text, name, screen(rect)));
        };
        if let Some(here) = self.path.last() {
            let note = text(locale, TextKey::Map(MapNote::Path));
            say(5, format!("{note}: {}", page.path.join("\\")), here.rect);
        }
        if page.tiles.is_empty() {
            say(6, text(locale, TextKey::Map(MapNote::Empty)), self.body);
        }
        if !self.title.is_empty() {
            let note = text(locale, TextKey::Map(MapNote::Details));
            let words = format!("{note}: {}. {}", self.title, self.facts);
            say(3, words, self.detail);
        }
        for (tile, position) in page.tiles.iter().zip(1..) {
            let kind = text(locale, TextKey::Map(MapNote::Kind(tile.kind)));
            let bounds = screen(self.place(page, &tile.area));
            let Some(key) = tile.key else {
                continue;
            };
            let name = format!("{}, {}, {kind}", tile.name, tile.allocated);
            let mut node = AccessNode::new(AccessId::Row(key), AccessKind::Row, name, bounds);
            node.parent = AccessId::Map;
            node.enabled = model.can_use_rows();
            node.current = model.current == Some(key);
            node.position = position;
            node.level = 1 + u32::from(tile.inside.is_some());
            // It opens in place of the one that is shown.
            node.open = (tile.kind == TileKind::Folder).then_some(false);
            nodes.push(node);
            if tile.check != CheckState::Unavailable && model.can_use_rows() {
                let id = AccessId::CheckBox(key);
                let kind = AccessKind::CheckBox;
                let mut node = AccessNode::new(id, kind, tile.name.clone(), bounds);
                node.parent = AccessId::Row(key);
                if let CheckState::Covered(message) = &tile.check {
                    node.enabled = false;
                    node.detail.clone_from(message);
                }
                node.check = tile.check.clone();
                nodes.push(node);
            }
        }
        nodes
    }
}

/// As many of the folders above as there is room for, the nearest first to stay.
fn path(page: &MapPage, bounds: Rect, measure: &mut Text) -> Vec<Crumb> {
    let last = page.path.len().saturating_sub(1);
    let mut room = bounds.width();
    let mut path: Vec<Crumb> = Vec::new();
    for (index, name) in page.path.iter().enumerate().rev() {
        let levels = last - index;
        let style = if levels == 0 {
            TextStyle::Header
        } else {
            TextStyle::Center
        };
        let most = if levels == 0 { room } else { 180.0 };
        let width = (measure.styled_width(name, style).ceil() + 24.0).min(most);
        // The next one further up must still fit as a mark.
        let needed = width + if index > 0 { GAP + 40.0 } else { 0.0 };
        if levels > 0 && (needed > room || levels == MOST_ABOVE) {
            path.push(Crumb {
                rect: Rect::new(0.0, 0.0, 40.0_f32.min(room.max(0.0)), 0.0),
                label: MORE.to_owned(),
                name: name.clone(),
                levels: levels as u32,
            });
            break;
        }
        path.push(Crumb {
            rect: Rect::new(0.0, 0.0, width, 0.0),
            label: name.clone(),
            name: name.clone(),
            levels: levels as u32,
        });
        room -= width + GAP;
    }
    path.reverse();
    let mut left = bounds.left;
    for crumb in &mut path {
        let width = crumb.rect.width();
        crumb.rect = Rect::new(left, bounds.top, left + width, bounds.top + PATH);
        left += width + GAP;
    }
    path
}

fn is_chosen(tile: &Tile) -> bool {
    matches!(tile.check, CheckState::Checked | CheckState::Covered(_))
}

/// The mark of the folder around a tile says it for all that is in it.
fn within_chosen(page: &MapPage, tile: &Tile) -> bool {
    tile.inside
        .is_some_and(|folder| is_chosen(&page.tiles[folder]))
}

fn tile_color(theme: Theme, kind: TileKind) -> Color {
    match kind {
        TileKind::File(kind) => kind_color(theme, kind),
        TileKind::Folder => theme.surface,
        TileKind::Others(_) => theme.background,
    }
}

pub(crate) fn kind_color(theme: Theme, kind: FileKind) -> Color {
    if theme.high_contrast {
        return theme.background;
    }
    let (light, dark) = match kind {
        FileKind::Video => (0xf59f86, 0x93402a),
        FileKind::Image => (0xf5d27e, 0x6f5410),
        FileKind::Audio => (0xc9bbf8, 0x57429c),
        FileKind::Document => (0x9fc6f6, 0x23568f),
        FileKind::Archive => (0xefa6e3, 0x7f2f78),
        FileKind::Program => (0x98d9ae, 0x28673e),
        FileKind::System => (0x8ed6dc, 0x1a636c),
        FileKind::Other => (0xcbd0d9, 0x4b505b),
    };
    Color::rgb(if theme.dark { dark } else { light })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_can_be_read_on_every_color() {
        let high = [0x000000, 0xffffff, 0xffff00].map(Color::rgb);
        for (dark, high) in [(false, None), (true, None), (true, Some(high))] {
            let theme = Theme::build(dark, Color::rgb(0x0067c0), true, high);
            let kinds = FileKind::ALL.map(TileKind::File);
            for kind in kinds
                .into_iter()
                .chain([TileKind::Folder, TileKind::Others(2)])
            {
                let contrast = tile_color(theme, kind).contrast(theme.text);
                assert!(contrast >= 4.5, "{kind:?}, dark {dark}: {contrast}");
            }
        }
    }
}
