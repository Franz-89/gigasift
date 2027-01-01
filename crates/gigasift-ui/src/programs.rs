//! The page of the programs.

use std::time::{SystemTime, UNIX_EPOCH};

use gigasift_app::{
    CheckState,
    host::LocalDateTime,
    map::FileKind,
    programs::{
        ListedProgram, Listing, LittleUse, Outcome, ProgramColumn, ProgramId, ProgramKind,
        ProgramOrder, ProgramRow, ProgramsFilter, ProgramsView, Removal, RemovalWay, Space,
        UninstallError, little_used, program_rows,
    },
    shrink::Way,
    text::{Locale, ProgramNote, TextKey, about_program, format_size, program_date, text},
};

use crate::{
    gfx::Icon,
    model::Model,
    side::{PageId, SideAction, SideList, SidePage, SideRow, SideText},
};

/// All the rows, as they are made here.
#[derive(Clone, Default)]
pub(crate) struct ProgramsPage {
    /// Another one for each order and search.
    serial: u64,
    pub rows: Vec<ProgramRow>,
    /// Of the programs in the rows.
    count: u32,
    bytes: u64,
}

impl SidePage for ProgramsPage {
    type Row = ProgramRow;

    const START: u64 = 0;

    fn id(&self) -> PageId {
        PageId::Programs(self.serial)
    }

    fn first(&self) -> u64 {
        0
    }

    fn total(&self) -> u64 {
        self.rows.len() as u64
    }

    fn rows(&self) -> &[ProgramRow] {
        &self.rows
    }

    fn group(_: &ProgramRow) -> Option<u32> {
        None
    }
}

/// The page with what was chosen on it.
#[derive(Clone, Default)]
pub(crate) struct ProgramsList {
    pub filter: ProgramsFilter,
    pub list: SideList<ProgramsPage>,
    pub page: ProgramsPage,
    /// To be uninstalled, once the user says yes.
    pub asked: Option<ProgramId>,
}

impl ProgramsList {
    /// The programs are others, or more is known of them. The same one stays current.
    pub fn refresh(&mut self, view: &ProgramsView, old: Option<ProgramId>, from: LittleUse) {
        let first = self.page.first_program();
        let was_first = first.is_none_or(|first| first == self.list.current);
        self.make(view, from);
        let keep = old.filter(|_| !was_first).and_then(|old| {
            let same =
                |row: &ProgramRow| listed(view, row).is_some_and(|listed| listed.program.id == old);
            self.page.rows.iter().position(same)
        });
        let rank = match keep {
            Some(rank) => rank as u64,
            None if was_first => self.page.first_program().unwrap_or(0),
            None => self.list.current,
        };
        self.list.stay_at(&self.page, rank);
    }

    pub fn choose(&mut self, view: &ProgramsView, id: &ProgramId) {
        let same =
            |row: &ProgramRow| listed(view, row).is_some_and(|listed| listed.program.id == *id);
        if let Some(rank) = self.page.rows.iter().position(same) {
            self.list.stay_at(&self.page, rank as u64);
        }
    }

    /// The order, the search or what is shown changed: from the top again.
    pub fn filter(&mut self, view: &ProgramsView, from: LittleUse) {
        self.page.serial += 1;
        self.make(view, from);
        let first = self.page.first_program().unwrap_or(0);
        self.list.stay_at(&self.page, first);
    }

    fn make(&mut self, view: &ProgramsView, from: LittleUse) {
        let rows = program_rows(&view.programs, &self.filter, from, now());
        let programs = rows.iter().filter_map(|row| listed(view, row));
        let (count, bytes) = programs.fold((0, 0_u64), |(count, sum), listed| {
            let bytes = listed.space.bytes().unwrap_or(0);
            (count + 1, sum.saturating_add(bytes))
        });
        self.page = ProgramsPage {
            serial: self.page.serial,
            rows,
            count,
            bytes,
        };
        self.list.receive(&self.page);
    }

    /// From the largest or the latest first, and names from A.
    pub fn sort(&mut self, column: ProgramColumn) {
        let order = self.filter.order;
        let names = matches!(column, ProgramColumn::Name | ProgramColumn::Publisher);
        self.filter.order = ProgramOrder {
            column,
            descending: if order.column == column {
                !order.descending
            } else {
                !names
            },
        };
    }
}

impl ProgramsPage {
    fn first_program(&self) -> Option<u64> {
        let program = |row: &ProgramRow| matches!(row, ProgramRow::Program(_));
        self.rows.iter().position(program).map(|rank| rank as u64)
    }
}

fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs() as i64)
}

fn listed<'a>(view: &'a ProgramsView, row: &ProgramRow) -> Option<&'a ListedProgram> {
    match row {
        ProgramRow::Program(index) => view.programs.get(*index as usize),
        _ => None,
    }
}

/// The program of the current row.
pub(crate) fn current(model: &Model) -> Option<&ListedProgram> {
    listed(&model.view.programs, model.programs.list.detail.as_ref()?)
}

fn space(locale: Locale, space: Space) -> String {
    let say = |note| text(locale, TextKey::Programs(note));
    match space {
        Space::Measured(bytes) => format_size(locale, bytes),
        Space::Declared(bytes) => say(ProgramNote::Declared(bytes)),
        Space::Unknown => say(ProgramNote::UnknownSpace),
    }
}

fn about(locale: Locale, listed: &ListedProgram) -> String {
    let program = &listed.program;
    let store = (program.kind == ProgramKind::StoreApp)
        .then(|| text(locale, TextKey::Programs(ProgramNote::StoreApp)));
    let parts = [program.publisher.clone(), program.version.clone(), store];
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    parts.join("  ·  ")
}

fn use_of(locale: Locale, used: Option<LocalDateTime>) -> String {
    used.map_or_else(
        || text(locale, TextKey::Programs(ProgramNote::UseNotDetected)),
        |day| program_date(locale, Some(ProgramNote::UsedOn), day),
    )
}

pub(crate) fn side_row(model: &Model, row: &ProgramRow) -> SideRow {
    let locale = model.locale;
    let say = |note| text(locale, TextKey::Programs(note));
    let heading = |name, size| SideRow {
        name,
        below: String::new(),
        size,
        heading: true,
        level: 1,
        open: None,
        check: CheckState::Unavailable,
        blocked: None,
        icon: None,
        dates: None,
    };
    let Some(listed) = listed(&model.view.programs, row) else {
        return match row {
            ProgramRow::LittleUsed { count, bytes } => heading(
                say(ProgramNote::LittleUsed(*count)),
                format_size(locale, *bytes),
            ),
            _ => heading(say(ProgramNote::Others), String::new()),
        };
    };
    let program = &listed.program;
    let day = |day: Option<LocalDateTime>| day.map(|day| program_date(locale, None, day));
    SideRow {
        name: program.name.clone(),
        below: about(locale, listed),
        // The text of the program says in words that the size is only declared.
        size: match listed.space {
            Space::Declared(bytes) => format!("≈ {}", format_size(locale, bytes)),
            other => space(locale, other),
        },
        heading: false,
        level: 1,
        open: None,
        check: CheckState::Unavailable,
        blocked: None,
        icon: Some(Icon::File(match program.kind {
            ProgramKind::Component => FileKind::System,
            _ => FileKind::Program,
        })),
        dates: Some([
            day(listed.used_on).unwrap_or_else(|| say(ProgramNote::NotDetected)),
            day(listed.installed_on).unwrap_or_else(|| "—".to_owned()),
        ]),
    }
}

/// What stands in the row in place of its dates, where there is no room for them.
pub(crate) fn without_dates(model: &Model, row: &ProgramRow, shown: &mut SideRow) {
    shown.dates = None;
    if let Some(listed) = listed(&model.view.programs, row) {
        let used = use_of(model.locale, listed.used_on);
        if shown.below.is_empty() {
            shown.below = used;
        } else {
            shown.below = format!("{used}  ·  {}", shown.below);
        }
    }
}

pub(crate) fn notes(model: &Model) -> Vec<TextKey> {
    let view = &model.view.programs;
    let page = &model.programs.page;
    let summary = (page.count > 0).then_some(ProgramNote::Summary {
        count: page.count,
        bytes: page.bytes,
    });
    let state = match view.listing {
        // Otherwise the page says it.
        _ if view.programs.is_empty() => None,
        Listing::Reading | Listing::Measuring => Some(ProgramNote::Measuring),
        Listing::Failed(_) => Some(ProgramNote::Failed),
        Listing::None | Listing::Ready => None,
    };
    let notes = summary.into_iter().chain(state);
    notes.map(TextKey::Programs).collect()
}

pub(crate) fn column_note(column: ProgramColumn) -> TextKey {
    match column {
        ProgramColumn::LastUsed => TextKey::Programs(ProgramNote::LastUsed),
        ProgramColumn::Installed => TextKey::Programs(ProgramNote::Installed),
        ProgramColumn::Space => TextKey::Programs(ProgramNote::Space),
        ProgramColumn::Name | ProgramColumn::Publisher => TextKey::Name,
    }
}

fn capitalized(words: &str) -> String {
    let mut letters = words.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(letters).collect()
}

/// How the removal of `removal` goes or went, as paragraphs.
fn told(locale: Locale, removal: &Removal) -> String {
    let program = &removal.listed.program;
    let say = |note| text(locale, TextKey::Programs(note));
    let of = |note, why: &str| about_program(locale, note, &program.name, why);
    let system = program.removal == RemovalWay::System;
    let Some(end) = &removal.end else {
        return of(
            if system {
                ProgramNote::WaitSystem
            } else {
                ProgramNote::WaitOwn
            },
            "",
        );
    };
    let mut told = vec![match &end.outcome {
        Outcome::NoLog(why) => of(ProgramNote::NoLog, why),
        Outcome::NotStarted(error) => {
            let why = match error {
                UninstallError::Missing => say(ProgramNote::Missing),
                UninstallError::Changed => say(ProgramNote::Changed),
                UninstallError::Unsupported => say(ProgramNote::OnlySettings),
                UninstallError::NoDesktop => say(ProgramNote::NoDesktop),
                UninstallError::Refused => say(ProgramNote::Refused),
                UninstallError::System(why) => why.clone(),
            };
            of(ProgramNote::NotStarted, &why)
        }
        Outcome::Gone { .. } => of(ProgramNote::Gone, ""),
        Outcome::StillThere => of(ProgramNote::StillThere, ""),
        Outcome::Failed(why) => of(ProgramNote::RemovalFailed, why),
        Outcome::Unknown => of(ProgramNote::RemovalUnknown, ""),
    }];
    if let Some(bytes) = end.freed.filter(|&bytes| bytes > 0) {
        told.push(say(ProgramNote::Freed(bytes)));
    }
    match &end.outcome {
        Outcome::Gone { left: None } => told.push(say(ProgramNote::LeftUnknown)),
        Outcome::Gone { left: Some(left) } if !left.is_empty() => {
            told.push(say(ProgramNote::LeftBehind));
            told.extend(left.iter().cloned());
        }
        _ => {}
    }
    if let Some(why) = &end.unlogged {
        told.push(of(ProgramNote::NotLogged, why));
    }
    told.join("\n")
}

/// What is said in place of the list, with the buttons below it.
fn state(model: &Model) -> Option<(String, Vec<(SideAction, bool)>)> {
    let locale = model.locale;
    let view = &model.view.programs;
    let say = |note| text(locale, TextKey::Programs(note));
    if let Some(removal) = &view.removal {
        let mut actions = vec![if removal.end.is_none() {
            (SideAction::StopWaiting, true)
        } else {
            (SideAction::CloseRemoval, true)
        }];
        if !model.left_here().is_empty() {
            let can = model.usable_generation().is_some();
            actions.push((SideAction::ReviewLeft, can));
        }
        return Some((told(locale, removal), actions));
    }
    if let Some(asked) = model.asked_program() {
        let way = if asked.program.removal == RemovalWay::System {
            ProgramNote::AskSystem
        } else {
            ProgramNote::AskOwn
        };
        let title = about_program(locale, ProgramNote::AskTitle, &asked.program.name, "");
        let can = model.can_uninstall();
        let actions = vec![
            (SideAction::KeepProgram, true),
            (SideAction::Uninstall, can),
        ];
        return Some((format!("{title}\n{}", say(way)), actions));
    }
    if !model.programs.page.rows.is_empty() {
        return None;
    }
    Some(match &view.listing {
        Listing::Failed(_) => (say(ProgramNote::Failed), vec![(SideAction::List, true)]),
        Listing::None | Listing::Reading => (say(ProgramNote::Reading), Vec::new()),
        _ if view.programs.is_empty() => (say(ProgramNote::Empty), Vec::new()),
        _ => {
            let shown = model.programs.filter.components;
            let more = (!shown).then_some((SideAction::Components(true), true));
            (say(ProgramNote::NoMatch), more.into_iter().collect())
        }
    })
}

pub(crate) fn side_text(model: &Model) -> SideText {
    if let Some((note, actions)) = state(model) {
        return SideText {
            note: Some(note),
            actions,
            ..SideText::default()
        };
    }
    let locale = model.locale;
    let say = |note| text(locale, TextKey::Programs(note));
    let components = SideAction::Components(!model.programs.filter.components);
    let mut words = SideText {
        columns: true,
        actions: vec![(components, true)],
        ..SideText::default()
    };
    let Some(listed) = current(model) else {
        let row = model.programs.list.detail.as_ref();
        words.title = row.map_or_else(String::new, |row| side_row(model, row).name);
        return words;
    };
    let program = &listed.program;
    words.title = format!("{}  ·  {}", program.name, space(locale, listed.space));
    let about = about(locale, listed);
    let installed = listed
        .installed_on
        .map(|day| program_date(locale, Some(ProgramNote::InstalledOn), day));
    let dates = [Some(use_of(locale, listed.used_on)), installed];
    let dates: Vec<_> = dates.into_iter().flatten().collect();
    let from = model.little_use();
    let worth = little_used(program, listed.space, from, now());
    let only_settings = program.removal == RemovalWay::SettingsOnly;
    words.paragraphs = [
        (!about.is_empty()).then_some(about),
        Some(capitalized(&dates.join("  ·  "))),
        worth.then(|| say(ProgramNote::WorthALook(from.days))),
        listed.used_on.is_none().then(|| say(ProgramNote::NoTrace)),
        matches!(listed.space, Space::Declared(_)).then(|| say(ProgramNote::DeclaredWhy)),
        (program.kind == ProgramKind::Component).then(|| say(ProgramNote::ComponentWhy)),
        only_settings.then(|| say(ProgramNote::OnlySettings)),
    ]
    .into_iter()
    .flatten()
    .collect();
    if program.folder.is_some() {
        words.actions.push((SideAction::OpenFolder, true));
    }
    if model.shrinkable_program(program) {
        let can = model.can_shrink();
        let ways = [Way::Compress, Way::Decompress];
        let ways = ways.map(|way| (SideAction::Shrink(way), can));
        words.actions.extend(ways);
    }
    words.actions.push(if only_settings {
        (SideAction::OpenSettings, true)
    } else {
        (SideAction::AskUninstall, model.can_uninstall())
    });
    words
}
