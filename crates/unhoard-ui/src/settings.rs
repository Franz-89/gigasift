//! The page of the settings: a list with what changes each of them at its right.

use unhoard_app::{
    CheckState, RowMove,
    settings::{Amount, SettingChange, Settings, Theme as Chosen},
    text::{SettingsGroup, SettingsNote, TextKey, text},
};

use crate::{
    chrome::{
        Emphasis, Hit, Pointer, Visual, button, button_lines, focus_color, line, panel, wrap,
    },
    gfx::{Graphics, Text, TextStyle},
    grid::{Scroll, paint_check, paint_scrollbar},
    input::{Focus, InputIntent, Key},
    metrics::{Dpi, Point, Rect},
    model::Model,
    theme::Theme,
    tooltip::Help,
    uia::{AccessBounds, AccessId, AccessKind, AccessNode},
};

const ROW: f32 = 48.0;
const LINE: f32 = 18.0;
const BUTTON: f32 = 34.0;
const STEP: f32 = 30.0;
const VALUE: f32 = 104.0;
const CHECK: f32 = 16.0;
const GAP: f32 = 8.0;
const INSET: f32 = 12.0;
const TRACK: f32 = 12.0;

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum SettingsControl {
    #[default]
    List,
    Close,
    Reset,
}

/// What the controls of a row do.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Step {
    Less,
    More,
    /// Turns a choice, or takes an item away.
    Act,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Heading(SettingsGroup),
    Theme,
    Ask,
    Amount(Amount),
    NothingIgnored,
    /// By its place among those that are ignored.
    Ignored(usize),
}

/// Those before the ignored items.
const ITEMS: [Item; 15] = [
    Item::Heading(SettingsGroup::Start),
    Item::Theme,
    Item::Ask,
    Item::Heading(SettingsGroup::Duplicates),
    Item::Amount(Amount::DuplicateSize),
    Item::Heading(SettingsGroup::Suggestions),
    Item::Amount(Amount::LargeFileSize),
    Item::Amount(Amount::LargeFileDays),
    Item::Amount(Amount::OldDownloadSize),
    Item::Amount(Amount::OldDownloadDays),
    Item::Amount(Amount::InstallerDays),
    Item::Amount(Amount::ProjectDays),
    Item::Amount(Amount::StillFolderSize),
    Item::Amount(Amount::StillFolderDays),
    Item::Heading(SettingsGroup::Ignored),
];

fn total(settings: &Settings) -> u64 {
    (ITEMS.len() + settings.ignored().len().max(1)) as u64
}

fn item(settings: &Settings, rank: u64) -> Option<Item> {
    let rank = usize::try_from(rank).ok()?;
    if let Some(item) = ITEMS.get(rank) {
        return Some(*item);
    }
    let place = rank - ITEMS.len();
    if place < settings.ignored().len() {
        Some(Item::Ignored(place))
    } else {
        (place == 0).then_some(Item::NothingIgnored)
    }
}

/// What a control of a row would change. `None` if the row has no such control, or at the end of
/// its values.
pub(crate) fn change(settings: &Settings, rank: u64, step: Step) -> Option<SettingChange> {
    match (item(settings, rank)?, step) {
        (Item::Theme, Step::Less | Step::More) => {
            let place = Chosen::ALL
                .iter()
                .position(|theme| *theme == settings.theme)?;
            let next = if step == Step::More {
                place + 1
            } else {
                place.checked_sub(1)?
            };
            Some(SettingChange::Theme(*Chosen::ALL.get(next)?))
        }
        (Item::Ask, Step::Act) => Some(SettingChange::AskForRights(!settings.ask_for_rights)),
        (Item::Amount(amount), Step::Less | Step::More) => {
            let next = amount.step(settings.amount(amount), step == Step::More)?;
            Some(SettingChange::Amount(amount, next))
        }
        (Item::Ignored(place), Step::Act) => {
            let path = settings.ignored().get(place)?;
            Some(SettingChange::StopIgnoring(path.clone()))
        }
        _ => None,
    }
}

/// What went wrong with the settings, if anything did.
pub(crate) fn notice(model: &Model) -> Option<String> {
    let notice = model.view.settings_notice?;
    let note = SettingsNote::Notice(notice);
    Some(text(model.locale, TextKey::Settings(note)))
}

pub(crate) fn settings_intent(key: Key, focus: Focus) -> Option<InputIntent> {
    use SettingsControl::{Close, List};
    let list = focus == Focus::Settings(List);
    Some(match key {
        Key::Tab { backwards } => InputIntent::Tab { backwards },
        Key::Escape | Key::AltLeft => InputIntent::Press(Focus::Settings(Close)),
        Key::Move(RowMove::Left) if list => InputIntent::Setting(None, Step::Less),
        Key::Move(RowMove::Right) if list => InputIntent::Setting(None, Step::More),
        Key::Move(movement) if list => InputIntent::Move(movement),
        Key::Enter | Key::Space if list => InputIntent::Setting(None, Step::Act),
        Key::Enter | Key::Space => InputIntent::Press(focus),
        _ => return None,
    })
}

#[derive(Clone)]
pub(crate) struct SettingsPage {
    pub scroll: Scroll,
    pub rank: u64,
    pub return_focus: Focus,
}

impl SettingsPage {
    pub fn new(return_focus: Focus) -> Self {
        Self {
            scroll: Scroll::default(),
            // Past the first heading.
            rank: 1,
            return_focus,
        }
    }

    /// Follows the height of the window and the number of ignored items.
    pub fn resize(&mut self, limit: u16, settings: &Settings) {
        let changed = (self.scroll.limit, self.scroll.total) != (limit, total(settings));
        self.scroll.limit = limit;
        self.scroll.total = total(settings);
        self.rank = self.rank.min(self.scroll.total - 1);
        if changed {
            self.scroll.move_to(self.scroll.first);
            self.reveal();
        }
    }

    pub fn navigate(&mut self, settings: &Settings, movement: RowMove) {
        let limit = u64::from(self.scroll.limit.max(1));
        let last = total(settings) - 1;
        let rank = match movement {
            RowMove::Up => self.rank.saturating_sub(1),
            RowMove::Down => self.rank + 1,
            RowMove::PageUp => self.rank.saturating_sub(limit),
            RowMove::PageDown => self.rank + limit,
            RowMove::Home => 0,
            RowMove::End => last,
            RowMove::Left | RowMove::Right => return,
        }
        .min(last);
        let up = matches!(movement, RowMove::Up | RowMove::PageUp);
        self.rank = match item(settings, rank) {
            // There is nothing to change in a heading.
            Some(Item::Heading(_)) if up && rank > 0 => rank - 1,
            Some(Item::Heading(_)) => rank + 1,
            _ => rank,
        };
        self.reveal();
    }

    pub fn choose(&mut self, settings: &Settings, rank: u64) {
        if !matches!(item(settings, rank), None | Some(Item::Heading(_))) {
            self.rank = rank;
        }
    }

    fn reveal(&mut self) {
        let limit = u64::from(self.scroll.limit.max(1));
        // The first row goes with its heading.
        let top = if self.rank == 1 && limit > 1 {
            0
        } else {
            self.rank
        };
        let least = self.rank.saturating_sub(limit - 1);
        self.scroll.move_to(self.scroll.first.clamp(least, top));
    }
}

/// What stands at the right of a row.
enum Control {
    None,
    /// The value, between what makes it less and more.
    Value(String),
    Check(bool),
    Remove(String),
}

struct Row {
    name: String,
    below: String,
    heading: bool,
    control: Control,
}

fn row(model: &Model, item: Item) -> Row {
    let settings = &model.view.settings;
    let say = |note| text(model.locale, TextKey::Settings(note));
    let (name, below, control) = match item {
        Item::Heading(group) => (
            say(SettingsNote::Group(group)),
            String::new(),
            Control::None,
        ),
        Item::Theme => (
            say(SettingsNote::Theme),
            say(SettingsNote::ThemeHelp),
            Control::Value(say(SettingsNote::ThemeName(settings.theme))),
        ),
        Item::Ask => (
            say(SettingsNote::Ask),
            say(SettingsNote::AskHelp),
            Control::Check(settings.ask_for_rights),
        ),
        Item::Amount(amount) => (
            say(SettingsNote::Amount(amount)),
            say(SettingsNote::AmountHelp(amount)),
            Control::Value(say(SettingsNote::Value(amount, settings.amount(amount)))),
        ),
        Item::NothingIgnored => (
            say(SettingsNote::NothingIgnored),
            say(SettingsNote::NothingIgnoredHelp),
            Control::None,
        ),
        Item::Ignored(place) => {
            let path = &settings.ignored()[place];
            let name = path.rsplit(std::path::MAIN_SEPARATOR).next();
            (
                name.filter(|name| !name.is_empty())
                    .unwrap_or(path)
                    .to_owned(),
                path.clone(),
                Control::Remove(say(SettingsNote::StopIgnoring)),
            )
        }
    };
    Row {
        name,
        below,
        heading: matches!(item, Item::Heading(_)),
        control,
    }
}

#[derive(Clone)]
pub(crate) struct SettingsLayout {
    title: Rect,
    notice: Rect,
    notice_lines: Vec<String>,
    pub body: Rect,
    row_height: f32,
    pub limit: u16,
    close: Rect,
    reset: Rect,
    can_reset: bool,
    remove_width: f32,
}

impl SettingsLayout {
    pub fn new(bounds: Rect, dpi: Dpi, model: &Model, measure: &mut Text) -> Self {
        let title = line(bounds, 0.0, 32.0);
        let notice_lines: Vec<_> = notice(model)
            .iter()
            .flat_map(|notice| {
                wrap(notice, bounds.width() - 2.0 * INSET, |part| {
                    measure.width(part)
                })
            })
            .collect();
        let notice_height = if notice_lines.is_empty() {
            0.0
        } else {
            12.0 + notice_lines.len() as f32 * LINE
        };
        let notice = line(bounds, title.height() + GAP, notice_height);
        let mut width = |note, most: f32| {
            let label = text(model.locale, TextKey::Settings(note));
            let width = measure.styled_width(&label, TextStyle::Center).ceil() + 24.0;
            width.min(most)
        };
        let half = (bounds.width() - GAP) / 2.0;
        let close_width = width(SettingsNote::Close, half).max(100.0);
        let reset_width = width(SettingsNote::Reset, half);
        let remove_width = width(SettingsNote::StopIgnoring, half);
        let buttons = Rect {
            top: bounds.bottom - BUTTON,
            ..bounds
        };
        let row_px = dpi.pixels(ROW).max(1);
        let space_top = notice.bottom + if notice_lines.is_empty() { 0.0 } else { GAP };
        let top = dpi.pixels(space_top);
        let space = (dpi.pixels(buttons.top - GAP) - top).max(0);
        let limit = (space / row_px).min(256) as u16;
        Self {
            title,
            notice,
            notice_lines,
            body: Rect {
                top: dpi.dips(top),
                bottom: dpi.dips(top + i32::from(limit) * row_px),
                ..bounds
            },
            row_height: dpi.dips(row_px),
            limit,
            close: Rect {
                right: bounds.left + close_width,
                ..buttons
            },
            reset: Rect {
                left: bounds.right - reset_width,
                ..buttons
            },
            can_reset: !model.view.settings.is_initial(),
            remove_width,
        }
    }

    fn rows<'a>(
        &'a self,
        model: &'a Model,
        page: &SettingsPage,
    ) -> impl Iterator<Item = (u64, Rect, Row)> + use<'a> {
        let first = page.scroll.first;
        (0..self.limit).map_while(move |slot| {
            let rank = first + u64::from(slot);
            let item = item(&model.view.settings, rank)?;
            let rect = line(
                self.body,
                f32::from(slot) * self.row_height,
                self.row_height,
            );
            let rect = Rect {
                right: rect.right - TRACK,
                ..rect
            };
            Some((rank, rect, row(model, item)))
        })
    }

    pub fn rank_at(&self, page: &SettingsPage, point: Point) -> Option<u64> {
        if !self.body.contains(point) || point.x >= self.body.right - TRACK {
            return None;
        }
        let slot = ((point.y - self.body.top) / self.row_height) as u64;
        Some(page.scroll.first + slot).filter(|rank| *rank < page.scroll.total)
    }

    /// Where the controls of a row are.
    fn controls(&self, rect: Rect, control: &Control) -> Vec<(Step, Rect)> {
        let right = rect.right - INSET;
        let middle = rect.top + rect.height() / 2.0;
        let place = |left, right, height: f32| {
            Rect::new(left, middle - height / 2.0, right, middle + height / 2.0)
        };
        match control {
            Control::None => Vec::new(),
            Control::Value(_) => {
                let less = right - VALUE - 2.0 * STEP;
                vec![
                    (Step::Less, place(less, less + STEP, STEP)),
                    (Step::More, place(right - STEP, right, STEP)),
                ]
            }
            Control::Check(_) => vec![(Step::Act, place(right - CHECK, right, CHECK))],
            Control::Remove(_) => vec![(Step::Act, place(right - self.remove_width, right, STEP))],
        }
    }

    fn words(&self, rect: Rect, control: &Control) -> Rect {
        let controls = self.controls(rect, control);
        let right = controls.first().map_or(rect.right, |(_, first)| first.left);
        Rect {
            right: right - GAP,
            ..rect.inset(INSET, 0.0)
        }
    }

    pub fn focus_order(&self) -> Vec<Focus> {
        use SettingsControl::{Close, List, Reset};
        let reset = self.can_reset.then_some(Reset);
        [Some(List), Some(Close), reset]
            .into_iter()
            .flatten()
            .map(Focus::Settings)
            .collect()
    }

    pub fn focus_hit(&self, control: SettingsControl) -> Option<Hit> {
        match control {
            SettingsControl::List => None,
            SettingsControl::Reset if !self.can_reset => None,
            _ => Some(Hit::Settings(control)),
        }
    }

    pub fn hit(&self, model: &Model, page: &SettingsPage, point: Point) -> Option<Hit> {
        if self.close.contains(point) {
            return Some(Hit::Settings(SettingsControl::Close));
        }
        if self.reset.contains(point) {
            return self.focus_hit(SettingsControl::Reset);
        }
        let at = self.rank_at(page, point)?;
        let (_, rect, row) = self.rows(model, page).find(|(rank, ..)| *rank == at)?;
        // A box is small: what is around it is of use too.
        let spare = if matches!(row.control, Control::Check(_)) {
            10.0
        } else {
            0.0
        };
        let (step, _) = self
            .controls(rect, &row.control)
            .into_iter()
            .find(|(_, place)| place.inset(-spare, -spare).contains(point))?;
        change(&model.view.settings, at, step).map(|_| Hit::Setting(at, step))
    }

    /// All the words of a row that has no room for them.
    pub fn help(
        &self,
        model: &Model,
        page: &SettingsPage,
        point: Point,
        measure: &mut Text,
    ) -> Option<Help> {
        let at = self.rank_at(page, point)?;
        let (_, rect, row) = self.rows(model, page).find(|(rank, ..)| *rank == at)?;
        let width = measure.width(&row.name).max(measure.width(&row.below));
        let words = self.words(rect, &row.control);
        (words.contains(point) && width > words.width()).then(|| Help {
            anchor: rect,
            message: format!("{}\n{}", row.name, row.below),
        })
    }

    pub fn paint(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        page: &SettingsPage,
        theme: Theme,
        pointer: Pointer,
    ) -> windows_core::Result<()> {
        let say = |note| text(model.locale, TextKey::Settings(note));
        let hovered = pointer.point.and_then(|point| self.hit(model, page, point));
        gfx.styled(
            &say(SettingsNote::Open),
            self.title,
            TextStyle::Title,
            theme.text,
        )?;
        if !self.notice_lines.is_empty() {
            gfx.round(self.notice, 6.0, theme.surface);
            for (index, text) in self.notice_lines.iter().enumerate() {
                let inner = self.notice.inset(INSET, 6.0);
                gfx.text(text, line(inner, index as f32 * LINE, LINE), theme.text)?;
            }
        }
        for (rank, rect, row) in self.rows(model, page) {
            self.paint_row(
                gfx,
                model,
                page,
                theme,
                (rank, rect, &row),
                (hovered, pointer),
            )?;
        }
        paint_scrollbar(gfx, &page.scroll, self.body, theme);
        for (control, rect, note, enabled, emphasis) in [
            (
                SettingsControl::Close,
                self.close,
                SettingsNote::Close,
                true,
                Emphasis::Default,
            ),
            (
                SettingsControl::Reset,
                self.reset,
                SettingsNote::Reset,
                self.can_reset,
                Emphasis::Plain,
            ),
        ] {
            let hit = Hit::Settings(control);
            button_lines(
                gfx,
                rect,
                &[say(note)],
                theme,
                Visual::new(hit, enabled, hovered, pointer.pressed),
                enabled && model.focus_indicator(Focus::Settings(control)),
                emphasis,
            )?;
        }
        Ok(())
    }

    fn paint_row(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        page: &SettingsPage,
        theme: Theme,
        (rank, rect, row): (u64, Rect, &Row),
        (hovered, pointer): (Option<Hit>, Pointer),
    ) -> windows_core::Result<()> {
        let words = self.words(rect, &row.control);
        if row.heading {
            let place = line(words, rect.height() - 26.0, 20.0);
            return gfx.styled(&row.name, place, TextStyle::Header, theme.text);
        }
        let area = rect.inset(0.0, 2.0);
        panel(gfx, area, 8.0, theme.surface, theme.border, 1.0);
        gfx.text(&row.name, line(words, 5.0, 20.0), theme.text)?;
        gfx.text(&row.below, line(words, 24.0, LINE), theme.secondary)?;
        let controls = self.controls(rect, &row.control);
        for (step, place) in &controls {
            let enabled = change(&model.view.settings, rank, *step).is_some();
            let hit = Hit::Setting(rank, *step);
            let visual = Visual::new(hit, enabled, hovered, pointer.pressed);
            let label = match (&row.control, step) {
                (Control::Check(on), _) => {
                    let check = if *on {
                        CheckState::Checked
                    } else {
                        CheckState::Empty
                    };
                    paint_check(gfx, *place, &check, theme);
                    continue;
                }
                (Control::Remove(label), _) => label.as_str(),
                (_, Step::Less) => "−",
                _ => "+",
            };
            button(gfx, *place, label, theme, visual, false)?;
        }
        if let (Control::Value(value), [(_, less), (_, more)]) = (&row.control, &controls[..]) {
            let place = Rect::new(less.right, rect.top, more.left, rect.bottom);
            let place = line(place, (rect.height() - 20.0) / 2.0, 20.0);
            gfx.styled(value, place, TextStyle::Center, theme.text)?;
        }
        if page.rank == rank && model.focus_indicator(Focus::Settings(SettingsControl::List)) {
            gfx.focus_ring(area, 8.0, focus_color(theme, theme.surface, theme.text));
        }
        Ok(())
    }

    pub fn access_nodes(
        &self,
        model: &Model,
        page: &SettingsPage,
        screen: impl Fn(Rect) -> AccessBounds,
    ) -> Vec<AccessNode> {
        let say = |note| text(model.locale, TextKey::Settings(note));
        let title = say(SettingsNote::Open);
        let mut nodes = vec![AccessNode::new(
            AccessId::Text(0),
            AccessKind::Text,
            title.clone(),
            screen(self.title),
        )];
        if let Some(notice) = notice(model) {
            let (id, bounds) = (AccessId::Text(1), screen(self.notice));
            nodes.push(AccessNode::new(id, AccessKind::Text, notice, bounds));
        }
        let mut list = AccessNode::new(
            AccessId::SettingsList,
            AccessKind::List,
            title,
            screen(self.body),
        );
        list.tab = Some(Focus::Settings(SettingsControl::List));
        nodes.push(list);
        for (rank, rect, row) in self.rows(model, page) {
            let id = AccessId::SettingsRow(rank);
            let value = match &row.control {
                Control::Value(value) => value.as_str(),
                _ => "",
            };
            let name = [&row.name, value, &row.below]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            let kind = if row.heading {
                AccessKind::Text
            } else {
                AccessKind::Row
            };
            let mut node = AccessNode::new(id, kind, name, screen(rect));
            node.parent = AccessId::SettingsList;
            node.current = page.rank == rank;
            node.position = rank + 1;
            nodes.push(node);
            for (step, place) in self.controls(rect, &row.control) {
                let (kind, name) = match (&row.control, step) {
                    (Control::Check(_), _) => (AccessKind::CheckBox, row.name.clone()),
                    (Control::Remove(label), _) => {
                        (AccessKind::Button, format!("{label}: {}", row.name))
                    }
                    (_, Step::Less) => (
                        AccessKind::Button,
                        format!("{}: {}", say(SettingsNote::Less), row.name),
                    ),
                    _ => (
                        AccessKind::Button,
                        format!("{}: {}", say(SettingsNote::More), row.name),
                    ),
                };
                let step_id = AccessId::SettingsStep(rank, step);
                let mut node = AccessNode::new(step_id, kind, name, screen(place));
                node.parent = id;
                node.enabled = change(&model.view.settings, rank, step).is_some();
                if let Control::Check(on) = row.control {
                    node.check = if on {
                        CheckState::Checked
                    } else {
                        CheckState::Empty
                    };
                }
                nodes.push(node);
            }
        }
        for (control, rect, note, enabled) in [
            (
                SettingsControl::Close,
                self.close,
                SettingsNote::Close,
                true,
            ),
            (
                SettingsControl::Reset,
                self.reset,
                SettingsNote::Reset,
                self.can_reset,
            ),
        ] {
            let focus = Focus::Settings(control);
            let id = AccessId::Control(focus);
            let mut node = AccessNode::new(id, AccessKind::Button, say(note), screen(rect));
            node.tab = Some(focus);
            node.enabled = enabled;
            nodes.push(node);
        }
        nodes
    }
}
