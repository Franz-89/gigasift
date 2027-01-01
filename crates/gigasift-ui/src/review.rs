use std::sync::Arc;

use gigasift_app::{
    JournalPage, Phase, RowKey, RowMove, Viewport,
    removal::{FollowUp, RemovalMode, ResultPage, ResultSummary, ReviewId, ReviewKind, ReviewPage},
    text::{
        Locale, ReviewRowText, TextKey, result_figures, result_notes, result_title, review_row,
        review_summary, text,
    },
};

use crate::{
    chrome::{Emphasis, Hit, Pointer, Visual, button_lines, focus_color, line, wrap},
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
const BUTTON: f32 = 34.0;
/// Before what cannot be undone, so that the colour is not all that tells it.
const WARNING: &str = "⚠  ";
const GAP: f32 = 8.0;
const MODES: [RemovalMode; 2] = [RemovalMode::Recycle, RemovalMode::Zip];
const FOLLOW_UPS: [FollowUp; 2] = [FollowUp::FreeFromBin, FollowUp::DeleteSetAside];

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReviewControl {
    Mode(RemovalMode),
    List,
    Back,
    Confirm,
    Cancel,
    Close,
    /// Opens the list of a permanent action.
    FollowUp(FollowUp),
}

impl ReviewControl {
    pub(crate) fn order(self) -> u8 {
        match self {
            Self::Mode(RemovalMode::Recycle) => 0,
            Self::Mode(RemovalMode::Zip) => 1,
            Self::List => 2,
            Self::Back => 3,
            Self::Confirm => 4,
            Self::Cancel => 5,
            Self::Close => 6,
            Self::FollowUp(FollowUp::FreeFromBin) => 7,
            Self::FollowUp(FollowUp::DeleteSetAside) => 8,
        }
    }
}

pub(crate) struct ReviewInput {
    pub focus: Focus,
    pub confirm: Option<ReviewId>,
    pub work: Option<ReviewWork>,
    pub result: bool,
}

pub(crate) fn review_intent(key: Key, state: ReviewInput) -> Option<InputIntent> {
    use ReviewControl::*;
    let press = |control| InputIntent::Press(Focus::Review(control));
    if let Some(work) = state.work {
        return match key {
            Key::Escape | Key::Enter | Key::Space if work.stop.is_none() => Some(press(Cancel)),
            _ => None,
        };
    }
    if state.result {
        return match (key, state.focus) {
            (Key::Tab { backwards }, _) => Some(InputIntent::Tab { backwards }),
            (Key::Enter | Key::Space, Focus::Review(FollowUp(follow_up))) => {
                Some(press(FollowUp(follow_up)))
            }
            (Key::Enter | Key::Escape | Key::AltLeft, _) | (Key::Space, Focus::Review(Close)) => {
                Some(press(Close))
            }
            (Key::Space, Focus::Review(List)) => Some(InputIntent::ReviewDetails),
            (Key::Move(movement), Focus::Review(List)) => Some(InputIntent::Move(movement)),
            (Key::Refresh, _) => Some(InputIntent::Refresh),
            _ => None,
        };
    }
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
    result: Option<ResultSummary>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StopRequest {
    Cancel,
    Close,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ReviewWork {
    pub items: u64,
    pub stop: Option<StopRequest>,
}

#[derive(Clone)]
pub(crate) struct Review {
    pub kind: ReviewKind,
    pub return_focus: Focus,
    pub row_if_empty: Option<RowKey>,
    pub scroll: Scroll,
    pub rank: u64,
    pub work: Option<ReviewWork>,
    pub id: Option<ReviewId>,
    data: Option<ReviewData>,
    pending: Option<Viewport>,
    /// The result that offered this permanent action.
    pub behind: Option<Box<Review>>,
    journal: bool,
    /// The page it comes from proposes this action alone, so there is no choice of it.
    pub only_mode: bool,
}

impl Review {
    pub fn new(kind: ReviewKind, return_focus: Focus, row_if_empty: Option<RowKey>) -> Self {
        Self {
            kind,
            return_focus,
            row_if_empty,
            scroll: Scroll::default(),
            rank: 0,
            work: None,
            id: None,
            data: None,
            pending: None,
            behind: None,
            journal: false,
            only_mode: false,
        }
    }

    /// The journal of the operations, which is read and closed as a result is.
    pub fn journal(return_focus: Focus) -> Self {
        Self {
            journal: true,
            ..Self::new(RemovalMode::Recycle.into(), return_focus, None)
        }
    }

    pub fn is_journal(&self) -> bool {
        self.journal
    }

    pub fn forget_request(&mut self) {
        self.pending = None;
    }

    /// Lets the next page of a result replace all of it.
    pub fn renew(&mut self) {
        self.data = None;
    }

    pub fn summary(&self) -> Option<&ResultSummary> {
        self.data.as_ref()?.result.as_ref()
    }

    fn follow_up(&self) -> Option<FollowUp> {
        match self.kind {
            ReviewKind::FollowUp(follow_up) => Some(follow_up),
            ReviewKind::Remove(_) => None,
        }
    }

    /// Whether the user chooses what is done.
    fn has_modes(&self) -> bool {
        self.follow_up().is_none() && !self.only_mode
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

    pub fn result(&self) -> bool {
        self.journal || self.summary().is_some()
    }

    pub fn title(&self, locale: Locale) -> String {
        if self.journal {
            return text(locale, TextKey::Journal);
        }
        match (self.summary(), self.follow_up()) {
            (Some(summary), _) => result_title(locale, summary.title).into(),
            (None, Some(follow_up)) => text(locale, TextKey::FollowUpTitle(follow_up)),
            (None, None) => text(locale, TextKey::Review),
        }
    }

    pub fn refresh_notice(&self, model: &Model) -> Option<String> {
        if !self.result() || self.journal {
            return None;
        }
        let key = if model.view.result_refreshing {
            Some(TextKey::ResultRefreshing)
        } else if model.view.phase == Phase::Error {
            Some(TextKey::ResultRefreshFailed)
        } else {
            None
        };
        let notices = model.review_notice().into_iter();
        let notices: Vec<_> = notices
            .chain(key.map(|key| text(model.locale, key)))
            .collect();
        (!notices.is_empty()).then(|| notices.join(" "))
    }

    pub fn notice(&self, locale: Locale) -> String {
        if let Some(work) = self.work {
            text(
                locale,
                match work.stop {
                    None => TextKey::RemovalStage(self.kind),
                    Some(StopRequest::Cancel) => TextKey::RemovalStopping,
                    Some(StopRequest::Close) => TextKey::RemovalClosing,
                },
            )
        } else if let Some(data) = &self.data {
            data.notes.join(" ")
        } else {
            text(locale, TextKey::ReviewPreparing)
        }
    }

    fn back_label(&self) -> TextKey {
        match self.follow_up() {
            Some(_) => TextKey::FollowUpBack,
            None => TextKey::ReviewBack,
        }
    }

    fn shown(&self) -> bool {
        self.data
            .as_ref()
            .is_some_and(|data| data.shown == Some(self.viewport()))
    }

    pub fn confirmable(&self) -> Option<ReviewId> {
        (self.actions() > 0
            && !self.result()
            && self.scroll.limit > 0
            && self.work.is_none()
            && self.pending.is_none()
            && self.shown())
        .then_some(self.id)
        .flatten()
    }

    pub fn rows(&self) -> &[ReviewRowText] {
        if self.shown() && self.work.is_none() {
            &self.data.as_ref().unwrap().rows
        } else {
            &[]
        }
    }

    pub fn request(&mut self) -> Option<(ReviewId, Viewport)> {
        let id = self.id?;
        if self.data.is_none() || self.work.is_some() || self.pending.is_some() || self.shown() {
            return None;
        }
        let viewport = self.viewport();
        self.pending = Some(viewport);
        Some((id, viewport))
    }

    pub fn receive(&mut self, locale: Locale, page: ReviewPage) {
        if self.id != Some(page.id) || self.work.is_some() || self.result() {
            return;
        }
        self.data.get_or_insert_with(|| ReviewData {
            actions: page.actions,
            notes: review_summary(locale, page.kind, &page.summary),
            confirm: text(locale, TextKey::ReviewConfirm(page.kind, page.actions)),
            shown: None,
            rows: Arc::from([]),
            result: None,
        });
        self.receive_rows(
            page.first,
            page.total,
            page.rows.len(),
            page.rows.iter().map(|row| review_row(locale, row)),
        );
    }

    pub fn receive_journal(&mut self, locale: Locale, page: JournalPage) {
        if !self.journal || self.id != Some(page.id) {
            return;
        }
        let state = if page.failed {
            Some(TextKey::JournalUnreadable)
        } else {
            (page.total == 0).then_some(TextKey::JournalEmpty)
        };
        let damaged = (page.damaged > 0).then_some(TextKey::JournalDamaged(page.damaged));
        self.data.get_or_insert_with(|| ReviewData {
            actions: 0,
            notes: state
                .into_iter()
                .chain(damaged)
                .map(|key| text(locale, key))
                .collect(),
            confirm: String::new(),
            shown: None,
            rows: Arc::from([]),
            result: None,
        });
        self.receive_rows(
            page.first,
            page.total,
            page.rows.len(),
            page.rows.into_iter(),
        );
    }

    fn list_label(&self) -> TextKey {
        if self.journal {
            TextKey::JournalList
        } else if self.result() {
            TextKey::ResultList
        } else {
            TextKey::ReviewList
        }
    }

    pub fn receive_result(&mut self, locale: Locale, page: ResultPage) {
        if self.id != Some(page.id) {
            return;
        }
        if !self.result() {
            self.work = None;
            self.scroll = Scroll {
                limit: self.scroll.limit,
                ..Scroll::default()
            };
            self.rank = 0;
            self.pending = None;
            let notes = result_figures(locale, &page.summary)
                .into_iter()
                .chain(result_notes(locale, &page.summary))
                .collect();
            self.data = Some(ReviewData {
                actions: 0,
                notes,
                confirm: String::new(),
                shown: None,
                rows: Arc::from([]),
                result: Some(page.summary),
            });
        }
        self.receive_rows(
            page.first,
            page.total,
            page.rows.len(),
            page.rows.into_iter(),
        );
    }

    fn receive_rows(
        &mut self,
        first: u64,
        total: u64,
        count: usize,
        rows: impl Iterator<Item = ReviewRowText>,
    ) {
        self.pending = None;
        self.scroll.total = total;
        self.scroll.move_to(self.scroll.first);
        let viewport = self.viewport();
        if first == viewport.first && count as u64 == u64::from(viewport.limit).min(total - first) {
            let data = self.data.as_mut().unwrap();
            data.shown = Some(viewport);
            data.rows = rows.collect();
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
    follow_ups: Vec<(FollowUp, Rect, bool)>,
    refresh_lines: Option<(Vec<String>, Rect)>,
}

impl ReviewLayout {
    pub fn new(bounds: Rect, dpi: Dpi, model: &Model, review: &Review, measure: &mut Text) -> Self {
        let locale = model.locale;
        let result = review.result();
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
        let notes_top = if result || !review.has_modes() {
            title.bottom + 8.0
        } else {
            modes[0].bottom + 12.0
        };
        let notes = Rect::new(
            bounds.left,
            notes_top,
            bounds.right,
            if review.journal && review.prepared() && note_lines.is_empty() {
                notes_top
            } else {
                notes_top + 12.0 + note_lines.len() as f32 * NOTE_LINE
            },
        );
        let confirm_label = review.data.as_ref().map_or_else(
            || text(locale, TextKey::ReviewConfirmPending(review.kind)),
            |data| data.confirm.clone(),
        );
        let mut button_width = |label: &str| {
            let width = measure.styled_width(label, TextStyle::Center) + 32.0;
            width.min(bounds.width()).ceil()
        };
        let back_width = match review.follow_up() {
            Some(_) => button_width(&text(locale, TextKey::FollowUpBack)),
            None => 100.0,
        };
        // Side by side with the button that closes, on more lines where there is no room.
        let mut follow_ups = Vec::new();
        let (mut left, mut lines) = (bounds.left + back_width + GAP, 1);
        for follow_up in FOLLOW_UPS {
            let count = review.summary().map_or(0, |summary| match follow_up {
                FollowUp::FreeFromBin => summary.can_free,
                FollowUp::DeleteSetAside => summary.can_delete,
            });
            if count == 0 {
                continue;
            }
            let width = button_width(&text(locale, TextKey::FollowUp(follow_up)));
            if left + width > bounds.right {
                (left, lines) = (bounds.left, lines + 1);
            }
            let top = (lines - 1) as f32 * (BUTTON + GAP);
            let rect = Rect::new(left, top, left + width, top + BUTTON);
            follow_ups.push((follow_up, rect, model.can_follow_up(follow_up)));
            left += width + GAP;
        }
        let more_lines = (lines - 1) as f32 * (BUTTON + GAP);
        let mark = if review.follow_up().is_some() {
            WARNING
        } else {
            ""
        };
        let marked = format!("{mark}{confirm_label}");
        let confirm_width = button_width(&marked).min(bounds.width() - back_width - 12.0);
        let confirm_lines = wrap(&marked, confirm_width - 16.0, |part| {
            measure.styled_width(part, TextStyle::Center)
        });
        let button_height = (14.0 + confirm_lines.len() as f32 * LINE).max(BUTTON);
        let bottom = bounds.bottom - more_lines;
        let back = Rect::new(
            bounds.left,
            bottom - button_height,
            bounds.left + back_width,
            bottom,
        );
        for (_, rect, _) in &mut follow_ups {
            rect.top += back.top;
            rect.bottom += back.top;
        }
        let confirm = Rect::new(
            bounds.right - confirm_width,
            back.top,
            bounds.right,
            back.bottom,
        );
        let refresh_lines = review.refresh_notice(model).map(|notice| {
            let lines = wrap(&notice, bounds.width(), |part| measure.width(part));
            let rect = line(
                bounds,
                notes.bottom + 5.0 - bounds.top,
                lines.len() as f32 * LINE,
            );
            (lines, rect)
        });
        let heading_bottom = refresh_lines
            .as_ref()
            .map_or(notes.bottom, |(_, rect)| rect.bottom);
        let list_label = line(bounds, heading_bottom + 8.0 - bounds.top, LINE);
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
            follow_ups,
            refresh_lines,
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

    fn controls(&self, review: &Review) -> Vec<(ReviewControl, Rect, bool)> {
        let idle = review.work.is_none();
        let list = (
            ReviewControl::List,
            self.body,
            review.scroll.total > 0 && self.limit > 0 && idle,
        );
        if review.result() {
            let follow_ups = self.follow_ups.iter().map(|&(follow_up, rect, enabled)| {
                (ReviewControl::FollowUp(follow_up), rect, enabled)
            });
            return [list, (ReviewControl::Close, self.back, true)]
                .into_iter()
                .chain(follow_ups)
                .collect();
        }
        let modes = MODES
            .into_iter()
            .zip(self.modes)
            .filter(|_| review.has_modes())
            .map(|(mode, rect)| (ReviewControl::Mode(mode), rect, idle));
        let confirm = review.confirmable().is_some();
        modes
            .chain([
                list,
                (ReviewControl::Back, self.back, true),
                (ReviewControl::Confirm, self.confirm, confirm),
            ])
            .collect()
    }

    pub fn focus_order(&self, review: &Review) -> Vec<Focus> {
        if let Some(work) = review.work {
            return work
                .stop
                .is_none()
                .then_some(Focus::Review(ReviewControl::Cancel))
                .into_iter()
                .collect();
        }
        self.controls(review)
            .into_iter()
            .filter(|(_, _, enabled)| *enabled)
            .map(|(control, _, _)| Focus::Review(control))
            .collect()
    }

    pub fn hit(&self, review: &Review, point: Point) -> Option<Hit> {
        if review.work.is_some() {
            return self
                .cancel_button()
                .contains(point)
                .then(|| Self::focus_hit(review, ReviewControl::Cancel))
                .flatten();
        }
        self.controls(review)
            .into_iter()
            .find(|(control, rect, enabled)| {
                *enabled && *control != ReviewControl::List && rect.contains(point)
            })
            .and_then(|(control, _, _)| Self::focus_hit(review, control))
    }

    pub fn focus_hit(review: &Review, control: ReviewControl) -> Option<Hit> {
        if let Some(work) = review.work {
            return (control == ReviewControl::Cancel && work.stop.is_none())
                .then_some(Hit::Review(control));
        }
        if review.result() {
            return matches!(control, ReviewControl::Close | ReviewControl::FollowUp(_))
                .then_some(Hit::Review(control));
        }
        match control {
            ReviewControl::Confirm => review.confirmable().map(Hit::ConfirmReview),
            ReviewControl::List
            | ReviewControl::Cancel
            | ReviewControl::Close
            | ReviewControl::FollowUp(_) => None,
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
        if let Some(work) = review.work {
            let count = text(locale, TextKey::RemovalCount(work.items, review.actions()));
            let label = review.notice(locale);
            let area = self.work_area();
            let heading = line(area, 20.0, 40.0);
            let count_line = line(area, 72.0, 22.0);
            let bar = line(area, 105.0, 6.0);
            gfx.styled(&label, heading, TextStyle::Title, theme.text)?;
            gfx.text(&count, count_line, theme.text)?;
            gfx.fill(bar, theme.surface);
            let fraction = work.items.min(review.actions()) as f32 / review.actions().max(1) as f32;
            gfx.fill(
                Rect {
                    right: bar.left + bar.width() * fraction,
                    ..bar
                },
                theme.accent,
            );
            gfx.text(
                &text(locale, TextKey::RemovalKeepsChanges),
                line(area, 126.0, 30.0),
                theme.secondary,
            )?;
            let control = ReviewControl::Cancel;
            let hit = Hit::Review(control);
            return button_lines(
                gfx,
                self.cancel_button(),
                &[text(locale, TextKey::Cancel)],
                theme,
                Visual::new(hit, work.stop.is_none(), hovered, pointer.pressed),
                model.focus_indicator(Focus::Review(control)) && work.stop.is_none(),
                if work.stop.is_none() {
                    Emphasis::Default
                } else {
                    Emphasis::Plain
                },
            );
        }
        gfx.styled(
            &review.title(locale),
            self.title,
            TextStyle::Title,
            theme.text,
        )?;
        if !review.result() && review.has_modes() {
            gfx.text(
                &text(locale, TextKey::ReviewModeChoice),
                self.mode_label,
                theme.secondary,
            )?;
        }
        for (control, rect, enabled) in self.controls(review) {
            let labels = match control {
                ReviewControl::Mode(mode) => &[format!(
                    "{}  {}",
                    if review.kind == mode.into() {
                        "●"
                    } else {
                        "○"
                    },
                    Self::mode_label(locale, mode)
                )][..],
                ReviewControl::Back => &[text(locale, review.back_label())][..],
                ReviewControl::FollowUp(follow_up) => {
                    &[text(locale, TextKey::FollowUp(follow_up))][..]
                }
                ReviewControl::Close => &[text(locale, TextKey::ResultClose)][..],
                ReviewControl::Confirm => &self.confirm_lines,
                ReviewControl::List | ReviewControl::Cancel => continue,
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
                match control {
                    ReviewControl::Back | ReviewControl::Close => Emphasis::Default,
                    ReviewControl::Confirm if review.follow_up().is_some() => Emphasis::Danger,
                    _ => Emphasis::Plain,
                },
            )?;
        }
        let message = if !review.prepared() {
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
        if let Some((lines, rect)) = &self.refresh_lines {
            for (index, label) in lines.iter().enumerate() {
                gfx.text(
                    label,
                    line(*rect, index as f32 * LINE, LINE),
                    theme.secondary,
                )?;
            }
        }
        let label = if !review.result() && review.actions() == 0 {
            TextKey::ReviewEmpty
        } else {
            review.list_label()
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
                let details = if row.space.is_empty() {
                    row.detail.clone()
                } else if row.detail.is_empty() {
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
                &text(
                    locale,
                    if review.result() {
                        TextKey::LoadingRows
                    } else {
                        TextKey::ReviewPreparing
                    },
                ),
                line(self.body.inset(12.0, 0.0), 7.0, LINE),
                theme.text,
            )?;
        }
        paint_scrollbar(gfx, &review.scroll, self.body, theme);
        Ok(())
    }

    fn work_area(&self) -> Rect {
        let width = self.title.width().min(560.0);
        let left = self.title.left + (self.title.width() - width) / 2.0;
        let top = self.title.top + ((self.back.bottom - self.title.top - 218.0) / 2.0).max(0.0);
        Rect::new(left, top, left + width, top + 218.0)
    }

    fn cancel_button(&self) -> Rect {
        let area = self.work_area();
        line(
            Rect {
                right: area.left + 100.0,
                ..area
            },
            174.0,
            34.0,
        )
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
        if let Some(work) = review.work {
            let area = self.work_area();
            let mut progress = AccessNode::new(
                AccessId::RemovalProgress,
                AccessKind::Progress,
                review.notice(locale),
                screen(line(area, 20.0, 91.0)),
            );
            progress.detail = text(locale, TextKey::RemovalCount(work.items, review.actions()));
            let focus = Focus::Review(ReviewControl::Cancel);
            let mut cancel = AccessNode::new(
                AccessId::Control(focus),
                AccessKind::Button,
                text(locale, TextKey::Cancel),
                screen(self.cancel_button()),
            );
            cancel.enabled = work.stop.is_none();
            cancel.tab = cancel.enabled.then_some(focus);
            return vec![
                progress,
                heading(
                    1,
                    text(locale, TextKey::RemovalKeepsChanges),
                    line(area, 126.0, 30.0),
                ),
                cancel,
            ];
        }
        let result = review.result();
        let mut title = heading(0, review.title(locale), self.title);
        if result {
            title.id = AccessId::RemovalResult(review.id.unwrap());
            title.detail = review.notice(locale);
        }
        let mut nodes = vec![title];
        if !result && review.has_modes() {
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
        }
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
                    text(locale, review.list_label()),
                ),
                ReviewControl::Back => (
                    AccessId::Control(Focus::Review(control)),
                    AccessKind::Button,
                    text(locale, review.back_label()),
                ),
                ReviewControl::Close => (
                    AccessId::ResultClose(review.id.unwrap()),
                    AccessKind::Button,
                    text(locale, TextKey::ResultClose),
                ),
                ReviewControl::FollowUp(follow_up) => (
                    AccessId::Control(Focus::Review(control)),
                    AccessKind::Button,
                    text(locale, TextKey::FollowUp(follow_up)),
                ),
                ReviewControl::Cancel => continue,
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
            node.current =
                matches!(control, ReviewControl::Mode(mode) if review.kind == mode.into());
            if matches!(control, ReviewControl::Mode(_)) {
                node.parent = AccessId::ReviewModes;
            }
            if control == ReviewControl::List {
                node.detail = text(locale, TextKey::ReviewDetails);
            }
            nodes.push(node);
        }
        if let Some(data) = &review.data {
            if !data.notes.is_empty() {
                nodes.push(heading(1, data.notes.join(" "), self.notes));
            }
            if let Some((lines, rect)) = &self.refresh_lines {
                nodes.push(heading(3, lines.join(" "), *rect));
            }
            if !result && review.actions() == 0 {
                nodes.push(heading(
                    2,
                    text(locale, TextKey::ReviewEmpty),
                    self.list_label,
                ));
            }
            for (slot, row) in review.rows().iter().take(self.limit as usize).enumerate() {
                let rank = review.scroll.first + slot as u64;
                let description = row.description();
                let id = review.id.unwrap();
                let mut node = AccessNode::new(
                    if result {
                        AccessId::ResultRow(id, rank)
                    } else {
                        AccessId::ReviewRow(id, rank)
                    },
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
