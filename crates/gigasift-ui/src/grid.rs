use gigasift_app::{CheckState, Page, Row, SortColumn, Viewport};

use crate::metrics::{Dpi, Point, Rect};

const ROW: f32 = 24.0;
const HEADER: f32 = 28.0;
const TRACK: f32 = 12.0;
const WHEEL_DELTA: i32 = 120;

pub fn viewport_for(first: u64, body_px: u32, dpi: u32) -> Viewport {
    viewport(first, body_px, Dpi::new(dpi))
}

pub(crate) fn viewport(first: u64, body_px: u32, dpi: Dpi) -> Viewport {
    Viewport {
        first,
        limit: body_px.div_ceil(dpi.pixels(ROW).max(1) as u32).min(256) as u16,
    }
}

#[derive(Clone, Default)]
pub(crate) struct Scroll {
    pub first: u64,
    pub total: u64,
    pub limit: u16,
    pub(crate) wheel: i32,
    pub grab: Option<f32>,
}

impl Scroll {
    pub fn end(&self) -> u64 {
        // The last, partly visible row is still reachable.
        self.total.saturating_sub(u64::from(self.limit.max(1)))
    }

    pub fn move_to(&mut self, rank: u64) -> bool {
        let rank = rank.min(self.end());
        let moved = rank != self.first;
        self.first = rank;
        moved
    }

    pub fn wheel(&mut self, delta: i32, lines: u32) -> bool {
        let ticks = self.wheel + delta;
        self.wheel = ticks % WHEEL_DELTA;
        let steps = i64::from(ticks / WHEEL_DELTA);
        let lines = if lines == u32::MAX {
            u32::from(self.limit)
        } else {
            lines
        };
        self.move_to(self.first.saturating_add_signed(-steps * i64::from(lines)))
    }

    pub fn track(&self, body: Rect) -> Option<(Rect, Rect)> {
        if self.end() == 0 || body.height() <= ROW {
            return None;
        }
        let track = Rect::new(body.right - TRACK, body.top, body.right, body.bottom);
        let height =
            (track.height() * f32::from(self.limit) / self.total as f32).clamp(ROW, track.height());
        let top =
            track.top + (track.height() - height) * (self.first as f64 / self.end() as f64) as f32;
        Some((
            track,
            Rect::new(track.left + 3.0, top, track.right - 2.0, top + height),
        ))
    }

    pub fn drag(&mut self, body: Rect, y: f32) -> bool {
        let Some((track, thumb)) = self.track(body) else {
            return false;
        };
        let Some(grab) = self.grab else { return false };
        let travel = track.height() - thumb.height();
        if travel <= 0.0 {
            return false;
        }
        // Quantize only the pointer position. Keep the rank arithmetic exact.
        let units = (travel * 256.0).round().max(1.0) as u128;
        let offset = ((y - grab - track.top).clamp(0.0, travel) * 256.0).round() as u128;
        self.move_to(((u128::from(self.end()) * offset + units / 2) / units) as u64)
    }
}

#[derive(Clone, Default)]
pub(crate) struct PageWindow {
    pub scroll: Scroll,
    pub shown: Option<Page>,
}

impl PageWindow {
    pub fn request(&self) -> Viewport {
        Viewport {
            first: self.scroll.first,
            limit: self.scroll.limit,
        }
    }

    pub fn resize(&mut self, limit: u16) -> bool {
        let changed = self.scroll.limit != limit;
        self.scroll.limit = limit;
        self.scroll.move_to(self.scroll.first) || changed
    }

    pub fn row(&self, slot: usize) -> Option<&Row> {
        self.shown.as_ref()?.rows.get(slot)
    }

    fn visible_slots(&self, limit: u16) -> u16 {
        let (first, total) = self
            .shown
            .as_ref()
            .map_or((self.scroll.first, self.scroll.total), |page| {
                (page.first, page.total)
            });
        total.saturating_sub(first).min(u64::from(limit)) as u16
    }

    // Returns a corrected viewport if a collapse or resize moved the end.
    pub fn receive(&mut self, page: Page) -> bool {
        if page.first != self.scroll.first {
            return false;
        }
        self.scroll.total = page.total;
        if self.scroll.move_to(page.first) {
            return true;
        }
        self.shown = Some(page);
        false
    }

    pub fn reset(&mut self) {
        let limit = self.scroll.limit;
        *self = Self::default();
        self.scroll.limit = limit;
    }
}

#[derive(Clone, Copy)]
pub(crate) struct GridLayout {
    pub header: Rect,
    pub body: Rect,
    pub columns: [Option<Rect>; 5],
    pub row_height: f32,
    pub limit: u16,
}

pub(crate) const COLUMNS: [SortColumn; 5] = [
    SortColumn::Name,
    SortColumn::Allocated,
    SortColumn::Share,
    SortColumn::Files,
    SortColumn::Modified,
];

pub(crate) fn column_label(column: SortColumn) -> TextKey {
    match column {
        SortColumn::Name => TextKey::Name,
        SortColumn::Allocated => TextKey::Allocated,
        SortColumn::Share => TextKey::Share,
        SortColumn::Files => TextKey::Files,
        SortColumn::Modified => TextKey::Modified,
    }
}

const CELL_PAD: f32 = 8.0;
const SORT_MARK: f32 = 16.0;
const CHECK_SIZE: f32 = 16.0;
const CHECK_COLUMN: f32 = 28.0;
const ICON: f32 = 16.0;
const ICON_GAP: f32 = 6.0;

impl GridLayout {
    pub fn new(bounds: Rect, dpi: Dpi, locale: Locale, measure: &mut Text) -> Self {
        let top = dpi.pixels(bounds.top + HEADER);
        let row_px = dpi.pixels(ROW).max(1);
        let body_px = ((dpi.pixels(bounds.bottom) - top).max(0) / row_px).min(256) * row_px;
        let bottom = top + body_px;
        let header = Rect::new(bounds.left, bounds.top, bounds.right - TRACK, dpi.dips(top));
        let body = Rect::new(bounds.left, header.bottom, bounds.right, dpi.dips(bottom));
        let mut fit = |label, least: f32| {
            let label = measure.styled_width(&text(locale, label), TextStyle::NumericHeader);
            // Leave one DIP for rounding the edges to physical pixels.
            (label + 2.0 * CELL_PAD + SORT_MARK + 1.0).ceil().max(least)
        };
        let allocated = fit(TextKey::Allocated, 112.0);
        let share = fit(TextKey::Share, 106.0);
        let mut widths = [180.0, allocated, share, 90.0, 148.0];
        let available = (header.width() - CHECK_COLUMN).max(0.0);
        for index in [4, 3, 2, 1] {
            if widths.iter().sum::<f32>() > available {
                widths[index] = 0.0;
            }
        }
        widths[0] = (available - widths[1..].iter().sum::<f32>()).max(0.0);
        let mut left = header.left + CHECK_COLUMN;
        let columns = widths.map(|width| {
            let rect = Rect::new(left, header.top, left + width, header.bottom);
            left += width;
            (width > 0.0).then_some(rect)
        });
        Self {
            header,
            body,
            columns,
            row_height: dpi.dips(row_px),
            limit: viewport(0, body_px as u32, dpi).limit,
        }
    }

    pub fn row(self, index: u16) -> Rect {
        let top = self.body.top + f32::from(index) * self.row_height;
        Rect::new(
            self.body.left,
            top,
            self.header.right,
            top + self.row_height,
        )
    }

    pub fn slot_at(self, point: Point) -> Option<usize> {
        (self.body.contains(point) && point.x < self.header.right)
            .then(|| ((point.y - self.body.top) / self.row_height) as usize)
    }

    pub fn checkbox(self, index: u16) -> Rect {
        let row = self.row(index);
        let left = row.left + (CHECK_COLUMN - CHECK_SIZE) / 2.0;
        let top = row.top + (self.row_height - CHECK_SIZE) / 2.0;
        Rect::new(left, top, left + CHECK_SIZE, top + CHECK_SIZE)
    }

    /// The whole column takes the click, as the box alone is small to hit.
    fn in_check_column(self, point: Point) -> bool {
        point.x < self.header.left + CHECK_COLUMN
    }

    pub fn row_intent(self, model: &Model, point: Point, double: bool) -> Option<InputIntent> {
        let slot = self.slot_at(point)?;
        let row = model.pages.row(slot)?;
        if !model.can_use_rows() {
            return None;
        }
        if self.in_check_column(point) {
            return (!double && row.check != CheckState::Unavailable).then_some(
                InputIntent::Check {
                    row: row.key,
                    make_current: true,
                },
            );
        }
        let arrow = self.arrow(self.row(slot as u16), row).contains(point);
        if double && (!row.is_directory || arrow) {
            return None;
        }
        Some(row_intent(
            row.key,
            row.expandable && arrow,
            double,
            model.search_active,
        ))
    }

    pub fn header_column_at(self, point: Point) -> Option<SortColumn> {
        COLUMNS
            .into_iter()
            .zip(self.columns)
            .find_map(|(column, rect)| {
                rect.is_some_and(|rect| rect.contains(point))
                    .then_some(column)
            })
    }

    pub fn help_at(self, model: &Model, point: Point, measure: &mut Text) -> Option<Help> {
        let index = self.slot_at(point)?;
        let row = model.pages.row(index)?;
        let anchor = self.row(index as u16);
        if model.can_use_rows()
            && let CheckState::Covered(message) = &row.check
            && self.in_check_column(point)
        {
            return Some(Help {
                anchor: self.checkbox(index as u16),
                message: message.clone(),
            });
        }
        let available = (self.columns[0]?.right - 8.0) - self.icon(anchor, row).right - ICON_GAP;
        let name = &row.cells.name;
        let clipped = measure.width(name) > available;
        let message = match (clipped, &row.folder_path) {
            (true, Some(folder)) => format!("{name}\n{folder}"),
            (true, None) => name.clone(),
            (false, Some(folder)) => folder.clone(),
            (false, None) => return None,
        };
        Some(Help { anchor, message })
    }

    pub fn arrow(self, rect: Rect, row: &Row) -> Rect {
        let start = rect.left + CHECK_COLUMN;
        let right = self.columns[0].map_or(start, |column| column.right);
        let left = (start + 6.0 + row.depth as f32 * 16.0).min((right - 44.0).max(start));
        Rect::new(left, rect.top, (left + 20.0).min(right), rect.bottom)
    }

    /// What tells a folder from a file, between the arrow and the name.
    fn icon(self, rect: Rect, row: &Row) -> Rect {
        let left = self.arrow(rect, row).right + 1.0;
        Rect::new(left, rect.top, left + ICON, rect.bottom)
    }
}

pub(crate) fn padded(rect: Rect) -> Rect {
    rect.inset(CELL_PAD, 0.0)
}

fn header_label(rect: Rect, sorted: bool) -> Rect {
    let mut label = padded(rect);
    if sorted {
        label.right -= SORT_MARK;
    }
    label
}

use crate::{
    chrome::focus_color,
    gfx::{Graphics, Icon, Text, TextStyle},
    input::{Focus, InputIntent, row_intent},
    model::Model,
    theme::{Color, Theme},
    tooltip::Help,
};
use gigasift_app::{
    map::FileKind,
    text::{Locale, TextKey, text},
};

impl GridLayout {
    pub fn paint(
        self,
        gfx: &mut Graphics,
        model: &Model,
        theme: Theme,
    ) -> windows_core::Result<()> {
        let mut current_visible = false;
        let list_focused = model.focus_indicator(Focus::List);
        let current_fill = theme.surface.mix(theme.accent, 0.13);
        for index in 0..model.pages.visible_slots(self.limit) {
            let rect = self.row(index);
            let row = model.pages.row(usize::from(index));
            let current = row.is_some_and(|row| model.current == Some(row.key));
            if current {
                current_visible = true;
                let area = rect.inset(2.0, 1.0);
                if !theme.high_contrast {
                    gfx.round(area, 6.0, current_fill);
                }
                gfx.round(
                    Rect::new(
                        area.left,
                        area.top + 3.0,
                        area.left + 3.0,
                        area.bottom - 3.0,
                    ),
                    1.5,
                    theme.accent,
                );
            } else if index % 2 == 0 && !theme.high_contrast {
                gfx.fill(rect, theme.background.mix(theme.surface, 0.35));
            }
            if let Some(row) = row {
                if model.can_use_rows() {
                    paint_check(gfx, self.checkbox(index), &row.check, theme);
                }
                self.paint_row(gfx, row, rect, model, theme)?;
            }
            if current && list_focused {
                let fill = if theme.high_contrast {
                    theme.background
                } else {
                    current_fill
                };
                gfx.focus_ring(
                    rect.inset(2.0, 1.0),
                    6.0,
                    focus_color(theme, fill, theme.text),
                );
            }
        }
        gfx.glass(self.header, 7.0, false);
        let header_focus = focus_color(theme, theme.surface, theme.text);
        if list_focused && !current_visible {
            gfx.focus_ring(self.header, 7.0, header_focus);
        }
        let sort = model.displayed_sort();
        for (index, column) in self.columns.into_iter().enumerate() {
            if let Some(rect) = column {
                let key = column_label(COLUMNS[index]);
                let style = if numeric(index) {
                    TextStyle::NumericHeader
                } else {
                    TextStyle::Header
                };
                let sorted = sort.column == COLUMNS[index];
                let label = header_label(rect, sorted);
                if sorted {
                    let mark = if sort.descending {
                        "\u{2193}"
                    } else {
                        "\u{2191}"
                    };
                    gfx.styled(
                        mark,
                        Rect::new(label.right, rect.top, rect.right, rect.bottom),
                        TextStyle::Center,
                        theme.text,
                    )?;
                }
                gfx.styled(&text(model.locale, key), label, style, theme.secondary)?;
                if model.focus_indicator(Focus::Header(COLUMNS[index])) && model.can_sort() {
                    gfx.focus_ring(rect.inset(2.0, 2.0), 5.0, header_focus);
                }
            }
        }
        paint_scrollbar(gfx, &model.pages.scroll, self.body, theme);
        Ok(())
    }

    fn paint_row(
        self,
        gfx: &mut Graphics,
        row: &Row,
        rect: Rect,
        model: &Model,
        theme: Theme,
    ) -> windows_core::Result<()> {
        let color = if model.outdated() {
            theme.secondary
        } else {
            theme.text
        };
        let cells = [
            &row.cells.name,
            &row.cells.allocated,
            &row.cells.share,
            &row.cells.files,
            &row.cells.modified,
        ];
        for (index, column) in self.columns.into_iter().enumerate() {
            let Some(column) = column else { continue };
            let mut cell = padded(Rect::new(column.left, rect.top, column.right, rect.bottom));
            if index == 0 {
                let arrow = self.arrow(rect, row);
                if row.expandable {
                    chevron(gfx, arrow, row.open, self.body.bottom, color);
                }
                let place = self.icon(rect, row);
                if row.is_directory {
                    paint_folder(gfx, place, self.body.bottom, theme);
                } else {
                    let kind = FileKind::of_name(&row.cells.name);
                    gfx.icon(Icon::File(kind), place, theme.secondary)?;
                }
                cell.left = place.right + ICON_GAP;
                let name = cells[index];
                if let Some(path) = &row.folder_path {
                    let name_width = gfx.width(name).ceil();
                    let path_cell = Rect::new(
                        cell.left + name_width + 8.0,
                        cell.top,
                        cell.right,
                        cell.bottom,
                    );
                    if path_cell.width() >= 28.0
                        && let Some(suffix) =
                            path_tail(path, path_cell.width(), |text| gfx.width(text))
                    {
                        gfx.text(&suffix, path_cell, theme.secondary)?;
                    }
                }
            } else if index == 2
                && let Some(share) = row.share
            {
                let bar_rect = Rect::new(
                    cell.left,
                    cell.bottom - 5.0,
                    cell.right,
                    (cell.bottom - 2.0).min(self.body.bottom),
                );
                bar(gfx, bar_rect, f32::from(share) / 10_000.0, theme);
                cell.bottom -= 3.0;
            }
            let style = if numeric(index) {
                TextStyle::Numeric
            } else {
                TextStyle::Body
            };
            gfx.styled(cells[index], cell, style, color)?;
        }
        Ok(())
    }
}

/// Drawn, as the folder of the icon fonts looks like a sheet.
fn paint_folder(gfx: &mut Graphics, place: Rect, bottom: f32, theme: Theme) {
    let (back, front) = if theme.high_contrast {
        (theme.accent, theme.accent)
    } else {
        (Color::rgb(0xd08f1d), Color::rgb(0xf0bd4b))
    };
    let (x, y) = (place.left, place.top + place.height() / 2.0 - 6.0);
    if y + 12.0 > bottom {
        return;
    }
    gfx.round(Rect::new(x + 1.0, y, x + 8.0, y + 6.0), 1.5, back);
    gfx.round(Rect::new(x + 1.0, y + 1.5, x + 15.0, y + 8.0), 1.5, back);
    gfx.round(Rect::new(x + 1.0, y + 3.5, x + 15.0, y + 12.0), 1.5, front);
}

pub(crate) fn paint_check(gfx: &mut Graphics, rect: Rect, check: &CheckState, theme: Theme) {
    let (rim, fill, ink) = match check {
        CheckState::Unavailable => return,
        CheckState::Empty => (theme.secondary, theme.surface, theme.text),
        CheckState::Checked | CheckState::Mixed => (
            theme.accent,
            theme.accent,
            focus_color(theme, theme.accent, theme.surface),
        ),
        CheckState::Covered(_) => {
            let ink = if theme.high_contrast {
                theme.text
            } else {
                theme.secondary.mix(theme.surface, 0.32)
            };
            (ink, theme.surface, ink)
        }
    };
    gfx.round(rect, 3.0, rim);
    gfx.round(rect.inset(1.0, 1.0), 2.0, fill);
    let (x, y) = (rect.left, rect.top);
    match check {
        CheckState::Mixed => gfx.fill(Rect::new(x + 4.0, y + 7.0, x + 12.0, y + 9.0), ink),
        CheckState::Checked | CheckState::Covered(_) => {
            for (dx, dy) in [7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 5.0, 4.0]
                .into_iter()
                .enumerate()
            {
                let left = x + 4.0 + dx as f32;
                gfx.fill(Rect::new(left, y + dy, left + 1.5, y + dy + 2.0), ink);
            }
        }
        _ => {}
    }
}

fn numeric(index: usize) -> bool {
    (1..=3).contains(&index)
}

fn path_tail(path: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> Option<String> {
    let full = format!("· {path}");
    if measure(&full) <= width {
        return Some(full);
    }
    let trimmed = path.trim_end_matches(['/', '\\']);
    let tail = if trimmed.is_empty() {
        path.get(..1).unwrap_or(path)
    } else {
        trimmed
    };
    if tail != path {
        let shortened = format!("· {tail}");
        if measure(&shortened) <= width {
            return Some(shortened);
        }
    }
    let mut best = None;
    for (index, _) in tail.rmatch_indices(['/', '\\']) {
        let candidate = format!("· …{}", &tail[index..]);
        if measure(&candidate) > width {
            break;
        }
        best = Some(candidate);
    }
    if best.is_some() {
        return best;
    }
    let leaf = tail.rsplit(['/', '\\']).next()?;
    let starts: Vec<_> = leaf.char_indices().map(|(index, _)| index).collect();
    let index = starts.partition_point(|&start| measure(&format!("· …{}", &leaf[start..])) > width);
    starts
        .get(index)
        .map(|&start| format!("· …{}", &leaf[start..]))
}

pub(crate) fn chevron(
    gfx: &mut Graphics,
    rect: Rect,
    open: bool,
    bottom: f32,
    color: crate::theme::Color,
) {
    let x = rect.left + rect.width() * 0.5;
    let y = rect.top + rect.height() * 0.5;
    for offset in -3i32..=3 {
        let edge = (3 - offset.abs()) as f32;
        let offset = offset as f32;
        let (x, y) = if open {
            (x + offset, y + edge - 2.0)
        } else {
            (x + edge - 2.0, y + offset)
        };
        gfx.fill(Rect::new(x, y, x + 1.5, (y + 1.5).min(bottom)), color);
    }
}

pub(crate) fn bar(gfx: &mut Graphics, rect: Rect, fraction: f32, theme: Theme) {
    gfx.fill(rect, theme.border);
    let rect = if theme.high_contrast {
        let inside = rect.inset(1.0, 0.75);
        gfx.fill(inside, theme.surface);
        inside
    } else {
        rect
    };
    let fill = Rect::new(
        rect.left,
        rect.top,
        rect.left + rect.width() * fraction.clamp(0.0, 1.0),
        rect.bottom,
    );
    gfx.fill(fill, theme.accent);
}

pub(crate) fn paint_scrollbar(gfx: &mut Graphics, scroll: &Scroll, body: Rect, theme: Theme) {
    if let Some((track, thumb)) = scroll.track(body) {
        gfx.round(track.inset(3.0, 0.0), 3.0, theme.surface);
        gfx.round(
            thumb,
            3.0,
            if scroll.grab.is_some() || theme.high_contrast {
                theme.text
            } else {
                theme.secondary
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_headers_fit_with_the_sort_arrow_at_each_width() {
        use crate::chrome::Layout;
        use gigasift_app::text::Locale;

        let mut measure = Text::new().unwrap();
        for locale in [Locale::It, Locale::En] {
            let model = Model::new(locale);
            let needed = [TextKey::Allocated, TextKey::Share]
                .map(|key| measure.styled_width(&text(locale, key), TextStyle::NumericHeader));
            for dpi in [Dpi::new(96), Dpi::new(144), Dpi::new(192)] {
                for width in (360..=1100).step_by(5) {
                    let size = (dpi.pixels(width as f32) as u32, dpi.pixels(670.0) as u32);
                    let grid = Layout::new(size, dpi, &model, &mut measure).grid;
                    for (column, needed) in grid.columns[1..3].iter().zip(needed) {
                        assert!(column.is_some() || width < 600);
                        assert!(
                            column
                                .is_none_or(|column| header_label(column, true).width() >= needed),
                            "{locale:?} at {width} DIP"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn empty_slots_only_cover_ranks_in_the_shown_projection() {
        let mut pages = PageWindow::default();
        pages.resize(10);
        assert_eq!(pages.visible_slots(10), 0);
        pages.receive(Page {
            sort: Default::default(),
            first: 0,
            total: 3,
            generation: 1,
            revision: 1,
            rows: Vec::new(),
        });
        assert_eq!(pages.visible_slots(10), 3);
        pages.scroll.total = 100;
        pages.scroll.move_to(50);
        assert_eq!(pages.visible_slots(10), 3);
        pages.receive(Page {
            sort: Default::default(),
            first: 50,
            total: 100,
            generation: 1,
            revision: 1,
            rows: Vec::new(),
        });
        assert_eq!(pages.visible_slots(10), 10);
    }

    #[test]
    fn long_search_paths_keep_the_last_folder() {
        let measure = |text: &str| text.chars().count() as f32;
        assert_eq!(
            path_tail("Sample/Projects/Studio", 18.0, measure).as_deref(),
            Some("· …/Studio")
        );
        assert_eq!(
            path_tail("Sample/Projects/Studio", 8.0, measure).as_deref(),
            Some("· …tudio")
        );
        assert_eq!(
            path_tail("Sample/Projects/Studio", 60.0, measure).as_deref(),
            Some("· Sample/Projects/Studio")
        );
    }

    #[test]
    fn narrow_search_paths_keep_the_mount_name_before_trailing_separators() {
        let measure = |text: &str| text.chars().count() as f32;
        for (path, width, expected) in [
            (r"\\server\very-long-share\", 14.0, "· …-long-share"),
            (r"\\?\Volume{sample}\", 10.0, "· …sample}"),
            ("C:/Projects\\/", 12.0, "· …/Projects"),
            (r"C:\", 4.0, "· C:"),
            (r"C:\", 8.0, "· C:\\"),
            ("/", 3.0, "· /"),
            ("//", 3.0, "· /"),
        ] {
            assert_eq!(path_tail(path, width, measure).as_deref(), Some(expected));
        }
    }
}
