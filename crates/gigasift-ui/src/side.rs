//! The pages beside the folders: a list, with the text of its current row below.

use std::collections::HashMap;

use gigasift_app::{
    CheckState, RowKey, RowMove, Viewport,
    duplicates::{CopyId, DuplicatesId},
    programs::ProgramColumn,
    shrink::Way,
    suggest::SuggestId,
    text::{
        DupeNote, MapNote, ProgramNote, SettingsNote, ShrinkNote, SuggestNote, TextKey, find_in,
        text,
    },
};

use crate::{
    chrome::{Hit, Visual, button, focus_color, line, panel, wrap},
    duplicates,
    gfx::{Graphics, Icon, Text, TextStyle},
    grid::{Scroll, chevron, paint_check, paint_scrollbar},
    input::{Focus, InputIntent},
    metrics::{Dpi, Point, Rect},
    model::Model,
    programs, suggestions,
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
const DATE_COLUMN: f32 = 116.0;
const HEADER: f32 = 30.0;
const SORT_MARK: f32 = 14.0;
/// A narrower page has no room for the columns of the dates.
const LEAST_WITH_DATES: f32 = 640.0;
const TRACK: f32 = 12.0;
/// So that the list does not move at each step for texts of the usual length.
const LEAST_DETAIL: usize = 4;
const PICTURE: f32 = 180.0;
/// A narrower page has no room for a picture beside the text.
const LEAST_WITH_PICTURE: f32 = 560.0;

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Folders,
    Map,
    Suggestions,
    Duplicates,
    Programs,
}

impl Tab {
    pub(crate) const ALL: [Self; 5] = [
        Self::Folders,
        Self::Map,
        Self::Suggestions,
        Self::Duplicates,
        Self::Programs,
    ];

    pub(crate) fn label(self) -> TextKey {
        match self {
            Self::Folders => TextKey::Folders,
            Self::Map => TextKey::Map(MapNote::Tab),
            Self::Suggestions => TextKey::Suggest(SuggestNote::Tab),
            Self::Duplicates => TextKey::Dupes(DupeNote::Tab),
            Self::Programs => TextKey::Programs(ProgramNote::Tab),
        }
    }
}

/// The search that a list is of.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum PageId {
    Suggestions(SuggestId),
    Duplicates(DuplicatesId),
    /// Another one for each order and search.
    Programs(u64),
}

impl PageId {
    /// The page, and the number of the search among those of its kind.
    pub(crate) fn serial(self) -> (i32, u64) {
        match self {
            Self::Suggestions(id) => (0, id.serial()),
            Self::Duplicates(id) => (1, id.serial()),
            Self::Programs(serial) => (2, serial),
        }
    }
}

/// Rows of what a search found, as the session gives them.
pub(crate) trait SidePage {
    type Row: Clone;

    /// The row to begin from.
    const START: u64;

    fn id(&self) -> PageId;
    fn first(&self) -> u64;
    fn total(&self) -> u64;
    fn rows(&self) -> &[Self::Row];

    /// A row that holds the first one, if it is not among the rows.
    fn above(&self) -> Option<&Self::Row> {
        None
    }

    /// The index of a row that holds others.
    fn group(row: &Self::Row) -> Option<u32>;

    /// Whether two rows are of the same thing. Only lists that grow above their current row
    /// need to tell.
    fn is_same(_: &Self::Row, _: &Self::Row) -> bool {
        true
    }

    fn row_at(&self, rank: u64) -> Option<&Self::Row> {
        let slot = usize::try_from(rank.checked_sub(self.first())?).ok()?;
        self.rows().get(slot)
    }
}

/// Where a list is and what was last seen of it.
#[derive(Clone)]
pub(crate) struct SideList<P: SidePage> {
    pub scroll: Scroll,
    pub current: u64,
    id: Option<PageId>,
    pending: bool,
    /// The row of `current`, also while it is scrolled out of sight.
    pub detail: Option<P::Row>,
    /// By their index, for the rows inside those that are open.
    pub groups: HashMap<u32, P::Row>,
}

impl<P: SidePage> Default for SideList<P> {
    fn default() -> Self {
        Self {
            scroll: Scroll::default(),
            current: P::START,
            id: None,
            pending: false,
            detail: None,
            groups: HashMap::new(),
        }
    }
}

impl<P: SidePage> SideList<P> {
    /// Returns whether it is the first page of a search.
    pub fn receive(&mut self, page: &P) -> bool {
        let first = self.id != Some(page.id());
        if first {
            *self = Self {
                scroll: Scroll {
                    limit: self.scroll.limit,
                    ..Scroll::default()
                },
                id: Some(page.id()),
                ..Self::default()
            };
        }
        self.pending = false;
        self.scroll.total = page.total();
        self.scroll.move_to(self.scroll.first);
        self.current = self.current.min(page.total().saturating_sub(1));
        self.follow_current(page);
        for row in page.rows().iter().chain(page.above()) {
            if let Some(index) = P::group(row) {
                self.groups.insert(index, row.clone());
            }
        }
        self.keep_detail(page);
        first
    }

    /// Keeps to the current row if others came or went above it.
    fn follow_current(&mut self, page: &P) {
        let (Some(was), Some(now)) = (&self.detail, page.row_at(self.current)) else {
            return;
        };
        if !P::is_same(was, now)
            && let Some(slot) = page.rows().iter().position(|row| P::is_same(was, row))
        {
            self.current = page.first() + slot as u64;
        }
    }

    /// Makes the row current where the page has changed under it.
    pub fn stay_at(&mut self, page: &P, rank: u64) {
        let limit = u64::from(self.scroll.limit);
        let seen = (self.scroll.first..self.scroll.first + limit).contains(&self.current);
        self.current = rank.min(page.total().saturating_sub(1));
        self.detail = page.row_at(self.current).cloned();
        // The heading above the first one is worth seeing too.
        if self.current <= 1 && seen {
            self.scroll.move_to(0);
        } else if seen {
            self.reveal();
        }
    }

    fn keep_detail(&mut self, page: &P) {
        if let Some(row) = page.row_at(self.current) {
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

    pub fn resize(&mut self, limit: u16) {
        let old = u64::from(self.scroll.limit);
        let seen = (self.scroll.first..self.scroll.first + old).contains(&self.current);
        self.scroll.limit = limit;
        self.scroll.move_to(self.scroll.first);
        if seen {
            self.reveal();
        } else if old == 0 && self.current == 1 && limit > 1 {
            // Back in view, with the heading above it.
            self.scroll.move_to(0);
        }
    }

    fn reveal(&mut self) {
        let limit = u64::from(self.scroll.limit.max(1));
        let least = self.current.saturating_sub(limit - 1);
        self.scroll
            .move_to(self.scroll.first.clamp(least, self.current));
    }
}

/// What can be done to a list of any page, with what is shown of it.
pub(crate) trait Side {
    fn request(&mut self) -> Option<(PageId, Viewport)>;
    fn navigate(&mut self, movement: RowMove);
    /// Makes the row current. Fails if the list is of another search.
    fn choose(&mut self, id: PageId, rank: u64) -> bool;
}

impl<P: SidePage> Side for (&mut SideList<P>, &P) {
    fn request(&mut self) -> Option<(PageId, Viewport)> {
        let (list, page) = self;
        let viewport = list.viewport();
        let needed = (page.total().saturating_sub(viewport.first)).min(viewport.limit.into());
        let has_all = page.first() == viewport.first && page.rows().len() as u64 >= needed;
        if list.pending || has_all {
            return None;
        }
        list.pending = true;
        Some((page.id(), viewport))
    }

    fn navigate(&mut self, movement: RowMove) {
        let (list, page) = self;
        let limit = u64::from(list.scroll.limit.max(1));
        let last = page.total().saturating_sub(1);
        let rank = match movement {
            RowMove::Up => list.current.saturating_sub(1),
            RowMove::Down => list.current + 1,
            RowMove::PageUp => list.current.saturating_sub(limit),
            RowMove::PageDown => list.current + limit,
            RowMove::Home => 0,
            RowMove::End => last,
            RowMove::Left | RowMove::Right => return,
        };
        list.current = rank.min(last);
        list.keep_detail(page);
        list.reveal();
    }

    fn choose(&mut self, id: PageId, rank: u64) -> bool {
        let (list, page) = self;
        if page.id() != id || rank >= page.total() {
            return false;
        }
        list.current = rank;
        list.keep_detail(page);
        list.reveal();
        true
    }
}

/// A row as it is drawn and read aloud.
pub(crate) struct SideRow {
    pub name: String,
    pub below: String,
    pub size: String,
    pub heading: bool,
    /// From one, as in a tree.
    pub level: u32,
    pub open: Option<bool>,
    pub check: CheckState,
    /// Why it cannot be checked now.
    pub blocked: Option<String>,
    pub icon: Option<Icon>,
    /// In columns of their own, where there is room.
    pub dates: Option<[String; 2]>,
}

impl SideRow {
    fn indent(&self) -> f32 {
        if self.heading || self.open.is_some() {
            0.0
        } else {
            ARROW
        }
    }

    /// Why a click on its box does nothing.
    fn refusal(&self) -> Option<&String> {
        match &self.check {
            CheckState::Covered(message) => Some(message),
            _ => self.blocked.as_ref(),
        }
    }
}

/// What the buttons of the pages do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SideAction {
    Stop,
    Suggest,
    Zip(SuggestId, u32),
    RecycleBin,
    /// In all that was scanned, or in one folder.
    Find(Option<RowKey>),
    Others {
        id: DuplicatesId,
        group: u32,
        clear: bool,
    },
    NewSearch,
    ToResults,
    /// An item of a suggestion.
    Ignore {
        id: SuggestId,
        index: u32,
        item: u32,
    },
    /// Reads the programs again.
    List,
    Sort(ProgramColumn),
    /// Shows or hides them.
    Components(bool),
    OpenFolder,
    OpenSettings,
    AskUninstall,
    KeepProgram,
    Uninstall,
    StopWaiting,
    CloseRemoval,
    /// Opens the page of the programs.
    ShowPrograms,
    /// Reviews the folders that a program left.
    ReviewLeft,
    /// Asks about the folder of the current program.
    Shrink(Way),
    /// Asks about one of the folders that a search found worth compressing, or about all.
    ShrinkAdvised(SuggestId, Option<u32>),
}

impl SideAction {
    pub fn label(self, model: &Model) -> String {
        let key = match self {
            Self::Stop => TextKey::Cancel,
            Self::Suggest => TextKey::Suggest(SuggestNote::Again),
            Self::Zip(..) => TextKey::Suggest(SuggestNote::CreateZip),
            Self::RecycleBin => TextKey::Suggest(SuggestNote::OpenRecycleBin),
            Self::Find(None) => TextKey::Dupes(DupeNote::FindAll),
            Self::Find(Some(_)) => {
                let name = model.folder.as_ref().map_or("", |(_, name)| name.as_str());
                return find_in(model.locale, name);
            }
            Self::Others { clear: true, .. } => TextKey::Dupes(DupeNote::ClearCopies),
            Self::Others { .. } => TextKey::Dupes(DupeNote::SelectOthers),
            Self::NewSearch => TextKey::Dupes(DupeNote::NewSearch),
            Self::ToResults => TextKey::Dupes(DupeNote::ToResults),
            Self::List => TextKey::Programs(ProgramNote::Again),
            Self::Sort(column) => programs::column_note(column),
            Self::Components(true) => TextKey::Programs(ProgramNote::ShowComponents),
            Self::Components(false) => TextKey::Programs(ProgramNote::HideComponents),
            Self::OpenFolder => TextKey::Programs(ProgramNote::OpenFolder),
            Self::OpenSettings => TextKey::Programs(ProgramNote::OpenSettings),
            Self::AskUninstall => TextKey::Programs(ProgramNote::Uninstall),
            Self::KeepProgram => TextKey::Cancel,
            Self::Uninstall => TextKey::Programs(ProgramNote::UninstallNow),
            Self::StopWaiting => TextKey::Programs(ProgramNote::StopWaiting),
            Self::ShowPrograms => TextKey::Programs(ProgramNote::ShowPrograms),
            Self::ReviewLeft => TextKey::Programs(ProgramNote::ShowInReview),
            Self::CloseRemoval => TextKey::Programs(ProgramNote::Close),
            Self::Shrink(way) => TextKey::Shrink(ShrinkNote::Ask(way)),
            Self::ShrinkAdvised(_, None) => TextKey::Shrink(ShrinkNote::AskAll),
            Self::ShrinkAdvised(..) => TextKey::Shrink(ShrinkNote::Ask(Way::Compress)),
            Self::Ignore { .. } => TextKey::Settings(SettingsNote::AlwaysIgnore),
        };
        text(model.locale, key)
    }
}

/// What a page says besides its rows.
#[derive(Default)]
pub(crate) struct SideText {
    /// Stands in place of the list. The first of several lines is its title.
    pub note: Option<String>,
    pub title: String,
    pub paragraphs: Vec<String>,
    /// What is done by each button, and whether it can be now.
    pub actions: Vec<(SideAction, bool)>,
    /// Stands in place of a picture of the current row, on the page that shows pictures.
    pub kind: Option<String>,
    /// The list has columns, with a header to sort them.
    pub columns: bool,
}

fn side_text(model: &Model) -> SideText {
    match model.shown_tab() {
        Tab::Folders | Tab::Map => SideText::default(),
        Tab::Suggestions => suggestions::side_text(model),
        Tab::Duplicates => duplicates::side_text(model),
        Tab::Programs => programs::side_text(model),
    }
}

/// With the dates in their columns, or else within the text.
fn side_rows(model: &Model, dates: bool) -> Option<(PageId, u64, Vec<SideRow>)> {
    match model.shown_tab() {
        Tab::Folders | Tab::Map => None,
        Tab::Suggestions => {
            let page = model.suggestion_page()?;
            let rows = page
                .rows
                .iter()
                .map(|row| suggestions::side_row(model, row));
            Some((page.id(), page.first, rows.collect()))
        }
        Tab::Duplicates => {
            let page = model.duplicates_page()?;
            let rows = page.rows.iter().map(|row| duplicates::side_row(model, row));
            Some((page.id(), page.first, rows.collect()))
        }
        Tab::Programs => {
            let page = &model.programs.page;
            let scroll = &model.programs.list.scroll;
            let rows = page.rows.iter().skip(scroll.first as usize);
            let rows = rows.take(scroll.limit.into());
            let rows = rows.map(|row| {
                let mut shown = programs::side_row(model, row);
                if !dates {
                    programs::without_dates(model, row, &mut shown);
                }
                shown
            });
            Some((page.id(), scroll.first, rows.collect()))
        }
    }
}

/// Its place in the list, where it is drawn and what it says.
type Placed = (u64, Rect, SideRow);

#[derive(Clone)]
pub(crate) struct SideButton {
    pub action: SideAction,
    pub rect: Rect,
    pub enabled: bool,
}

#[derive(Clone)]
pub(crate) struct SideLayout {
    pub body: Rect,
    /// Above the list, if it has columns.
    header: Option<Rect>,
    /// There is room for the columns of the dates.
    dates: bool,
    row_height: f32,
    pub limit: u16,
    detail: Rect,
    title: String,
    lines: Vec<String>,
    /// All of the text, if not all of it fits.
    clipped: Option<String>,
    note: Option<(Rect, Vec<String>)>,
    /// How many lines of the note are its title.
    titled: usize,
    pub buttons: Vec<SideButton>,
    picture: Option<(Rect, String)>,
    /// The most pixels of a picture.
    picture_size: (u32, u32),
}

impl SideLayout {
    pub fn new(bounds: Rect, dpi: Dpi, model: &Model, measure: &mut Text) -> Self {
        let words = side_text(model);
        let inner = bounds.inset(INSET, 0.0);
        let widths: Vec<f32> = words
            .actions
            .iter()
            .map(|(action, _)| {
                let label = action.label(model);
                let width = measure.styled_width(&label, TextStyle::Center).ceil() + 24.0;
                width.min(inner.width())
            })
            .collect();
        let row_px = dpi.pixels(ROW).max(1);
        let mut layout = Self {
            body: Rect {
                bottom: bounds.top,
                ..bounds
            },
            header: None,
            dates: false,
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
            titled: 0,
            buttons: Vec::new(),
            picture: None,
            picture_size: (0, 0),
        };
        if let Some(note) = &words.note {
            let (title, rest) = note.split_once('\n').unwrap_or(("", note));
            let mut lines = wrap(title, inner.width(), |text| {
                measure.styled_width(text, TextStyle::Header)
            });
            layout.titled = lines.len();
            for text in rest.split('\n') {
                lines.extend(wrap(text, inner.width(), |text| measure.width(text)));
            }
            let top = bounds.top + INSET + lines.len() as f32 * LINE;
            layout.buttons = flow(&words.actions, &widths, Rect { top, ..inner });
            let bottom = layout.buttons.last().map_or(top, |last| last.rect.bottom);
            let rect = Rect {
                bottom: bottom + INSET,
                ..bounds
            };
            layout.note = Some((rect, lines));
            return layout;
        }
        let pictured = words.kind.is_some() && inner.width() >= LEAST_WITH_PICTURE;
        let beside = if pictured { PICTURE + INSET } else { 0.0 };
        let text_width = inner.width() - beside;
        let lines: Vec<_> = words
            .paragraphs
            .iter()
            .flat_map(|text| wrap(text, text_width, |text| measure.width(text)))
            .collect();
        let places = flow_right(&widths, inner);
        let buttons_height = places.first().map_or(0.0, |first| inner.bottom - first.top);
        let fixed = TITLE + 2.0 * GAP + buttons_height;
        let most = ((bounds.height() * 0.6 - fixed) / LINE).floor().max(1.0) as usize;
        let shown = lines.len().max(LEAST_DETAIL).min(most);
        let height = fixed + shown as f32 * LINE;
        layout.detail = Rect {
            top: (bounds.bottom - height).max(bounds.top),
            ..bounds
        };
        layout.clipped = (lines.len() > shown).then(|| words.paragraphs.join("\n"));
        layout.lines = lines;
        layout.lines.truncate(shown);
        layout.title = words.title;
        if let Some(kind) = words.kind.filter(|_| pictured) {
            let area = layout.detail.inset(INSET, GAP);
            let rect = Rect {
                right: area.left + PICTURE,
                ..area
            };
            let pixels = |length| dpi.pixels(length - 2.0).max(1) as u32;
            layout.picture_size = (pixels(rect.width()), pixels(rect.height()));
            layout.picture = Some((rect, kind));
        }
        let buttons = words.actions.iter().zip(places);
        let buttons = buttons.map(|(&(action, enabled), rect)| SideButton {
            action,
            rect,
            enabled,
        });
        layout.buttons = buttons.collect();
        let mut list = bounds;
        if words.columns {
            let header = line(bounds, 0.0, HEADER);
            list.top = header.bottom;
            layout.dates = bounds.width() >= LEAST_WITH_DATES;
            layout.header = Some(header);
            layout.add_columns(header);
        }
        let top = dpi.pixels(list.top);
        let space = (dpi.pixels(layout.detail.top - GAP) - top).max(0);
        layout.limit = (space / row_px).min(256) as u16;
        layout.body.top = dpi.dips(top);
        layout.body.bottom = dpi.dips(top + i32::from(layout.limit) * row_px);
        layout
    }

    /// They come after the buttons, whose places do not change with the width.
    fn add_columns(&mut self, header: Rect) {
        let mut right = header.right - TRACK;
        let mut add = |column, width: Option<f32>| {
            let left = width.map_or(header.left, |width| right - width);
            self.buttons.push(SideButton {
                action: SideAction::Sort(column),
                rect: Rect::new(left, header.top, right, header.bottom),
                enabled: true,
            });
            right = left;
        };
        add(ProgramColumn::Space, Some(SIZE_COLUMN));
        if self.dates {
            add(ProgramColumn::Installed, Some(DATE_COLUMN));
            add(ProgramColumn::LastUsed, Some(DATE_COLUMN));
        }
        add(ProgramColumn::Name, None);
        let columns = if self.dates { 4 } else { 2 };
        let first = self.buttons.len() - columns;
        self.buttons[first..].reverse();
    }

    /// The copy to show a picture of, and how large it can be.
    pub fn preview(&self, model: &Model) -> Option<(CopyId, (u32, u32))> {
        self.picture.as_ref()?;
        Some((duplicates::current_copy(model)?, self.picture_size))
    }

    /// The button that holds this focus, if it can be pressed.
    pub fn action(&self, index: u8) -> Option<SideAction> {
        let button = self.buttons.get(usize::from(index))?;
        button.enabled.then_some(button.action)
    }

    /// The buttons that can be pressed.
    pub fn controls(&self) -> impl Iterator<Item = Focus> {
        let buttons = self.buttons.iter().zip(0..);
        buttons
            .filter(|(button, _)| button.enabled)
            .map(|(_, index)| Focus::SideAction(index))
    }

    pub fn hit(&self, point: Point) -> Option<(Focus, SideAction)> {
        let mut buttons = self.buttons.iter().zip(0..);
        let (button, index) =
            buttons.find(|(button, _)| button.enabled && button.rect.contains(point))?;
        Some((Focus::SideAction(index), button.action))
    }

    fn row(&self, slot: usize) -> Rect {
        let row = line(self.body, slot as f32 * self.row_height, self.row_height);
        Rect {
            right: row.right - TRACK,
            ..row
        }
    }

    fn checkbox(rect: Rect, row: &SideRow) -> Rect {
        let left = rect.left + (CHECK_COLUMN - CHECK) / 2.0 + row.indent();
        let top = rect.top + (rect.height() - CHECK) / 2.0;
        Rect::new(left, top, left + CHECK, top + CHECK)
    }

    fn arrow(rect: Rect) -> Rect {
        let left = rect.left + CHECK_COLUMN;
        Rect::new(left, rect.top, left + ARROW, rect.bottom)
    }

    fn name_cell(rect: Rect, row: &SideRow) -> Rect {
        let left = if row.heading {
            rect.left + 10.0
        } else if row.icon.is_some() {
            rect.left + CHECK_COLUMN + 6.0
        } else {
            rect.left + CHECK_COLUMN + ARROW + 3.0
        };
        let dates = row.dates.as_ref().map_or(0.0, |_| 2.0 * DATE_COLUMN);
        let right = rect.right - SIZE_COLUMN - dates;
        Rect::new(left, rect.top, right.max(left), rect.bottom)
    }

    fn rows(&self, model: &Model) -> Option<(PageId, Vec<Placed>)> {
        let (id, first, rows) = side_rows(model, self.dates).filter(|_| self.note.is_none())?;
        let rows = rows.into_iter().take(self.limit.into()).enumerate();
        let placed = rows.map(|(slot, row)| (first + slot as u64, self.row(slot), row));
        Some((id, placed.collect()))
    }

    fn at(&self, model: &Model, point: Point) -> Option<(PageId, u64, Rect, SideRow)> {
        let (id, rows) = self.rows(model)?;
        let mut rows = rows.into_iter();
        let (rank, rect, row) = rows.find(|(_, rect, _)| rect.contains(point))?;
        Some((id, rank, rect, row))
    }

    /// What a click on the list does. Any click also makes the row current.
    pub fn intent(&self, model: &Model, point: Point, double: bool) -> Option<InputIntent> {
        let (id, rank, rect, row) = self.at(model, point)?;
        let in_checks = point.x < Self::checkbox(rect, &row).right + 6.0;
        let on_arrow = Self::arrow(rect).contains(point);
        if in_checks && row.check != CheckState::Unavailable {
            return (!double).then_some(InputIntent::SideCheck(id, rank));
        }
        Some(if row.open.is_some() && on_arrow != double {
            InputIntent::SideOpen(id, rank, None)
        } else {
            InputIntent::SideRow(id, rank)
        })
    }

    pub fn help_at(&self, model: &Model, point: Point, measure: &mut Text) -> Option<Help> {
        if self.detail.contains(point) {
            return self.clipped.clone().map(|message| Help {
                anchor: self.detail,
                message,
            });
        }
        let (_, _, rect, row) = self.at(model, point)?;
        let checkbox = Self::checkbox(rect, &row);
        if let Some(message) = row.refusal()
            && point.x < checkbox.right + 6.0
        {
            return Some(Help {
                anchor: checkbox,
                message: message.clone(),
            });
        }
        let cell = Self::name_cell(rect, &row);
        let clipped = measure.width(&row.name).max(measure.width(&row.below)) > cell.width();
        clipped.then(|| Help {
            anchor: rect,
            message: format!("{}\n{}", row.name, row.below),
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
                let style = if index < self.titled {
                    TextStyle::Header
                } else {
                    TextStyle::Body
                };
                gfx.styled(text, place, style, theme.text)?;
            }
        } else if let Some((_, rows)) = self.rows(model) {
            for (rank, rect, row) in &rows {
                self.paint_row(gfx, model, theme, (*rank, *rect, row), focused)?;
            }
            if let Some(header) = self.header {
                gfx.glass(header, 7.0, false);
            }
            if let Some(scroll) = model.side_scroll() {
                paint_scrollbar(gfx, scroll, self.body, theme);
            }
            panel(gfx, self.detail, 10.0, theme.surface, theme.border, 1.0);
            let mut inner = self.detail.inset(INSET, GAP);
            if let Some((rect, kind)) = &self.picture {
                inner.left = rect.right + INSET;
                paint_picture(gfx, model, theme, *rect, kind)?;
            }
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
        for (item, index) in self.buttons.iter().zip(0..) {
            if let SideAction::Sort(column) = item.action {
                let focused = model.focus_indicator(Focus::SideAction(index));
                paint_column(gfx, model, theme, (column, item.rect), focused)?;
                continue;
            }
            button(
                gfx,
                item.rect,
                &item.action.label(model),
                theme,
                Visual::new(Hit::Side(item.action), item.enabled, hovered, pressed),
                item.enabled && model.focus_indicator(Focus::SideAction(index)),
            )?;
        }
        Ok(())
    }

    fn paint_row(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        theme: Theme,
        (rank, rect, row): (u64, Rect, &SideRow),
        focused: bool,
    ) -> windows_core::Result<()> {
        let current = model.side_current() == Some(rank);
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
        if let Some(open) = row.open {
            let arrow = Self::arrow(rect);
            chevron(gfx, arrow, open, self.body.bottom, theme.text);
        }
        if let Some(icon) = row.icon {
            let place = Rect::new(rect.left + 4.0, rect.top, rect.left + 32.0, rect.bottom);
            gfx.icon(icon, place, theme.secondary)?;
        } else if model.can_use_rows() {
            let checkbox = Self::checkbox(rect, row);
            if row.blocked.is_some() && row.check == CheckState::Empty {
                let rim = if theme.high_contrast {
                    theme.secondary
                } else {
                    theme.secondary.mix(fill, 0.6)
                };
                gfx.round(checkbox, 3.0, rim);
                gfx.round(checkbox.inset(1.0, 1.0), 2.0, fill);
            } else {
                paint_check(gfx, checkbox, &row.check, theme);
            }
        }
        let cell = Self::name_cell(rect, row);
        let (style, number) = if row.heading {
            (TextStyle::Header, TextStyle::NumericHeader)
        } else {
            (TextStyle::Body, TextStyle::Numeric)
        };
        let first = if row.below.is_empty() { 12.0 } else { 3.0 };
        gfx.styled(&row.name, line(cell, first, 20.0), style, theme.text)?;
        gfx.text(&row.below, line(cell, 22.0, LINE), theme.secondary)?;
        let mut left = cell.right;
        for date in row.dates.iter().flatten() {
            let place = Rect::new(left + GAP, rect.top, left + DATE_COLUMN - GAP, rect.bottom);
            gfx.styled(
                date,
                line(place, first, 20.0),
                TextStyle::Numeric,
                theme.text,
            )?;
            left += DATE_COLUMN;
        }
        let size = Rect::new(left + GAP, rect.top, rect.right - GAP, rect.bottom);
        gfx.styled(&row.size, line(size, first, 20.0), number, theme.text)?;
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
        let bounds = self.note.as_ref().map_or(self.body, |(rect, _)| *rect);
        let name = match model.shown_tab() {
            Tab::Suggestions => TextKey::Suggest(SuggestNote::List),
            tab => tab.label(),
        };
        let mut list = AccessNode::new(
            AccessId::SideList,
            AccessKind::Tree,
            text(model.locale, name),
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
        } else if !self.title.is_empty() {
            let details = text(model.locale, TextKey::Suggest(SuggestNote::Details));
            let words = side_text(model).paragraphs.join(" ");
            say(
                3,
                format!("{details}: {}. {words}", self.title),
                self.detail,
            );
        }
        if let Some((rect, _)) = &self.picture
            && model.picture().is_some()
        {
            say(
                5,
                text(model.locale, TextKey::Dupes(DupeNote::Preview)),
                *rect,
            );
        }
        for (button, index) in self.buttons.iter().zip(0..) {
            let focus = Focus::SideAction(index);
            let mut node = AccessNode::new(
                AccessId::Control(focus),
                match button.action {
                    SideAction::Sort(_) => AccessKind::Header,
                    _ => AccessKind::Button,
                },
                button.action.label(model),
                screen(button.rect),
            );
            let order = model.programs.filter.order;
            if button.action == SideAction::Sort(order.column) {
                node.detail = text(model.locale, TextKey::AccessDescending(order.descending));
            }
            node.enabled = button.enabled;
            node.tab = Some(focus);
            nodes.push(node);
        }
        let Some((page, rows)) = self.rows(model) else {
            return nodes;
        };
        for (rank, rect, row) in rows {
            let id = AccessId::SideRow(page, rank);
            let mut words = vec![row.name.clone(), row.size.clone(), row.below.clone()];
            if let Some([used, installed]) = &row.dates {
                let say =
                    |note, date| format!("{}: {date}", text(model.locale, TextKey::Programs(note)));
                words.push(say(ProgramNote::LastUsed, used));
                words.push(say(ProgramNote::Installed, installed));
            }
            words.retain(|word| !word.is_empty());
            let name = words.join(", ");
            let mut node = AccessNode::new(id, AccessKind::Row, name, screen(rect));
            node.parent = AccessId::SideList;
            node.current = model.side_current() == Some(rank);
            node.position = rank + 1;
            node.level = row.level;
            node.open = row.open;
            nodes.push(node);
            if row.check != CheckState::Unavailable && model.can_use_rows() {
                let refusal = row.refusal().cloned();
                let mut node = AccessNode::new(
                    AccessId::SideCheck(page, rank),
                    AccessKind::CheckBox,
                    row.name.clone(),
                    screen(Self::checkbox(rect, &row)),
                );
                node.parent = id;
                node.enabled = refusal.is_none();
                node.detail = refusal.unwrap_or_default();
                node.check = row.check;
                nodes.push(node);
            }
        }
        nodes
    }
}

fn paint_column(
    gfx: &mut Graphics,
    model: &Model,
    theme: Theme,
    (column, rect): (ProgramColumn, Rect),
    focused: bool,
) -> windows_core::Result<()> {
    let order = model.programs.filter.order;
    let mut label = rect.inset(GAP, 0.0);
    if order.column == column {
        label.right -= SORT_MARK;
        let mark = if order.descending {
            "\u{2193}"
        } else {
            "\u{2191}"
        };
        let place = Rect::new(label.right, rect.top, rect.right, rect.bottom);
        gfx.styled(mark, place, TextStyle::Center, theme.text)?;
    }
    let style = match column {
        ProgramColumn::Name => TextStyle::Header,
        _ => TextStyle::NumericHeader,
    };
    let name = text(model.locale, programs::column_note(column));
    gfx.styled(&name, label, style, theme.secondary)?;
    if focused {
        let color = focus_color(theme, theme.surface, theme.text);
        gfx.focus_ring(rect.inset(2.0, 2.0), 5.0, color);
    }
    Ok(())
}

/// From the right, above a gap at the bottom of `area`, on as many lines as they need.
fn flow_right(widths: &[f32], area: Rect) -> Vec<Rect> {
    let (mut right, mut bottom) = (area.right, area.bottom - GAP);
    let mut places = Vec::new();
    for width in widths.iter().rev() {
        if right < area.right && right - width < area.left {
            right = area.right;
            bottom -= BUTTON + GAP;
        }
        let rect = Rect::new(right - width, bottom - BUTTON, right, bottom);
        right = rect.left - GAP;
        places.push(rect);
    }
    places.reverse();
    places
}

/// From the left, on as many lines as they need.
fn flow(actions: &[(SideAction, bool)], widths: &[f32], area: Rect) -> Vec<SideButton> {
    let (mut left, mut top) = (area.left, area.top + GAP);
    let mut buttons = Vec::new();
    for (&(action, enabled), width) in actions.iter().zip(widths) {
        if left > area.left && left + width > area.right {
            left = area.left;
            top += BUTTON + GAP;
        }
        let rect = Rect::new(left, top, left + width, top + BUTTON);
        left = rect.right + GAP;
        buttons.push(SideButton {
            action,
            rect,
            enabled,
        });
    }
    buttons
}

fn paint_picture(
    gfx: &mut Graphics,
    model: &Model,
    theme: Theme,
    rect: Rect,
    kind: &str,
) -> windows_core::Result<()> {
    panel(gfx, rect, 6.0, theme.background, theme.border, 1.0);
    match model.picture() {
        Some(picture) => {
            gfx.picture(picture, rect.inset(1.0, 1.0));
            Ok(())
        }
        None => {
            let middle = line(rect, (rect.height() - LINE) / 2.0, LINE);
            gfx.styled(kind, middle, TextStyle::Center, theme.secondary)
        }
    }
}
