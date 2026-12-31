use std::sync::Arc;

use unhoard_app::{
    RowKey, RowMove, Viewport,
    removal::{RemovalMode, ReviewId, ReviewPage},
    text::{Locale, ReviewRowText, TextKey, review_row, review_summary, text},
};

use crate::{
    chrome::{Hit, Pointer, Visual, button_lines, focus_color, line, wrap},
    gfx::{Graphics, Text, TextStyle},
    grid::{Scroll, paint_scrollbar},
    input::{Focus, InputIntent, Key},
    metrics::{Dpi, Point, Rect},
    model::Model,
    theme::Theme,
    tooltip::Help,
    uia::{AccessBounds, AccessId, AccessKind, AccessNode},
};

const ROW: f32 = 76.0;
const LINE: f32 = 18.0;
const NOTE_LINE: f32 = 16.0;
const INSET: f32 = 16.0;
const MODES: [RemovalMode; 2] = [RemovalMode::Recycle, RemovalMode::Zip];

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReviewControl {
    Mode(RemovalMode),
    List,
    Back,
    Confirm,
}

impl ReviewControl {
    pub(crate) fn order(self) -> u8 {
        match self {
            Self::Mode(RemovalMode::Recycle) => 0,
            Self::Mode(RemovalMode::Zip) => 1,
            Self::List => 2,
            Self::Back => 3,
            Self::Confirm => 4,
        }
    }
}

pub(crate) struct ReviewInput {
    pub focus: Focus,
    pub confirm: Option<ReviewId>,
}

pub(crate) fn review_intent(key: Key, state: ReviewInput) -> Option<InputIntent> {
    use ReviewControl::*;
    let press = |control| InputIntent::Press(Focus::Review(control));
    Some(match (key, state.focus) {
        (Key::Tab { backwards }, _) => InputIntent::Tab { backwards },
        (Key::Escape | Key::AltLeft, _) => press(Back),
        (Key::Refresh, _) => InputIntent::Refresh,
        (Key::Enter | Key::Space, Focus::Review(Confirm)) => {
            InputIntent::ConfirmReview(state.confirm?)
        }
        (Key::Enter | Key::Space, Focus::Review(Mode(mode))) => press(Mode(mode)),
        (Key::Space, Focus::Review(List)) => InputIntent::ReviewDetails,
        (Key::Enter, _) | (Key::Space, Focus::Review(Back)) => press(Back),
        (Key::Move(RowMove::Left | RowMove::Up), Focus::Review(Mode(_))) => {
            press(Mode(RemovalMode::Recycle))
        }
        (Key::Move(RowMove::Right | RowMove::Down), Focus::Review(Mode(_))) => {
            press(Mode(RemovalMode::Zip))
        }
        (Key::Move(movement), Focus::Review(List)) => InputIntent::Move(movement),
        _ => return None,
    })
}

#[derive(Clone)]
struct ReviewData {
    actions: u64,
    notes: Vec<String>,
    confirm: String,
    shown: Option<Viewport>,
    rows: Arc<[ReviewRowText]>,
}

#[derive(Clone)]
pub(crate) struct Review {
    pub mode: RemovalMode,
    pub return_focus: Focus,
    pub row_if_empty: Option<RowKey>,
    pub scroll: Scroll,
    pub rank: u64,
    pub submitted: bool,
    pub id: Option<ReviewId>,
    data: Option<ReviewData>,
    pending: Option<Viewport>,
}

impl Review {
    pub fn new(mode: RemovalMode, return_focus: Focus, row_if_empty: Option<RowKey>) -> Self {
        Self {
            mode,
            return_focus,
            row_if_empty,
            scroll: Scroll::default(),
            rank: 0,
            submitted: false,
            id: None,
            data: None,
            pending: None,
        }
    }

    fn viewport(&self) -> Viewport {
        Viewport {
            first: self.scroll.first,
            limit: self.scroll.limit,
        }
    }

    pub fn actions(&self) -> u64 {
        self.data.as_ref().map_or(0, |data| data.actions)
    }

    pub fn prepared(&self) -> bool {
        self.data.is_some()
    }

    pub fn notice(&self, locale: Locale) -> String {
        if self.submitted {
            text(locale, TextKey::ReviewExecuting)
        } else if let Some(data) = &self.data {
            data.notes.join(" ")
        } else {
            text(locale, TextKey::ReviewPreparing)
        }
    }

    fn shown(&self) -> bool {
        self.data
            .as_ref()
            .is_some_and(|data| data.shown == Some(self.viewport()))
    }

    pub fn confirmable(&self) -> Option<ReviewId> {
        (self.actions() > 0
            && self.scroll.limit > 0
            && !self.submitted
            && self.pending.is_none()
            && self.shown())
        .then_some(self.id)
        .flatten()
    }

    pub fn rows(&self) -> &[ReviewRowText] {
        if self.shown() && !self.submitted {
            &self.data.as_ref().unwrap().rows
        } else {
            &[]
        }
    }

    pub fn request(&mut self) -> Option<(ReviewId, Viewport)> {
        let id = self.id?;
        if self.data.is_none() || self.submitted || self.pending.is_some() || self.shown() {
            return None;
        }
        let viewport = self.viewport();
        self.pending = Some(viewport);
        Some((id, viewport))
    }

    pub fn receive(&mut self, locale: Locale, page: ReviewPage) {
        if self.id != Some(page.id) || self.submitted {
            return;
        }
        let sent = self
            .pending
            .take()
            .unwrap_or(Viewport { first: 0, limit: 0 });
        self.scroll.total = page.total;
        self.scroll.move_to(self.scroll.first);
        let viewport = self.viewport();
        let data = self.data.get_or_insert_with(|| ReviewData {
            actions: page.actions,
            notes: review_summary(locale, page.mode, &page.summary),
            confirm: text(locale, TextKey::ReviewConfirm(page.mode, page.actions)),
            shown: None,
            rows: Arc::from([]),
        });
        if sent.limit == viewport.limit && page.first == viewport.first {
            data.shown = Some(viewport);
            data.rows = page
                .rows
                .iter()
                .map(|row| review_row(locale, row))
                .collect();
        }
    }

    pub fn resize(&mut self, limit: u16) {
        self.scroll.limit = limit;
        self.scroll.move_to(self.scroll.first);
    }

    pub fn navigate(&mut self, movement: RowMove) {
        let limit = u64::from(self.scroll.limit.max(1));
        let rank = self
            .rank
            .clamp(self.scroll.first, self.scroll.first + limit - 1);
        self.rank = match movement {
            RowMove::Up => rank.saturating_sub(1),
            RowMove::Down => rank + 1,
            RowMove::PageUp => rank.saturating_sub(limit),
            RowMove::PageDown => rank + limit,
            RowMove::Home => 0,
            RowMove::End => self.scroll.total.saturating_sub(1),
            RowMove::Left | RowMove::Right => return,
        }
        .min(self.scroll.total.saturating_sub(1));
        self.scroll.move_to(
            self.scroll
                .first
                .clamp(self.rank.saturating_sub(limit - 1), self.rank),
        );
    }
}

#[derive(Clone)]
pub(crate) struct ReviewLayout {
    title: Rect,
    mode_label: Rect,
    modes: [Rect; 2],
    notes: Rect,
    note_lines: Vec<String>,
    list_label: Rect,
    pub body: Rect,
    row_height: f32,
    pub limit: u16,
    back: Rect,
    confirm: Rect,
    confirm_lines: Vec<String>,
    confirm_label: String,
}

impl ReviewLayout {
    pub fn new(
        bounds: Rect,
        dpi: Dpi,
        locale: Locale,
        review: &Review,
        measure: &mut Text,
    ) -> Self {
        let title = line(bounds, 0.0, 32.0);
        let mode_label = line(bounds, 43.0, LINE);
        let modes = std::array::from_fn(|index| {
            let left = bounds.left + 62.0 + index as f32 * 128.0;
            Rect::new(
                left,
                mode_label.top - 7.0,
                left + 120.0,
                mode_label.bottom + 7.0,
            )
        });
        let note_lines: Vec<_> = review
            .data
            .iter()
            .flat_map(|data| &data.notes)
            .flat_map(|label| {
                wrap(label, bounds.width() - 2.0 * INSET, |part| {
                    measure.width(part)
                })
            })
            .collect();
        let notes_top = modes[0].bottom + 12.0;
        let notes = Rect::new(
            bounds.left,
            notes_top,
            bounds.right,
            notes_top + 12.0 + note_lines.len() as f32 * NOTE_LINE,
        );
        let confirm_label = review.data.as_ref().map_or_else(
            || text(locale, TextKey::ReviewConfirmPending(review.mode)),
            |data| data.confirm.clone(),
        );
        let confirm_width = (measure.styled_width(&confirm_label, TextStyle::Center) + 32.0)
            .min(bounds.width() - 112.0)
            .ceil();
        let confirm_lines = wrap(&confirm_label, confirm_width - 16.0, |part| {
            measure.styled_width(part, TextStyle::Center)
        });
        let button_height = (14.0 + confirm_lines.len() as f32 * LINE).max(34.0);
        let back = Rect::new(
            bounds.left,
            bounds.bottom - button_height,
            bounds.left + 100.0,
            bounds.bottom,
        );
        let confirm = Rect::new(
            bounds.right - confirm_width,
            back.top,
            bounds.right,
            back.bottom,
        );
        let list_label = line(bounds, notes.bottom + 8.0 - bounds.top, LINE);
        let body = Rect::new(
            bounds.left,
            list_label.bottom + 4.0,
            bounds.right,
            back.top - 10.0,
        );
        let body_top = dpi.pixels(body.top);
        let body_px = (dpi.pixels(body.bottom) - body_top).max(0);
        let row_px = body_px.clamp(dpi.pixels(38.0), dpi.pixels(ROW));
        let row_height = dpi.dips(row_px);
        let limit = (body_px / row_px).min(256) as u16;
        let body = Rect::new(
            body.left,
            dpi.dips(body_top),
            body.right,
            dpi.dips(body_top + i32::from(limit) * row_px),
        );
        Self {
            title,
            mode_label,
            modes,
            notes,
            note_lines,
            list_label,
            body,
            row_height,
            limit,
            back,
            confirm,
            confirm_lines,
            confirm_label,
        }
    }

    fn row(&self, slot: usize) -> Rect {
        let top = self.body.top + slot as f32 * self.row_height;
        Rect::new(
            self.body.left,
            top,
            self.body.right - 12.0,
            top + self.row_height,
        )
    }

    pub fn rank_at(&self, review: &Review, point: Point) -> Option<u64> {
        if point.x >= self.body.right - 12.0 || !self.body.contains(point) {
            return None;
        }
        let slot = ((point.y - self.body.top) / self.row_height) as usize;
        review.rows().get(slot)?;
        Some(review.scroll.first + slot as u64)
    }

    pub fn help(&self, review: &Review, rank: u64) -> Option<Help> {
        let slot = usize::try_from(rank.checked_sub(review.scroll.first)?).ok()?;
        let row = review.rows().get(slot)?;
        let message = [&row.path, &row.description()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        Some(Help {
            anchor: self.row(slot),
            message,
        })
    }

    fn controls(&self, review: &Review) -> [(ReviewControl, Rect, bool); 5] {
        [
            (
                ReviewControl::Mode(MODES[0]),
                self.modes[0],
                !review.submitted,
            ),
            (
                ReviewControl::Mode(MODES[1]),
                self.modes[1],
                !review.submitted,
            ),
            (
                ReviewControl::List,
                self.body,
                review.scroll.total > 0 && self.limit > 0 && !review.submitted,
            ),
            (ReviewControl::Back, self.back, true),
            (
                ReviewControl::Confirm,
                self.confirm,
                review.confirmable().is_some(),
            ),
        ]
    }

    pub fn focus_order(&self, review: &Review) -> Vec<Focus> {
        self.controls(review)
            .into_iter()
            .filter(|(_, _, enabled)| *enabled)
            .map(|(control, _, _)| Focus::Review(control))
            .collect()
    }

    pub fn hit(&self, review: &Review, point: Point) -> Option<Hit> {
        self.controls(review)
            .into_iter()
            .find(|(control, rect, enabled)| {
                *enabled && *control != ReviewControl::List && rect.contains(point)
            })
            .and_then(|(control, _, _)| Self::focus_hit(review, control))
    }

    pub fn focus_hit(review: &Review, control: ReviewControl) -> Option<Hit> {
        match control {
            ReviewControl::Confirm => review.confirmable().map(Hit::ConfirmReview),
            ReviewControl::Mode(_) if review.submitted => None,
            ReviewControl::List => None,
            _ => Some(Hit::Review(control)),
        }
    }

    fn mode_label(locale: Locale, mode: RemovalMode) -> String {
        text(locale, TextKey::ReviewMode(mode))
    }

    pub fn paint(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        review: &Review,
        theme: Theme,
        pointer: Pointer,
    ) -> windows_core::Result<()> {
        let locale = model.locale;
        let hovered = pointer.point.and_then(|point| self.hit(review, point));
        gfx.styled(
            &text(locale, TextKey::Review),
            self.title,
            TextStyle::Title,
            theme.text,
        )?;
        gfx.text(
            &text(locale, TextKey::ReviewModeChoice),
            self.mode_label,
            theme.secondary,
        )?;
        for (control, rect, enabled) in self.controls(review) {
            let labels = match control {
                ReviewControl::Mode(mode) => &[format!(
                    "{}  {}",
                    if review.mode == mode { "●" } else { "○" },
                    Self::mode_label(locale, mode)
                )][..],
                ReviewControl::Back => &[text(locale, TextKey::ReviewBack)][..],
                ReviewControl::Confirm => &self.confirm_lines,
                ReviewControl::List => continue,
            };
            let hit = Self::focus_hit(review, control);
            let visual = hit.map_or(Visual::Disabled, |hit| {
                Visual::new(hit, enabled, hovered, pointer.pressed)
            });
            button_lines(
                gfx,
                rect,
                labels,
                theme,
                visual,
                model.focus_indicator(Focus::Review(control)),
                control == ReviewControl::Back,
            )?;
        }
        let message = if review.submitted {
            Some(TextKey::ReviewExecuting)
        } else if !review.prepared() {
            Some(TextKey::ReviewPreparing)
        } else {
            None
        };
        if let Some(message) = message {
            return gfx.text(
                &text(locale, message),
                line(self.notes, 3.0, LINE),
                theme.text,
            );
        }
        gfx.round(self.notes, 6.0, theme.surface);
        for (index, label) in self.note_lines.iter().enumerate() {
            gfx.text(
                label,
                line(
                    self.notes.inset(INSET, 0.0),
                    6.0 + NOTE_LINE * index as f32,
                    NOTE_LINE,
                ),
                theme.text,
            )?;
        }
        let label = if review.actions() == 0 {
            TextKey::ReviewEmpty
        } else {
            TextKey::ReviewList
        };
        gfx.text(&text(locale, label), self.list_label, theme.text)?;
        if review.scroll.total == 0 || self.limit == 0 {
            return Ok(());
        }
        let first = review.scroll.first;
        let rank = review.rank.clamp(first, first + u64::from(self.limit) - 1);
        let status = format!(
            "{} / {}  ·  {}",
            rank + 1,
            review.scroll.total,
            text(locale, TextKey::ReviewDetails)
        );
        gfx.styled(
            &status,
            self.list_label,
            TextStyle::Numeric,
            theme.secondary,
        )?;
        gfx.fill(self.body, theme.surface);
        for (slot, row) in review.rows().iter().take(self.limit as usize).enumerate() {
            let bounds = self.row(slot);
            let content = bounds.inset(12.0, 0.0);
            let focused = review.scroll.first + slot as u64 == review.rank
                && model.focus == Focus::Review(ReviewControl::List);
            if focused {
                let rim = focus_color(theme, theme.surface, theme.text);
                gfx.fill(bounds, rim);
                gfx.fill(bounds.inset(2.0, 2.0), theme.surface);
            }
            gfx.styled(
                &row.name,
                line(content, 4.0, LINE),
                TextStyle::Header,
                theme.text,
            )?;
            let action_top = if self.row_height >= ROW {
                gfx.text(&row.path, line(content, 21.0, LINE), theme.secondary)?;
                38.0
            } else {
                20.0
            };
            gfx.text(&row.action, line(content, action_top, LINE), theme.text)?;
            if self.row_height >= action_top + 2.0 * LINE {
                let details = if row.detail.is_empty() {
                    row.space.clone()
                } else {
                    format!("{}  ·  {}", row.space, row.detail)
                };
                gfx.text(
                    &details,
                    line(content, action_top + 17.0, LINE),
                    theme.secondary,
                )?;
            }
            gfx.fill(
                Rect::new(
                    bounds.left,
                    bounds.bottom - 1.0,
                    bounds.right,
                    bounds.bottom,
                ),
                theme.border,
            );
        }
        if review.rows().is_empty() {
            gfx.text(
                &text(locale, TextKey::ReviewPreparing),
                line(self.body.inset(12.0, 0.0), 7.0, LINE),
                theme.text,
            )?;
        }
        paint_scrollbar(gfx, &review.scroll, self.body, theme);
        Ok(())
    }

    pub fn access_nodes(
        &self,
        model: &Model,
        review: &Review,
        screen: impl Fn(Rect) -> AccessBounds,
    ) -> Vec<AccessNode> {
        let locale = model.locale;
        let heading = |index, name, bounds| {
            AccessNode::new(
                AccessId::Text(index),
                AccessKind::Text,
                name,
                screen(bounds),
            )
        };
        let mut nodes = vec![heading(0, text(locale, TextKey::Review), self.title)];
        nodes.push(AccessNode::new(
            AccessId::ReviewModes,
            AccessKind::Group,
            text(locale, TextKey::ReviewModeChoice),
            screen(Rect {
                bottom: self.modes[0].bottom,
                right: self.modes[1].right,
                ..self.mode_label
            }),
        ));
        for (control, rect, enabled) in self.controls(review) {
            let (id, kind, name) = match control {
                ReviewControl::Mode(mode) => (
                    AccessId::Control(Focus::Review(control)),
                    AccessKind::Radio,
                    Self::mode_label(locale, mode),
                ),
                ReviewControl::List => (
                    AccessId::ReviewList,
                    AccessKind::List,
                    text(locale, TextKey::ReviewList),
                ),
                ReviewControl::Back => (
                    AccessId::Control(Focus::Review(control)),
                    AccessKind::Button,
                    text(locale, TextKey::ReviewBack),
                ),
                ReviewControl::Confirm => (
                    review.id.map_or(
                        AccessId::Control(Focus::Review(control)),
                        AccessId::ReviewConfirm,
                    ),
                    AccessKind::Button,
                    self.confirm_label.clone(),
                ),
            };
            let mut node = AccessNode::new(id, kind, name, screen(rect));
            node.tab = Some(Focus::Review(control));
            node.enabled = enabled;
            node.current = control == ReviewControl::Mode(review.mode);
            if matches!(control, ReviewControl::Mode(_)) {
                node.parent = AccessId::ReviewModes;
            }
            if control == ReviewControl::List {
                node.detail = text(locale, TextKey::ReviewDetails);
            }
            nodes.push(node);
        }
        if let Some(data) = &review.data {
            nodes.push(heading(1, data.notes.join(" "), self.notes));
            if review.actions() == 0 {
                nodes.push(heading(
                    2,
                    text(locale, TextKey::ReviewEmpty),
                    self.list_label,
                ));
            }
            for (slot, row) in review.rows().iter().take(self.limit as usize).enumerate() {
                let rank = review.scroll.first + slot as u64;
                let description = row.description();
                let mut node = AccessNode::new(
                    AccessId::ReviewRow(review.id.unwrap(), rank),
                    AccessKind::Row,
                    [&row.name, &row.path, &description]
                        .into_iter()
                        .filter(|text| !text.is_empty())
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(" · "),
                    screen(self.row(slot)),
                );
                node.parent = AccessId::ReviewList;
                node.current = review.rank == rank;
                node.position = rank + 1;
                node.detail = [&row.path, &description]
                    .into_iter()
                    .filter(|text| !text.is_empty())
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" · ");
                nodes.push(node);
            }
        } else {
            nodes.push(heading(
                1,
                text(locale, TextKey::ReviewPreparing),
                self.notes,
            ));
        }
        nodes
    }
}
