//! The page of the suggestions, beside the folders.

use std::collections::HashMap;

use unhoard_app::{
    CheckState, RowMove, Viewport,
    suggest::{SuggestId, Suggested, SuggestionPage, SuggestionRow, Suggestions},
    text::{SuggestNote, TextKey, format_size, level_title, suggestion_text, text},
};
use unhoard_rules::{Action, Thresholds};

use crate::{
    chrome::{Hit, Visual, button, focus_color, line, panel, wrap},
    gfx::{Graphics, Text, TextStyle},
    grid::{Scroll, chevron, paint_check, paint_scrollbar},
    input::{Focus, InputIntent},
    metrics::{Dpi, Point, Rect},
    model::Model,
    theme::Theme,
    tooltip::Help,
    uia::{AccessBounds, AccessId, AccessKind, AccessNode},
};

const ROW: f32 = 44.0;
const LINE: f32 = 18.0;
const TITLE: f32 = 24.0;
const INSET: f32 = 14.0;
const BUTTON: f32 = 30.0;
const GAP: f32 = 8.0;
const CHECK: f32 = 16.0;
const CHECK_COLUMN: f32 = 28.0;
const ARROW: f32 = 20.0;
const SIZE_COLUMN: f32 = 104.0;
const TRACK: f32 = 12.0;
/// So that the list does not move at each step for texts of the usual length.
const LEAST_DETAIL: usize = 4;

/// Where the list is and what was last seen of it.
#[derive(Clone, Default)]
pub(crate) struct SuggestionList {
    /// It is shown in place of the folders.
    pub active: bool,
    pub scroll: Scroll,
    pub current: u64,
    id: Option<SuggestId>,
    pending: bool,
    /// The row of `current`, also while it is scrolled out of sight.
    detail: Option<SuggestionRow>,
    /// By their index, for the items of those that are open.
    groups: HashMap<u32, Suggested>,
}

impl SuggestionList {
    /// Returns whether it is the first page of a search.
    pub fn receive(&mut self, page: &SuggestionPage) -> bool {
        let first = self.id != Some(page.id);
        if first {
            *self = Self {
                active: self.active,
                scroll: Scroll {
                    limit: self.scroll.limit,
                    ..Scroll::default()
                },
                id: Some(page.id),
                // Past the heading, on the first suggestion.
                current: 1,
                ..Self::default()
            };
        }
        self.pending = false;
        self.scroll.total = page.total;
        self.scroll.move_to(self.scroll.first);
        self.current = self.current.min(page.total.saturating_sub(1));
        for row in &page.rows {
            if let SuggestionRow::Suggestion(suggested) = row {
                self.groups.insert(suggested.index, suggested.clone());
            }
        }
        self.keep_detail(page);
        first
    }

    fn keep_detail(&mut self, page: &SuggestionPage) {
        if let Some(row) = row_at(page, self.current) {
            self.detail = Some(row.clone());
        }
    }

    /// The answer to a request may be lost while something else is open over the page.
    pub fn forget_request(&mut self) {
        self.pending = false;
    }

    pub fn viewport(&self) -> Viewport {
        Viewport {
            first: self.scroll.first,
            limit: self.scroll.limit,
        }
    }

    pub fn request(&mut self, page: &SuggestionPage) -> Option<Viewport> {
        let viewport = self.viewport();
        let needed = (page.total.saturating_sub(viewport.first)).min(viewport.limit.into());
        if self.pending || page.first == viewport.first && page.rows.len() as u64 >= needed {
            return None;
        }
        self.pending = true;
        Some(viewport)
    }

    pub fn resize(&mut self, limit: u16) {
        let old = u64::from(self.scroll.limit);
        let seen = (self.scroll.first..self.scroll.first + old).contains(&self.current);
        self.scroll.limit = limit;
        self.scroll.move_to(self.scroll.first);
        if seen {
            self.reveal();
        }
    }

    fn reveal(&mut self) {
        let limit = u64::from(self.scroll.limit.max(1));
        let least = self.current.saturating_sub(limit - 1);
        self.scroll
            .move_to(self.scroll.first.clamp(least, self.current));
    }

    pub fn set_current(&mut self, rank: u64, page: &SuggestionPage) {
        self.current = rank.min(page.total.saturating_sub(1));
        self.keep_detail(page);
        self.reveal();
    }

    pub fn navigate(&mut self, movement: RowMove, page: &SuggestionPage) {
        let limit = u64::from(self.scroll.limit.max(1));
        let rank = match movement {
            RowMove::Up => self.current.saturating_sub(1),
            RowMove::Down => self.current + 1,
            RowMove::PageUp => self.current.saturating_sub(limit),
            RowMove::PageDown => self.current + limit,
            RowMove::Home => 0,
            RowMove::End => page.total.saturating_sub(1),
            RowMove::Left | RowMove::Right => return,
        };
        self.set_current(rank, page);
    }
}

pub(crate) fn row_at(page: &SuggestionPage, rank: u64) -> Option<&SuggestionRow> {
    let slot = usize::try_from(rank.checked_sub(page.first)?).ok()?;
    page.rows.get(slot)
}

fn check_of(row: &SuggestionRow) -> &CheckState {
    match row {
        SuggestionRow::Level { .. } => &CheckState::Unavailable,
        SuggestionRow::Suggestion(suggested) => &suggested.check,
        SuggestionRow::Item { check, .. } => check,
    }
}

struct RowText {
    name: String,
    below: String,
    size: String,
}

fn row_text(model: &Model, row: &SuggestionRow) -> RowText {
    let locale = model.locale;
    let (name, below, bytes) = match row {
        SuggestionRow::Level { level, bytes, .. } => (
            level_title(locale, *level).to_owned(),
            text(locale, TextKey::Suggest(SuggestNote::Level(*level))),
            *bytes,
        ),
        SuggestionRow::Suggestion(suggested) => {
            let words = suggestion_text(locale, suggested, &Thresholds::default());
            let items = text(locale, TextKey::Items(suggested.items));
            (
                format!("{}  ·  {items}", words.title),
                words.why,
                suggested.bytes,
            )
        }
        SuggestionRow::Item {
            name, path, bytes, ..
        } => (name.clone(), path.clone(), *bytes),
    };
    RowText {
        name,
        below,
        size: format_size(locale, bytes),
    }
}

/// What the button of the page does now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SuggestAction {
    Stop,
    Search,
    Zip(SuggestId, u32),
    RecycleBin,
}

impl SuggestAction {
    pub fn label(self) -> TextKey {
        match self {
            Self::Stop => TextKey::Cancel,
            Self::Search => TextKey::Suggest(SuggestNote::Again),
            Self::Zip(..) => TextKey::Suggest(SuggestNote::CreateZip),
            Self::RecycleBin => TextKey::Suggest(SuggestNote::OpenRecycleBin),
        }
    }
}

fn action(model: &Model) -> Option<(SuggestAction, bool)> {
    Some(match &model.view.suggestions {
        Suggestions::None => return None,
        Suggestions::Seeking(_) => (SuggestAction::Stop, true),
        Suggestions::Stopped | Suggestions::Failed(_) => {
            (SuggestAction::Search, model.can_suggest())
        }
        Suggestions::Found(page) => {
            let Some(SuggestionRow::Suggestion(suggested)) = &model.suggestions.detail else {
                return None;
            };
            match suggested.action {
                Action::Zip => (
                    SuggestAction::Zip(page.id, suggested.index),
                    suggested.waits_for == 0 && model.usable_generation().is_some(),
                ),
                Action::EmptyRecycleBin => (SuggestAction::RecycleBin, true),
                Action::Delete | Action::Choose | Action::Explain => return None,
            }
        }
    })
}

/// What stands in place of the list.
fn state_note(model: &Model) -> Option<SuggestNote> {
    match &model.view.suggestions {
        Suggestions::None => Some(SuggestNote::Waiting),
        Suggestions::Seeking(step) => Some(SuggestNote::Step(*step)),
        Suggestions::Stopped => Some(SuggestNote::Stopped),
        Suggestions::Failed(_) => Some(SuggestNote::Failed),
        Suggestions::Found(page) if page.summary.cloud_drive => Some(SuggestNote::CloudDrive),
        Suggestions::Found(page) if page.total == 0 => Some(SuggestNote::Empty),
        Suggestions::Found(_) => None,
    }
}

/// What the page tells above its bottom line.
pub(crate) fn notes(page: &SuggestionPage) -> impl Iterator<Item = TextKey> {
    let summary = page.summary;
    let missed = (summary.not_estimated > 0).then_some(summary.not_estimated);
    let missed = missed.map(SuggestNote::NotEstimated);
    let folder = (!summary.whole_volume && !summary.cloud_drive).then_some(SuggestNote::OnlyFolder);
    missed.into_iter().chain(folder).map(TextKey::Suggest)
}

fn detail_text(model: &Model) -> Option<(String, Vec<String>)> {
    let locale = model.locale;
    let list = &model.suggestions;
    let row = list.detail.as_ref()?;
    let RowText { name, below, size } = row_text(model, row);
    let mut lines = vec![below];
    match row {
        SuggestionRow::Suggestion(suggested) => {
            lines.push(suggestion_text(locale, suggested, &Thresholds::default()).then);
        }
        SuggestionRow::Item { suggestion, .. } => {
            let group = list.groups.get(suggestion);
            lines.extend(
                group.map(|group| suggestion_text(locale, group, &Thresholds::default()).then),
            );
        }
        SuggestionRow::Level { .. } => {}
    }
    Some((format!("{name}  ·  {size}"), lines))
}

#[derive(Clone)]
pub(crate) struct SuggestionLayout {
    pub body: Rect,
    row_height: f32,
    pub limit: u16,
    detail: Rect,
    title: String,
    lines: Vec<String>,
    /// All of the text, if not all of it fits.
    clipped: Option<String>,
    note: Option<(Rect, Vec<String>)>,
    pub action: Option<(SuggestAction, Rect, bool)>,
}

impl SuggestionLayout {
    pub fn new(bounds: Rect, dpi: Dpi, model: &Model, measure: &mut Text) -> Self {
        let action = action(model);
        let button_width = action.map_or(0.0, |(action, _)| {
            let label = text(model.locale, action.label());
            measure.styled_width(&label, TextStyle::Center).ceil() + 24.0
        });
        let place = |right: f32, bottom: f32| {
            action.map(|(action, enabled)| {
                let left = (right - button_width).max(bounds.left);
                let rect = Rect::new(left, bottom - BUTTON, right, bottom);
                (action, rect, enabled)
            })
        };
        let row_px = dpi.pixels(ROW).max(1);
        let mut layout = Self {
            body: Rect {
                bottom: bounds.top,
                ..bounds
            },
            row_height: dpi.dips(row_px),
            limit: 0,
            detail: Rect {
                top: bounds.bottom,
                ..bounds
            },
            title: String::new(),
            lines: Vec::new(),
            clipped: None,
            note: None,
            action: None,
        };
        let inner = bounds.inset(INSET, 0.0);
        if let Some(note) = state_note(model) {
            let note = text(model.locale, TextKey::Suggest(note));
            let lines = wrap(&note, inner.width(), |text| measure.width(text));
            let below = if action.is_some() { BUTTON + GAP } else { 0.0 };
            let height = 2.0 * INSET + lines.len() as f32 * LINE + below;
            let rect = line(bounds, 0.0, height);
            let left = inner.left + button_width;
            layout.action = place(left, rect.bottom - INSET);
            layout.note = Some((rect, lines));
            return layout;
        }
        let (title, paragraphs) = detail_text(model).unwrap_or_default();
        let lines: Vec<_> = paragraphs
            .iter()
            .flat_map(|text| wrap(text, inner.width(), |text| measure.width(text)))
            .collect();
        let fixed = TITLE + 2.0 * GAP + if action.is_some() { BUTTON + GAP } else { 0.0 };
        let most = ((bounds.height() * 0.6 - fixed) / LINE).floor().max(1.0) as usize;
        let shown = lines.len().max(LEAST_DETAIL).min(most);
        let height = fixed + shown as f32 * LINE;
        layout.detail = Rect {
            top: (bounds.bottom - height).max(bounds.top),
            ..bounds
        };
        layout.clipped = (lines.len() > shown).then(|| paragraphs.join("\n"));
        layout.lines = lines;
        layout.lines.truncate(shown);
        layout.title = title;
        layout.action = place(inner.right, bounds.bottom - GAP);
        let top = dpi.pixels(bounds.top);
        let space = (dpi.pixels(layout.detail.top - GAP) - top).max(0);
        layout.limit = (space / row_px).min(256) as u16;
        layout.body.top = dpi.dips(top);
        layout.body.bottom = dpi.dips(top + i32::from(layout.limit) * row_px);
        layout
    }

    fn row(&self, slot: usize) -> Rect {
        let row = line(self.body, slot as f32 * self.row_height, self.row_height);
        Rect {
            right: row.right - TRACK,
            ..row
        }
    }

    fn indent(row: &SuggestionRow) -> f32 {
        match row {
            SuggestionRow::Item { .. } => ARROW,
            _ => 0.0,
        }
    }

    fn checkbox(rect: Rect, row: &SuggestionRow) -> Rect {
        let left = rect.left + (CHECK_COLUMN - CHECK) / 2.0 + Self::indent(row);
        let top = rect.top + (rect.height() - CHECK) / 2.0;
        Rect::new(left, top, left + CHECK, top + CHECK)
    }

    fn arrow(rect: Rect) -> Rect {
        let left = rect.left + CHECK_COLUMN;
        Rect::new(left, rect.top, left + ARROW, rect.bottom)
    }

    fn rows<'a>(
        &self,
        page: &'a SuggestionPage,
    ) -> impl Iterator<Item = (u64, Rect, &'a SuggestionRow)> {
        let rows = page.rows.iter().take(self.limit.into()).enumerate();
        let layout = self.clone();
        rows.map(move |(slot, row)| (page.first + slot as u64, layout.row(slot), row))
    }

    fn at<'a>(
        &self,
        page: &'a SuggestionPage,
        point: Point,
    ) -> Option<(u64, Rect, &'a SuggestionRow)> {
        self.rows(page).find(|(_, rect, _)| rect.contains(point))
    }

    /// What a click on the list does. Any click also makes the row current.
    pub fn intent(&self, page: &SuggestionPage, point: Point, double: bool) -> Option<InputIntent> {
        let (rank, rect, row) = self.at(page, point)?;
        let in_checks = point.x < Self::checkbox(rect, row).right + 6.0;
        let on_arrow = Self::arrow(rect).contains(point);
        Some(match row {
            _ if in_checks && *check_of(row) != CheckState::Unavailable => {
                if double {
                    return None;
                }
                InputIntent::SuggestCheck(page.id, rank)
            }
            SuggestionRow::Suggestion(_) if on_arrow != double => {
                InputIntent::SuggestOpen(page.id, rank, None)
            }
            _ => InputIntent::SuggestRow(page.id, rank),
        })
    }

    pub fn help_at(&self, model: &Model, point: Point, measure: &mut Text) -> Option<Help> {
        if self.detail.contains(point) {
            return self.clipped.clone().map(|message| Help {
                anchor: self.detail,
                message,
            });
        }
        let (_, rect, row) = self.at(model.suggestion_page()?, point)?;
        let checkbox = Self::checkbox(rect, row);
        if let CheckState::Covered(message) = check_of(row)
            && point.x < checkbox.right + 6.0
        {
            return Some(Help {
                anchor: checkbox,
                message: message.clone(),
            });
        }
        let words = row_text(model, row);
        let cell = Self::name_cell(rect, row);
        let clipped = measure.width(&words.name).max(measure.width(&words.below)) > cell.width();
        clipped.then(|| Help {
            anchor: rect,
            message: format!("{}\n{}", words.name, words.below),
        })
    }

    fn name_cell(rect: Rect, row: &SuggestionRow) -> Rect {
        let left = match row {
            SuggestionRow::Level { .. } => rect.left + 10.0,
            _ => rect.left + CHECK_COLUMN + ARROW + 3.0,
        };
        Rect::new(left, rect.top, rect.right - SIZE_COLUMN, rect.bottom)
    }

    pub fn paint(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        theme: Theme,
        hovered: Option<Hit>,
        pressed: Option<Hit>,
    ) -> windows_core::Result<()> {
        let focused = model.focus_indicator(Focus::List);
        if let Some((rect, lines)) = &self.note {
            let focus = focus_color(theme, theme.surface, theme.text);
            let (rim, stroke) = if focused {
                (focus, 2.0)
            } else {
                (theme.border, 1.0)
            };
            panel(gfx, *rect, 10.0, theme.surface, rim, stroke);
            for (index, text) in lines.iter().enumerate() {
                let place = line(rect.inset(INSET, INSET), index as f32 * LINE, LINE);
                gfx.text(text, place, theme.text)?;
            }
        } else if let Some(page) = model.suggestion_page() {
            for (rank, rect, row) in self.rows(page) {
                self.paint_row(gfx, model, theme, (rank, rect, row), focused)?;
            }
            paint_scrollbar(gfx, &model.suggestions.scroll, self.body, theme);
            panel(gfx, self.detail, 10.0, theme.surface, theme.border, 1.0);
            let inner = self.detail.inset(INSET, GAP);
            gfx.styled(
                &self.title,
                line(inner, 0.0, TITLE),
                TextStyle::Header,
                theme.text,
            )?;
            for (index, text) in self.lines.iter().enumerate() {
                let place = line(inner, TITLE + index as f32 * LINE, LINE);
                gfx.text(text, place, theme.text)?;
            }
        }
        if let Some((action, rect, enabled)) = self.action {
            button(
                gfx,
                rect,
                &text(model.locale, action.label()),
                theme,
                Visual::new(Hit::Suggest(action), enabled, hovered, pressed),
                enabled && model.focus_indicator(Focus::SuggestAction),
            )?;
        }
        Ok(())
    }

    fn paint_row(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        theme: Theme,
        (rank, rect, row): (u64, Rect, &SuggestionRow),
        focused: bool,
    ) -> windows_core::Result<()> {
        let current = model.suggestions.current == rank;
        let area = rect.inset(2.0, 1.0);
        let mut fill = theme.background;
        if current && !theme.high_contrast {
            fill = theme.surface.mix(theme.accent, 0.13);
            gfx.round(area, 6.0, fill);
        }
        if current {
            let mark = Rect::new(
                area.left,
                area.top + 3.0,
                area.left + 3.0,
                area.bottom - 3.0,
            );
            gfx.round(mark, 1.5, theme.accent);
        }
        if let SuggestionRow::Suggestion(suggested) = row {
            chevron(
                gfx,
                Self::arrow(rect),
                suggested.open,
                self.body.bottom,
                theme.text,
            );
        }
        if model.can_use_rows() {
            paint_check(gfx, Self::checkbox(rect, row), check_of(row), theme);
        }
        let words = row_text(model, row);
        let cell = Self::name_cell(rect, row);
        let heading = matches!(row, SuggestionRow::Level { .. });
        let style = if heading {
            TextStyle::Header
        } else {
            TextStyle::Body
        };
        gfx.styled(&words.name, line(cell, 3.0, 20.0), style, theme.text)?;
        gfx.text(&words.below, line(cell, 22.0, LINE), theme.secondary)?;
        let size = Rect::new(cell.right + GAP, rect.top, rect.right - GAP, rect.bottom);
        let style = if heading {
            TextStyle::NumericHeader
        } else {
            TextStyle::Numeric
        };
        gfx.styled(&words.size, line(size, 3.0, 20.0), style, theme.text)?;
        if current && focused {
            gfx.focus_ring(area, 6.0, focus_color(theme, fill, theme.text));
        }
        Ok(())
    }

    pub fn access_nodes(
        &self,
        model: &Model,
        screen: impl Fn(Rect) -> AccessBounds,
    ) -> Vec<AccessNode> {
        let label = |note| text(model.locale, TextKey::Suggest(note));
        let bounds = self.note.as_ref().map_or(self.body, |(rect, _)| *rect);
        let mut list = AccessNode::new(
            AccessId::SuggestionList,
            AccessKind::Tree,
            label(SuggestNote::List),
            screen(bounds),
        );
        list.tab = Some(Focus::List);
        let mut nodes = vec![list];
        let mut say = |index, name: String, rect| {
            let id = AccessId::Text(index);
            nodes.push(AccessNode::new(id, AccessKind::Text, name, screen(rect)));
        };
        if let Some((rect, lines)) = &self.note {
            say(3, lines.join(" "), *rect);
        } else if let Some((title, lines)) = detail_text(model) {
            let name = format!(
                "{}: {title}. {}",
                label(SuggestNote::Details),
                lines.join(" ")
            );
            say(3, name, self.detail);
        }
        if let Some((action, rect, enabled)) = self.action {
            let mut node = AccessNode::new(
                AccessId::Control(Focus::SuggestAction),
                AccessKind::Button,
                text(model.locale, action.label()),
                screen(rect),
            );
            node.enabled = enabled;
            node.tab = Some(Focus::SuggestAction);
            nodes.push(node);
        }
        let Some(page) = model.suggestion_page().filter(|_| self.note.is_none()) else {
            return nodes;
        };
        for (rank, rect, row) in self.rows(page) {
            let words = row_text(model, row);
            let id = AccessId::SuggestionRow(page.id, rank);
            let name = format!("{}, {}, {}", words.name, words.size, words.below);
            let mut node = AccessNode::new(id, AccessKind::Row, name, screen(rect));
            node.parent = AccessId::SuggestionList;
            node.current = model.suggestions.current == rank;
            node.position = rank + 1;
            node.level = match row {
                SuggestionRow::Level { .. } => 1,
                SuggestionRow::Suggestion(suggested) => {
                    node.open = Some(suggested.open);
                    2
                }
                SuggestionRow::Item { .. } => 3,
            };
            nodes.push(node);
            let check = check_of(row);
            if *check != CheckState::Unavailable && model.can_use_rows() {
                let mut node = AccessNode::new(
                    AccessId::SuggestionCheck(page.id, rank),
                    AccessKind::CheckBox,
                    words.name,
                    screen(Self::checkbox(rect, row)),
                );
                node.parent = id;
                node.check = check.clone();
                if let CheckState::Covered(message) = check {
                    node.enabled = false;
                    node.detail.clone_from(message);
                }
                nodes.push(node);
            }
        }
        nodes
    }
}
