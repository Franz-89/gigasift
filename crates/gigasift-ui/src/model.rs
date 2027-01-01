use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

use gigasift_app::{
    CheckState, Command, Event, PathAction, Phase, Problem, RowKey, RowMove, SortColumn, SortOrder,
    Submit, ViewState, WindowApp,
    duplicates::{CopyId, DuplicateRow, Duplicates, DuplicatesId, DuplicatesPage, Picture},
    host::ScanTarget,
    map::{MapCommand, MapPage, Towards},
    programs::{ListedProgram, Listing, LittleUse, Outcome, Program, ProgramId, ProgramKind, Told},
    removal::{FollowUp, RemovalError, RemovalMode, ReviewId, ReviewKind},
    settings::SettingChange,
    shrink::{Stage, ToShrink, Way},
    suggest::{SHRINKS, SuggestId, SuggestionPage, SuggestionRow, Suggestions},
    text::{Locale, SettingsNote, ShrinkNote, SuggestNote, TextKey, text, will_ignore},
};
use gigasift_core::scan::Method;

use crate::{
    background::{EVENT_BATCH, ShellRequest, ShellTask},
    duplicates,
    grid::{PageWindow, Scroll},
    input::{Focus, next_sort},
    programs::{self, ProgramsList},
    review::{Review, ReviewControl, ReviewInput, ReviewWork, StopRequest},
    settings::{self, Change, SettingsControl, SettingsPage, Step},
    shrink::ShrinkPress,
    side::{PageId, Side, SideList, SidePage, Tab},
    suggestions,
};

const RETURN_PAUSE: Duration = Duration::from_secs(3);
pub(crate) const SEARCH_PAUSE: Duration = Duration::from_millis(180);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefreshState {
    pub has_target: bool,
    /// A volume with a valid scan by its file index, so that its changes are read at once.
    pub quick_volume: bool,
    pub busy: bool,
    pub has_selection: bool,
    pub since_refresh: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshTrigger {
    Manual,
    Return,
    Internal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshDecision {
    Ignore,
    Queue,
    Start,
}

pub fn on_refresh_trigger(state: RefreshState, trigger: RefreshTrigger) -> RefreshDecision {
    use RefreshDecision::*;
    match trigger {
        RefreshTrigger::Manual if state.has_target && state.busy => Queue,
        RefreshTrigger::Manual if state.has_target => Start,
        RefreshTrigger::Return
            if state.quick_volume
                && !state.busy
                && !state.has_selection
                && state
                    .since_refresh
                    .is_none_or(|elapsed| elapsed >= RETURN_PAUSE) =>
        {
            Start
        }
        _ => Ignore,
    }
}

#[derive(Default)]
struct Actions(VecDeque<Command>);

impl Actions {
    fn send(&mut self, command: Command, mut submit: impl FnMut(Command) -> Submit) {
        if self.0.is_empty() {
            if let Submit::Full(command) = submit(command) {
                self.0.push_back(command);
            }
        } else {
            self.0.push_back(command);
        }
    }

    fn space(&mut self, mut submit: impl FnMut(Command) -> Submit) {
        while let Some(command) = self.0.pop_front() {
            match submit(command) {
                Submit::Full(command) => {
                    self.0.push_front(command);
                    break;
                }
                Submit::Closed => {
                    self.0.clear();
                    break;
                }
                _ => {}
            }
        }
    }
}

#[derive(Default)]
struct Debounce {
    text: String,
    due: Option<Instant>,
}

impl Debounce {
    fn edit(&mut self, text: String, now: Instant) {
        self.text = text;
        self.due = Some(now + SEARCH_PAUSE);
    }

    fn take(&mut self, now: Instant) -> Option<String> {
        (now >= self.due?).then(|| {
            self.due = None;
            self.text.clone()
        })
    }
}

pub(crate) fn picker_result(
    alive: bool,
    result: std::io::Result<Option<Vec<u8>>>,
) -> Option<Result<ScanTarget, TextKey>> {
    if !alive {
        return None;
    }
    result
        .map(|path| path.map(|path| ScanTarget::Folder { path }))
        .map_err(|_| TextKey::DiskFolderRequired)
        .transpose()
}

pub(crate) struct MenuRow {
    pub key: RowKey,
    pub session: u64,
    pub visible: bool,
}

impl MenuRow {
    pub fn valid(&self, model: &Model) -> bool {
        model.can_use_rows()
            && model.view.session == self.session
            && if self.visible {
                model.row_slot(self.key).is_some()
            } else {
                model.current == Some(self.key)
            }
    }

    pub fn command(self, model: &Model, action: PathAction) -> Option<Command> {
        self.valid(model).then_some(Command::RowPath {
            row: self.key,
            action,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Model {
    pub elevation: crate::ElevationState,
    pub locale: Locale,
    pub view: ViewState,
    pub pages: PageWindow,
    pub review: Option<Review>,
    /// Open over everything else. Never together with a review.
    pub settings: Option<SettingsPage>,
    pub volumes: Scroll,
    pub drive_current: u64,
    pub focus: Focus,
    pub keyboard_focus: bool,
    /// The window has the input of the desktop.
    pub active: bool,
    pub sort: SortOrder,
    pub shell_notice: Option<TextKey>,
    review_notice: Option<RemovalError>,
    pub closing: bool,
    selection_notice: Option<String>,
    pub choose: bool,
    pub listed: bool,
    pub current: Option<RowKey>,
    pub search_active: bool,
    pub waiting_query: bool,
    pub search_text: String,
    refresh_pending: bool,
    refreshing: bool,
    last_refresh: Option<Instant>,
    folder_position: (u64, u64),
    /// The page chosen, that is shown once there are folders to go with it.
    tab: Tab,
    pub suggestions: SideList<SuggestionPage>,
    pub duplicates: SideList<DuplicatesPage>,
    /// Where to search is being chosen again, with the results of the last search at hand.
    pub asking: bool,
    pub programs: ProgramsList,
    /// What a program left is reviewed once the scan is another than this one.
    left_asked: Option<u64>,
    /// The current row of the folders, if it is a folder, and its name.
    pub folder: Option<(RowKey, String)>,
    preview: Option<Preview>,
    /// The size last asked for, and in which session. None while the map is not open.
    map_asked: Option<(u64, f32, f32)>,
    /// What compressing has changed since it was scanned.
    stale: Option<ScanTarget>,
}

/// The picture last asked for, with the size it was to fit.
#[derive(Clone)]
struct Preview {
    of: CopyId,
    size: (u32, u32),
    picture: Option<Arc<Picture>>,
}

impl Model {
    pub(crate) fn new(locale: Locale) -> Self {
        Self {
            elevation: crate::ElevationState::Elevated,
            locale,
            view: ViewState::default(),
            pages: PageWindow::default(),
            review: None,
            settings: None,
            volumes: Scroll::default(),
            drive_current: 0,
            focus: Focus::List,
            keyboard_focus: false,
            active: true,
            sort: SortOrder::default(),
            shell_notice: None,
            review_notice: None,
            closing: false,
            selection_notice: None,
            choose: true,
            listed: false,
            current: None,
            search_active: false,
            waiting_query: false,
            search_text: String::new(),
            refreshing: false,
            refresh_pending: false,
            last_refresh: None,
            folder_position: (0, 0),
            tab: Tab::default(),
            suggestions: SideList::default(),
            duplicates: SideList::default(),
            asking: false,
            programs: ProgramsList::default(),
            left_asked: None,
            folder: None,
            preview: None,
            map_asked: None,
            stale: None,
        }
    }

    /// The page that is shown, if the folders are or could be.
    pub fn shown_tab(&self) -> Tab {
        if self.folders() {
            self.tab
        } else {
            Tab::Folders
        }
    }

    /// What is on the map, if that is what is shown.
    pub fn map(&self) -> Option<&MapPage> {
        self.view
            .map
            .as_deref()
            .filter(|_| self.shown_tab() == Tab::Map)
    }

    /// A page is shown in place of the folders.
    pub fn beside(&self) -> bool {
        self.shown_tab() != Tab::Folders
    }

    pub fn suggestion_page(&self) -> Option<&SuggestionPage> {
        match &self.view.suggestions {
            Suggestions::Found(page) => Some(page),
            _ => None,
        }
    }

    pub fn duplicates_page(&self) -> Option<&DuplicatesPage> {
        match &self.view.duplicates {
            Duplicates::Found(page) => Some(page),
            _ => None,
        }
    }

    pub fn side_scroll(&self) -> Option<&Scroll> {
        match self.shown_tab() {
            Tab::Folders | Tab::Map => None,
            Tab::Suggestions => Some(&self.suggestions.scroll),
            Tab::Duplicates => Some(&self.duplicates.scroll),
            Tab::Programs => Some(&self.programs.list.scroll),
        }
    }

    pub fn side_scroll_mut(&mut self) -> Option<&mut Scroll> {
        match self.shown_tab() {
            Tab::Folders | Tab::Map => None,
            Tab::Suggestions => Some(&mut self.suggestions.scroll),
            Tab::Duplicates => Some(&mut self.duplicates.scroll),
            Tab::Programs => Some(&mut self.programs.list.scroll),
        }
    }

    pub fn side_current(&self) -> Option<u64> {
        match self.shown_tab() {
            Tab::Folders | Tab::Map => None,
            Tab::Suggestions => Some(self.suggestions.current),
            Tab::Duplicates => Some(self.duplicates.current),
            Tab::Programs => Some(self.programs.list.current),
        }
    }

    fn side_row(&self) -> Option<(PageId, u64)> {
        let (id, total) = match self.shown_tab() {
            Tab::Folders | Tab::Map => return None,
            Tab::Suggestions => self.suggestion_page().map(|page| (page.id(), page.total))?,
            Tab::Duplicates => self.duplicates_page().map(|page| (page.id(), page.total))?,
            Tab::Programs if self.programs_covered() => return None,
            Tab::Programs => (self.programs.page.id(), self.programs.page.total()),
        };
        (total > 0).then_some((id, self.side_current()?))
    }

    /// The list that is shown, if its search has found anything to list.
    fn with_side<R>(&mut self, act: impl FnOnce(&mut dyn Side) -> R) -> Option<R> {
        match self.shown_tab() {
            Tab::Suggestions => match &self.view.suggestions {
                Suggestions::Found(page) => Some(act(&mut (&mut self.suggestions, page))),
                _ => None,
            },
            Tab::Duplicates => match &self.view.duplicates {
                Duplicates::Found(page) => Some(act(&mut (&mut self.duplicates, page))),
                _ => None,
            },
            Tab::Programs if self.programs_covered() => None,
            Tab::Programs => {
                let ProgramsList { list, page, .. } = &mut self.programs;
                Some(act(&mut (list, &*page)))
            }
            Tab::Folders | Tab::Map => None,
        }
    }

    /// The button that puts away what is asked or told beside the list.
    fn answer(&self) -> Option<Focus> {
        if let Some(shrinking) = &self.view.shrinking {
            // The work goes on while other things are left with the same key.
            let here = !shrinking.is_working() || matches!(self.focus, Focus::Shrink(_));
            if here {
                return Some(Focus::Shrink(0));
            }
        }
        let ended = (self.view.programs.removal.as_ref()).is_some_and(|it| it.end.is_some());
        let shown = self.shown_tab() == Tab::Programs;
        (shown && (ended || self.asked_program().is_some())).then_some(Focus::SideAction(0))
    }

    /// The folders that the last program left, as far as they are on what is scanned.
    pub fn left_here(&self) -> Vec<String> {
        let removal = self.view.programs.removal.as_ref();
        let Some(Outcome::Gone { left: Some(left) }) =
            removal.and_then(|removal| Some(&removal.end.as_ref()?.outcome))
        else {
            return Vec::new();
        };
        left.iter()
            .filter(|path| self.is_here(path))
            .cloned()
            .collect()
    }

    /// Whether what has this full path is within what is scanned.
    fn is_here(&self, path: &str) -> bool {
        let root = match &self.view.target {
            Some(ScanTarget::Volume { key }) => {
                let mut volumes = self.view.volumes.volumes.iter();
                let volume = volumes.find(|volume| volume.key == *key);
                volume.map(|volume| volume.root.as_bytes())
            }
            Some(ScanTarget::Folder { path }) => Some(path.as_slice()),
            None => None,
        };
        let separator = std::path::MAIN_SEPARATOR as u8;
        let Some(root) = root.map(|root| root.strip_suffix(&[separator]).unwrap_or(root)) else {
            return false;
        };
        let (above, below) = match path.as_bytes().split_at_checked(root.len()) {
            Some(parts) => parts,
            None => return false,
        };
        above.eq_ignore_ascii_case(root) && below.len() > 1 && below[0] == separator
    }

    /// Whether files can be compressed now, or brought back.
    pub fn can_shrink(&self) -> bool {
        self.view.scan.is_some_and(|scan| scan.can_shrink)
            && self.usable_generation().is_some()
            && !self.view.programs.is_waiting()
    }

    /// The folder of a program, where it can be compressed.
    pub fn shrinkable_program(&self, program: &Program) -> bool {
        self.view.scan.is_some_and(|scan| scan.can_shrink)
            && (program.folder.as_ref()).is_some_and(|folder| self.is_here(folder))
    }

    /// The name of the row, if it is a folder that can be compressed.
    pub fn shrinkable_row(&self, key: RowKey) -> Option<String> {
        let shown = self.row_slot(key).and_then(|slot| self.pages.row(slot));
        let on_map = || {
            let (row, _) = self.map()?.current.as_ref()?;
            (row.key == key).then_some(row)
        };
        let row = shown.or_else(on_map);
        let name = match row {
            Some(row) => row.is_directory.then(|| row.cells.name.clone())?,
            None => {
                let (kept, name) = self.folder.as_ref()?;
                (*kept == key).then(|| name.clone())?
            }
        };
        self.can_shrink().then_some(name)
    }

    /// Something is at work that the end of the program would stop.
    pub fn at_work(&self) -> bool {
        self.removing() || self.view.is_shrinking()
    }

    pub fn can_restart(&self) -> bool {
        self.elevation == crate::ElevationState::Ready && !self.view.is_shrinking()
    }

    /// Something stands in place of the list of the programs.
    fn programs_covered(&self) -> bool {
        self.view.programs.removal.is_some() || self.asked_program().is_some()
    }

    /// The program that the user is asked about.
    pub fn asked_program(&self) -> Option<&ListedProgram> {
        let asked = self.programs.asked.as_ref()?;
        let mut programs = self.view.programs.programs.iter();
        programs.find(|listed| listed.program.id == *asked)
    }

    /// Whether a program could be uninstalled now.
    pub fn can_uninstall(&self) -> bool {
        self.uncovered() && !self.at_work() && self.view.programs.listing == Listing::Ready
    }

    pub fn little_use(&self) -> LittleUse {
        self.view.settings.little_use()
    }

    /// What is typed in the search field, which on the page of the programs is for them alone.
    pub fn query(&self) -> &str {
        if self.shown_tab() == Tab::Programs {
            &self.programs.filter.query
        } else {
            &self.search_text
        }
    }

    /// Of the current row, once it is made.
    pub fn picture(&self) -> Option<&Picture> {
        let preview = self.preview.as_ref()?;
        let shown = duplicates::current_copy(self) == Some(preview.of);
        preview.picture.as_deref().filter(|_| shown)
    }

    /// The row may be scrolled out of sight by the time its name is needed.
    fn keep_folder(&mut self) {
        let Some(key) = self.current else {
            self.folder = None;
            return;
        };
        let slot = self.row_slot(key);
        if let Some(row) = slot.and_then(|slot| self.pages.row(slot)) {
            let name = row.cells.name.clone();
            self.folder = row.is_directory.then_some((key, name));
        } else if self.folder.as_ref().is_some_and(|(kept, _)| *kept != key) {
            self.folder = None;
        }
    }

    /// The buttons changed, and a key meant for one of them must not press another.
    fn leave_side_button(&mut self) {
        if matches!(self.focus, Focus::SideAction(_)) {
            self.focus = Focus::List;
        }
    }

    fn show_results(&mut self) {
        self.asking = false;
        self.leave_side_button();
    }

    /// Whether the page is in view, with nothing open over it.
    pub fn uncovered(&self) -> bool {
        self.review.is_none() && self.settings.is_none()
    }

    /// Whether suggestions or duplicates can be looked for now.
    pub fn can_seek(&self) -> bool {
        self.uncovered()
            && self.folders()
            && !self.view.previous
            && !self.view.result_refreshing
            && !self.view.is_shrinking()
            && matches!(self.view.phase, Phase::Ready | Phase::Saving)
    }

    pub fn busy(&self) -> bool {
        !self.choose
            && (self.removing()
                || self.view.result_refreshing
                || self.cancellable()
                || self.view.phase == Phase::Saving)
    }

    pub fn cancellable(&self) -> bool {
        !self.choose
            && !self.has_result()
            && matches!(self.view.phase, Phase::Scanning | Phase::Refreshing)
    }

    pub fn folders(&self) -> bool {
        !self.choose && self.view.scan.is_some()
    }

    pub fn can_search(&self) -> bool {
        self.uncovered()
            && self.folders()
            && !self.busy()
            && self.view.error != Some(Problem::WorkerStopped)
    }

    pub fn can_choose_folder(&self) -> bool {
        !self.removing() && self.view.error != Some(Problem::WorkerStopped)
    }

    pub fn can_sort(&self) -> bool {
        self.folders()
            && !self.beside()
            && !self.removing()
            && !self.view.result_refreshing
            && !self.cancellable()
            && self.view.error != Some(Problem::WorkerStopped)
    }

    pub fn can_use_rows(&self) -> bool {
        self.uncovered() && self.folders() && !self.previous() && !self.waiting_query
    }

    pub fn usable_generation(&self) -> Option<u64> {
        self.view
            .scan
            .filter(|scan| {
                self.can_use_rows()
                    && !self.view.is_shrinking()
                    && matches!(self.view.phase, Phase::Ready | Phase::Saving)
                    && self
                        .pages
                        .shown
                        .as_ref()
                        .is_some_and(|page| page.generation == scan.generation)
            })
            .map(|scan| scan.generation)
    }

    pub fn can_review(&self) -> bool {
        self.view.selection.count > 0 && self.usable_generation().is_some()
    }

    pub fn can_review_row(&self, key: RowKey) -> bool {
        self.can_review()
            || self.usable_generation().is_some()
                && self.view.selection.count == 0
                && (self
                    .row_slot(key)
                    .and_then(|slot| self.pages.row(slot))
                    .is_some_and(|row| row.check == CheckState::Empty)
                    || self.row_slot(key).is_none() && self.current == Some(key))
    }

    /// Something is selected, open or found that a scan would take away.
    fn has_found(&self) -> bool {
        self.view.selection.count > 0
            || self.review.is_some()
            || matches!(
                self.view.suggestions,
                Suggestions::Seeking(_) | Suggestions::Found(_)
            )
            || matches!(
                self.view.duplicates,
                Duplicates::Seeking(_) | Duplicates::Found(_)
            )
    }

    pub fn removing(&self) -> bool {
        self.review
            .as_ref()
            .is_some_and(|review| review.work.is_some())
    }

    pub fn review_input(&self) -> Option<ReviewInput> {
        Some(ReviewInput {
            focus: self.focus,
            confirm: self.review.as_ref()?.confirmable(),
            work: self.review.as_ref()?.work,
            result: self.review.as_ref()?.result(),
        })
    }

    pub fn displayed_sort(&self) -> SortOrder {
        self.pages
            .shown
            .as_ref()
            .map_or(self.sort, |page| page.sort)
    }

    pub fn focus_indicator(&self, focus: Focus) -> bool {
        self.active && self.focus == focus && (self.keyboard_focus || focus == Focus::Search)
    }

    pub fn input_state(&self) -> crate::input::InputState {
        crate::input::InputState {
            focus: self.focus,
            drives: self.choose
                && self.volume_at(self.drive_current).is_some()
                && self.view.error != Some(Problem::WorkerStopped),
            search: self.search_active,
            can_search: self.can_search(),
            can_use_rows: self.can_use_rows() && (!self.beside() || self.map().is_some()),
            map: self.map().is_some(),
            map_folder: self
                .map()
                .and_then(|page| page.folder_at(page.current_tile()?)),
            current: self.current,
            side: self.beside(),
            filter: self.shown_tab() == Tab::Programs && !self.query().is_empty(),
            answer: self.answer(),
            side_row: self.side_row().filter(|_| !self.asking),
        }
    }

    pub fn row_slot(&self, key: RowKey) -> Option<usize> {
        self.pages
            .shown
            .as_ref()?
            .rows
            .iter()
            .position(|row| row.key == key)
    }

    pub fn move_drive(&mut self, movement: RowMove) {
        let count = self.view.volumes.volumes.len() as u64;
        if count == 0 {
            return;
        }
        let limit = u64::from(self.volumes.limit.max(1));
        let rank = self.drive_current;
        self.drive_current = match movement {
            RowMove::Up | RowMove::Left => rank.saturating_sub(1),
            RowMove::Down | RowMove::Right => rank + 1,
            RowMove::PageUp => rank.saturating_sub(limit),
            RowMove::PageDown => rank + limit,
            RowMove::Home => 0,
            RowMove::End => count - 1,
        }
        .min(count - 1);
        self.reveal_drive();
    }

    pub fn reveal_drive(&mut self) {
        let rank = self.drive_current;
        let limit = u64::from(self.volumes.limit.max(1));
        self.volumes.move_to(
            self.volumes
                .first
                .clamp(rank.saturating_sub(limit - 1), rank),
        );
    }

    pub fn notices(&self) -> Vec<TextKey> {
        let mut notices: Vec<_> = self.shell_notice.into_iter().collect();
        let settings = self.view.settings_notice.map(SettingsNote::Notice);
        notices.extend(settings.map(TextKey::Settings));
        notices.extend(self.review_notice.map(TextKey::ReviewError));
        if self.choose {
            notices.extend(
                (self.view.error == Some(Problem::WorkerStopped))
                    .then_some(TextKey::Problem(Problem::WorkerStopped)),
            );
            return notices;
        }
        if self.folders() {
            notices.extend(self.view.error.map(TextKey::Problem));
            notices.extend(self.outdated().then_some(TextKey::PreviousRows));
        }
        notices.extend(self.view.warning.map(TextKey::Warning));
        notices.extend(self.view.fallback.map(TextKey::Fallback));
        notices
    }

    pub fn notice_messages(&self) -> Vec<String> {
        let mut messages: Vec<_> = self
            .notices()
            .into_iter()
            .map(|key| text(self.locale, key))
            .collect();
        let say = |key| text(self.locale, key);
        match self.shown_tab() {
            Tab::Folders | Tab::Map => {}
            Tab::Suggestions => {
                let page = self.suggestion_page().into_iter();
                messages.extend(page.flat_map(suggestions::notes).map(say));
            }
            Tab::Duplicates => {
                let page = self.duplicates_page().into_iter();
                messages.extend(page.flat_map(duplicates::notes).map(say));
            }
            Tab::Programs => messages.extend(programs::notes(self).into_iter().map(say)),
        }
        messages.extend(self.selection_notice.clone());
        messages
    }

    pub fn selection_generation(&self) -> Option<u64> {
        self.view
            .scan
            .filter(|_| self.folders() && self.view.selection.count > 0)
            .map(|scan| scan.generation)
    }

    /// Old rows that no running refresh is about to replace.
    pub fn outdated(&self) -> bool {
        self.view.phase == Phase::Error && self.previous()
    }

    pub fn previous(&self) -> bool {
        self.pages.shown.as_ref().is_some_and(|page| {
            self.view.previous
                || matches!(self.view.phase, Phase::Scanning | Phase::Refreshing)
                || self.view.phase == Phase::Error
                || self
                    .view
                    .scan
                    .is_some_and(|scan| page.generation != scan.generation)
        })
    }

    pub fn volume_at(&self, rank: u64) -> Option<ScanTarget> {
        self.view
            .volumes
            .volumes
            .get(usize::try_from(rank).ok()?)
            .map(|volume| ScanTarget::Volume { key: volume.key })
    }

    fn closed(&mut self) {
        if !self.showing_result() {
            self.close_review();
        }
        self.view.selection = Default::default();
        self.view.error = Some(Problem::WorkerStopped);
        self.view.phase = Phase::Error;
        self.view.previous = self.pages.shown.is_some();
        self.view.progress = None;
        self.view.result_refreshing = false;
        self.refresh_pending = false;
        self.refreshing = false;
    }

    fn clear_rows(&mut self) {
        if let Some(review) = &mut self.review {
            review.behind = None;
        }
        self.close_review();
        self.clear_projection();
    }

    fn clear_projection(&mut self) {
        self.review_notice = None;
        self.pages.reset();
        self.current = None;
        self.search_active = false;
        self.waiting_query = false;
        self.search_text.clear();
        self.folder_position = (0, 0);
        self.tab = Tab::default();
        self.suggestions = SideList::default();
        self.duplicates = SideList::default();
        self.asking = false;
        // The programs are the same on another drive.
        self.programs.asked = None;
        self.left_asked = None;
        self.folder = None;
        self.preview = None;
        self.map_asked = None;
    }

    fn apply(&mut self, event: &Event, view: ViewState, now: Instant) -> bool {
        let correct = self.take(event, view, now);
        self.keep_folder();
        correct
    }

    fn take(&mut self, event: &Event, mut view: ViewState, now: Instant) -> bool {
        let page = view.page.take();
        let review_page = view.review.take();
        let result_page = view.result.take();
        let program = matches!(event, Event::Programs(_))
            .then(|| programs::current(self).map(|listed| listed.program.id.clone()))
            .flatten();
        let covered = self.programs_covered();
        self.view = view;
        match event {
            Event::Volumes { .. } => {
                self.listed = true;
                self.drive_current = self
                    .drive_current
                    .min(self.view.volumes.volumes.len().saturating_sub(1) as u64);
                self.volumes.total =
                    (self.view.volumes.volumes.len() + self.view.volumes.skipped.len()) as u64;
                self.volumes.move_to(self.volumes.first);
            }
            Event::Phase(Phase::Choose) => {
                self.choose = true;
                self.clear_rows();
                self.refresh_pending = false;
                self.refreshing = false;
            }
            Event::Search { current, .. } if !self.waiting_query => self.current = *current,
            Event::Suggestions { .. } => {
                if let Suggestions::Found(page) = &self.view.suggestions {
                    let first = self.suggestions.receive(page);
                    let preselected = page.summary.preselected;
                    if first {
                        self.leave_side_button();
                    }
                    if first && preselected > 0 {
                        let note = SuggestNote::Preselected(preselected);
                        self.selection_notice = Some(text(self.locale, TextKey::Suggest(note)));
                    }
                }
            }
            Event::Duplicates { .. } => {
                if let Duplicates::Found(page) = &self.view.duplicates
                    && self.duplicates.receive(page)
                {
                    self.show_results();
                }
            }
            Event::Programs(told) => {
                let from = self.little_use();
                self.programs.refresh(&self.view.programs, program, from);
                let ended = matches!(told, Told::Uninstalled(_));
                if self.shown_tab() == Tab::Programs
                    && (ended || covered && !self.programs_covered())
                {
                    self.leave_side_button();
                }
                // On what closes it.
                if ended && self.shown_tab() == Tab::Programs && self.focus == Focus::List {
                    self.focus = Focus::SideAction(0);
                }
            }
            Event::Preview { of, picture } => {
                let asked = self.preview.as_mut().filter(|preview| preview.of == *of);
                if let Some(preview) = asked {
                    preview.picture.clone_from(picture);
                }
            }
            Event::Ignored {
                name,
                path: Some(_),
            } if self.view.settings_notice.is_none() => {
                self.selection_notice = Some(will_ignore(self.locale, name));
            }
            Event::JournalEnlarged(result) => {
                if let Some(page) = &mut self.settings
                    && let Some(root) = page.waiting.take()
                {
                    page.outcome = Some(result.map(|journal| (root, journal.limit)));
                }
            }
            Event::Covered(message) => self.selection_notice = Some(message.clone()),
            Event::ReviewPage(_) => {
                if let Some(review) = &mut self.review {
                    review.receive(self.locale, review_page.expect("published review page"));
                }
            }
            Event::ReviewStarted { .. } => {
                self.selection_notice = None;
                if let Some(page) = &mut self.pages.shown {
                    page.suspend_checks();
                }
            }
            Event::ReviewProgress { id, items } => {
                if let Some(review) = self.review.as_mut().filter(|review| review.id == Some(*id))
                    && let Some(work) = &mut review.work
                {
                    work.items = *items;
                }
            }
            Event::ReviewFinished {
                id,
                result,
                refreshing,
            } if self
                .review
                .as_ref()
                .is_some_and(|review| review.id == Some(*id)) =>
            {
                match result {
                    Ok(Some(_)) => {
                        if self.has_result() {
                            // The result of the operation, with what this action changed in it.
                            self.close_review();
                            self.review.as_mut().unwrap().renew();
                        }
                        self.review.as_mut().unwrap().receive_result(
                            self.locale,
                            result_page.expect("published result page"),
                        );
                        self.focus = Focus::Review(ReviewControl::Close);
                        self.keyboard_focus = true;
                        self.refreshing = *refreshing;
                    }
                    Ok(None) => self.close_review(),
                    Err(error) => {
                        self.close_review();
                        self.review_notice = Some(*error);
                    }
                }
            }
            Event::ResultPage(_) => {
                if let Some(review) = &mut self.review {
                    review.receive_result(self.locale, result_page.expect("published result page"));
                }
            }
            Event::JournalPage(page) => {
                if let Some(review) = &mut self.review {
                    review.receive_journal(self.locale, page.clone());
                }
            }
            Event::Shrink {
                stage: Stage::Ended(Ok(done)),
                ..
            } if done.files() > 0 => {
                let shrinking = self.view.shrinking.as_ref();
                self.stale = shrinking.and_then(|shrinking| shrinking.target.clone());
            }
            Event::Stopped => self.closed(),
            _ => {}
        }
        if matches!(event, Event::Ready(_))
            || self.refreshing
                && matches!(event, Event::Failed { .. } | Event::RefreshCancelled { .. })
        {
            self.last_refresh = Some(now);
            self.refreshing = false;
        }
        if matches!(event, Event::Failed { .. } | Event::RefreshCancelled { .. }) {
            self.left_asked = None;
        }
        if self.choose {
            return false;
        }
        if self.view.scan.is_none()
            && self.view.phase == Phase::Error
            && !matches!(event, Event::Stopped)
        {
            self.clear_projection();
        }
        if matches!(event, Event::Page { .. })
            && let Some(page) = page
        {
            // The session has already filtered older viewport requests.
            self.pages.scroll.first = page.first;
            let correct = self.pages.receive(page);
            if !correct {
                self.current = self.view.current;
                self.waiting_query = false;
            }
            return correct;
        }
        false
    }

    fn close_review(&mut self) {
        self.suggestions.forget_request();
        self.duplicates.forget_request();
        if let Some(review) = self.review.take() {
            self.focus = review.return_focus;
            self.review = review.behind.map(|result| *result);
        }
    }

    pub fn showing_result(&self) -> bool {
        self.review.as_ref().is_some_and(Review::result)
    }

    /// Whether a result is open, also behind the list of a permanent action on it.
    pub fn has_result(&self) -> bool {
        self.showing_result()
            || self
                .review
                .as_ref()
                .is_some_and(|review| review.behind.is_some())
    }

    /// Whether the open result offers this permanent action now.
    pub fn can_follow_up(&self, follow_up: FollowUp) -> bool {
        let summary = self.review.as_ref().and_then(Review::summary);
        summary.is_some_and(|summary| self.view.offers(summary, follow_up))
    }

    pub fn can_open_journal(&self) -> bool {
        self.uncovered()
            && (!self.choose || self.listed)
            && !self.cancellable()
            && self.view.error != Some(Problem::WorkerStopped)
    }

    pub fn review_notice(&self) -> Option<String> {
        let error = self.review_notice?;
        Some(text(self.locale, TextKey::ReviewError(error)))
    }
}

pub(crate) struct Controller {
    pub model: Model,
    app: WindowApp,
    actions: Actions,
    search: Debounce,
}

impl Controller {
    pub fn new(app: WindowApp, locale: Locale) -> Self {
        let mut controller = Self {
            app,
            model: Model::new(locale),
            actions: Actions::default(),
            search: Debounce::default(),
        };
        controller.command(Command::ListVolumes);
        controller
    }

    pub fn command(&mut self, command: Command) {
        self.actions.send(command, |command| {
            Self::submit(&mut self.app, &mut self.model, command)
        });
    }

    fn submit(app: &mut WindowApp, model: &mut Model, command: Command) -> Submit {
        let opens = matches!(command, Command::Open(_));
        let refreshes = command == Command::Refresh;
        let changes_selection = matches!(
            command,
            Command::ToggleChecked { .. }
                | Command::ClearSelection { .. }
                | Command::ToggleSuggestion { .. }
                | Command::ToggleCopy { .. }
                | Command::ToggleOtherCopies { .. }
        );
        let sorts = matches!(command, Command::SetSort(_));
        let changes_projection = matches!(command, Command::SetOpen { .. });
        let starts_review = matches!(
            command,
            Command::Review { .. }
                | Command::ReviewSuggestedZip { .. }
                | Command::ReviewFolders { .. }
                | Command::FollowUp { .. }
        );
        let seeks = matches!(
            command,
            Command::Suggest { .. }
                | Command::CancelSuggest
                | Command::FindDuplicates { .. }
                | Command::CancelDuplicates
        );
        let about_programs = matches!(
            command,
            Command::ListPrograms
                | Command::Uninstall(_)
                | Command::StopWaiting
                | Command::DismissUninstall
        );
        let about_shrinking = matches!(
            command,
            Command::Estimate { .. } | Command::Shrink(_) | Command::LeaveShrink
        );
        let starts_journal = matches!(command, Command::Journal { .. });
        let closes_result = matches!(command, Command::CloseResult(_));
        let search = match &command {
            Command::Search { query } => Some(!query.trim().is_empty()),
            _ => None,
        };
        let result = app.submit(command);
        if result == Submit::Closed {
            model.closed();
        }
        if starts_review && result == Submit::Ignored {
            model.close_review();
        }
        if result != Submit::Accepted {
            return result;
        }
        if seeks {
            let view = app.view();
            model.view.suggestions = view.suggestions;
            model.view.duplicates = view.duplicates;
        }
        if about_programs {
            model.view.programs = app.view().programs;
        }
        // What is asked is withdrawn by what would change the same files.
        if about_shrinking || about_programs || starts_review {
            model.view.shrinking = app.view().shrinking;
        }
        if starts_review && let Some(review) = &mut model.review {
            review.id = app.review_id();
        }
        if starts_journal && let Some(review) = &mut model.review {
            review.id = app.journal_id();
        }
        if closes_result {
            model.close_review();
            model.review_notice = None;
        }
        if opens || refreshes {
            model.stale = None;
            model.selection_notice = (model.view.selection.count > 0)
                .then(|| text(model.locale, TextKey::SelectionCleared));
            if refreshes
                && model.selection_notice.is_some()
                && let Some(page) = &mut model.pages.shown
            {
                page.suspend_checks();
            }
        } else if changes_selection {
            model.selection_notice = None;
        }
        if opens {
            model.choose = false;
            model.clear_rows();
            model.last_refresh = None;
            model.refreshing = false;
            model.refresh_pending = false;
        }
        if refreshes {
            // Its list is of the scan that is being replaced.
            model.close_review();
            model.shell_notice = None;
            model.review_notice = None;
            model.refreshing = true;
            if model.search_active {
                model.pages.scroll.first = 0;
            }
        }
        if sorts {
            model.pages.scroll.first = 0;
        }
        if let Some(active) = search {
            let scroll = &mut model.pages.scroll;
            match (model.search_active, active) {
                (false, true) => model.folder_position = (scroll.first, scroll.total),
                (true, false) => (scroll.first, scroll.total) = model.folder_position,
                _ => {}
            }
            if active {
                scroll.first = 0;
                scroll.total = 0;
            }
            model.search_active = active;
            model.waiting_query = true;
        }
        if opens || refreshes || search.is_some() {
            model.view = app.view();
            model.view.page = None;
        }
        if opens || refreshes || search.is_some() || changes_projection {
            Self::viewport(app, model);
        }
        result
    }

    pub fn sort(&mut self, column: SortColumn) {
        // The rows on screen are about to be replaced. Their scroll must stay with them.
        if self.model.can_sort() {
            self.model.sort = next_sort(self.model.sort, column);
            self.command(Command::SetSort(self.model.sort));
        }
    }

    pub fn open(&mut self, target: ScanTarget) {
        if self.model.removing() || self.model.has_result() {
            return;
        }
        self.model.focus = Focus::List;
        self.model.shell_notice = None;
        self.actions
            .0
            .retain(|command| !matches!(command, Command::Open(_)));
        self.search = Debounce::default();
        self.command(Command::Open(target));
    }

    pub fn back(&mut self) {
        if self.model.removing() || self.model.has_result() {
            return;
        }
        self.model.focus = Focus::List;
        self.model.shell_notice = None;
        self.model.selection_notice = None;
        self.app.cancel();
        self.actions.0.clear();
        self.search = Debounce::default();
        self.model.choose = true;
        self.model.refresh_pending = false;
        self.model.refreshing = false;
        self.model.clear_rows();
        self.command(Command::ListVolumes);
    }

    pub fn start_review(&mut self, mode: RemovalMode, row: Option<RowKey>) {
        if self.model.has_result() {
            return;
        }
        let model = &mut self.model;
        let (generation, return_focus, row_if_empty) = if let Some(review) = &model.review {
            if review.work.is_some() || review.kind == mode.into() {
                return;
            }
            let generation = model.view.scan.expect("review scan").generation;
            let return_focus = review.return_focus;
            let row = review.row_if_empty;
            model.focus = Focus::Review(ReviewControl::Mode(mode));
            self.app.cancel_review();
            (generation, return_focus, row)
        } else {
            let Some(generation) = model.usable_generation() else {
                return;
            };
            let row = row.filter(|&row| model.can_review_row(row));
            if model.view.selection.count == 0 && row.is_none() {
                return;
            }
            let return_focus = model.focus;
            model.focus = Focus::Review(ReviewControl::Back);
            model.keyboard_focus = true;
            (generation, return_focus, row)
        };
        self.actions.0.retain(|command| {
            !matches!(command, Command::Review { .. } | Command::ReviewPage { .. })
        });
        self.model.review_notice = None;
        let mut review = Review::new(mode.into(), return_focus, row_if_empty);
        // A zip of a copy would keep what the other copies already keep.
        review.only_mode = self.model.shown_tab() == Tab::Duplicates;
        self.model.review = Some(review);
        self.command(Command::Review {
            generation,
            mode,
            limit: 0,
            row_if_empty,
        });
    }

    /// Asks for the list of a permanent action, over the result that offers it.
    pub fn start_follow_up(&mut self, follow_up: FollowUp) {
        let model = &mut self.model;
        if !model.can_follow_up(follow_up) {
            return;
        }
        let mut result = model.review.take().expect("open result");
        let id = result.id.expect("result id");
        // The page that it was waiting for is not received while the list is open.
        result.forget_request();
        let focus = Focus::Review(ReviewControl::FollowUp(follow_up));
        let mut review = Review::new(ReviewKind::FollowUp(follow_up), focus, None);
        review.behind = Some(Box::new(result));
        model.review = Some(review);
        model.review_notice = None;
        model.focus = Focus::Review(ReviewControl::Back);
        model.keyboard_focus = true;
        self.command(Command::FollowUp {
            result: id,
            follow_up,
            limit: 0,
        });
    }

    pub fn open_journal(&mut self) {
        let model = &mut self.model;
        if !model.can_open_journal() {
            return;
        }
        model.review = Some(Review::journal(model.focus));
        model.focus = Focus::Review(ReviewControl::Close);
        model.keyboard_focus = true;
        self.command(Command::Journal { limit: 0 });
        if self
            .model
            .review
            .as_ref()
            .is_some_and(|review| review.id.is_none())
        {
            // The queue is full: better nothing than a list that opens later by itself.
            self.actions
                .0
                .retain(|command| !matches!(command, Command::Journal { .. }));
            self.model.close_review();
        }
    }

    pub fn leave_review(&mut self) {
        if self.model.showing_result() {
            return;
        }
        if self
            .model
            .review
            .as_ref()
            .is_some_and(|review| review.work.is_some())
        {
            return;
        }
        self.model.close_review();
        self.actions.0.retain(|command| {
            !matches!(
                command,
                Command::Review { .. }
                    | Command::ReviewSuggestedZip { .. }
                    | Command::ReviewFolders { .. }
                    | Command::FollowUp { .. }
                    | Command::ReviewPage { .. }
                    | Command::AnswerReview { .. }
            )
        });
        self.app.cancel_review();
        self.seek();
    }

    pub fn open_settings(&mut self) {
        let model = &mut self.model;
        if model.uncovered() {
            model.settings = Some(SettingsPage::new(model.focus));
            model.focus = Focus::Settings(SettingsControl::List);
            self.ask_journals();
        }
    }

    /// From the question it goes back to the settings.
    pub fn close_settings(&mut self) {
        if let Some(page) = &mut self.model.settings
            && page.answered().is_some()
        {
            self.model.focus = Focus::Settings(SettingsControl::List);
            return;
        }
        if let Some(page) = self.model.settings.take() {
            self.model.focus = page.return_focus;
            self.app.dismiss_settings_notice();
            self.model.view.settings_notice = None;
            self.seek();
        }
    }

    /// Does what a control of a row says, by default of the current one.
    pub fn change_setting(&mut self, rank: Option<u64>, step: Step) {
        let model = &mut self.model;
        let Some(page) = &mut model.settings else {
            return;
        };
        page.rank = rank.unwrap_or(page.rank);
        match settings::change(&model.view, page, page.rank, step) {
            Some(Change::Setting(change)) => self.apply_setting(change),
            Some(Change::Enlarge(of)) => {
                page.ask(of);
                // The button that changes nothing is the one a key finds.
                model.focus = Focus::Settings(SettingsControl::Close);
            }
            Some(Change::NewSize(size)) => {
                if let Some(asked) = &mut page.enlarging {
                    asked.to = size;
                }
            }
            None => {}
        }
    }

    /// The other button of the page: the initial values, or the yes to its question.
    pub fn reset_settings(&mut self) {
        let Some(page) = &mut self.model.settings else {
            return;
        };
        let Some(asked) = page.answered() else {
            return self.apply_setting(SettingChange::Reset);
        };
        self.model.focus = Focus::Settings(SettingsControl::List);
        if let Some(enlargement) = asked.of.enlarge(asked.to) {
            page.waiting = Some(asked.of.root);
            self.command(Command::EnlargeJournal(enlargement));
        }
    }

    /// Asks once for the change journals, when nothing keeps the worker.
    fn ask_journals(&mut self) {
        let model = &mut self.model;
        let can_ask = model.view.elevated && model.listed && !model.cancellable();
        if let Some(page) = &mut model.settings
            && can_ask
            && !page.asked_journals
        {
            page.asked_journals = true;
            self.command(Command::ChangeJournals);
        }
    }

    fn apply_setting(&mut self, change: SettingChange) {
        if let Some(page) = &mut self.model.settings {
            page.outcome = None;
        }
        self.app.change_setting(change);
        let view = self.app.view();
        let shown = &mut self.model.view;
        shown.settings = view.settings;
        shown.settings_notice = view.settings_notice;
        shown.suggestions = view.suggestions;
        shown.duplicates = view.duplicates;
        self.model.asking = false;
    }

    pub fn show_tab(&mut self, tab: Tab) {
        self.model.tab = tab;
        if tab != Tab::Map && self.model.map_asked.take().is_some() {
            self.actions
                .0
                .retain(|command| !matches!(command, Command::Map(_)));
            self.model.view.map = None;
            self.command(Command::Map(MapCommand::Hide));
        }
        self.model.asking = false;
        self.model.programs.asked = None;
        self.model.left_asked = None;
        self.seek();
    }

    /// Looks for suggestions if their page is open and nobody has looked yet.
    fn seek(&mut self) {
        if self.model.shown_tab() == Tab::Suggestions
            && self.model.view.suggestions == Suggestions::None
        {
            self.suggest();
        }
        // As soon as there is a scan, where the folders of the programs are told from the others.
        let scanned = matches!(self.model.view.phase, Phase::Ready | Phase::Saving);
        if (scanned || self.model.shown_tab() == Tab::Programs)
            && self.model.view.programs.listing == Listing::None
        {
            self.list_programs();
        }
    }

    pub fn list_programs(&mut self) {
        if !self.actions.0.contains(&Command::ListPrograms) {
            self.command(Command::ListPrograms);
        }
    }

    pub fn filter_programs(&mut self, change: impl FnOnce(&mut ProgramsList)) {
        let model = &mut self.model;
        change(&mut model.programs);
        let from = model.little_use();
        model.programs.filter(&model.view.programs, from);
    }

    /// Opens the page of the programs on this one.
    pub fn show_program(&mut self, id: &ProgramId) {
        self.show_tab(Tab::Programs);
        let programs = self.model.view.programs.programs.iter();
        let mut kinds = programs.filter(|listed| listed.program.id == *id);
        let Some(kind) = kinds.next().map(|listed| listed.program.kind) else {
            return;
        };
        self.filter_programs(|programs| {
            programs.filter.query.clear();
            programs.filter.components |= kind == ProgramKind::Component;
        });
        let model = &mut self.model;
        model.programs.choose(&model.view.programs, id);
        model.focus = Focus::List;
    }

    pub fn program_folder(&self) -> Option<ShellTask> {
        let folder = programs::current(&self.model)?.program.folder.as_ref()?;
        Some(ShellTask::Path {
            parts: vec![folder.clone().into_bytes()],
            folder: true,
            action: PathAction::OpenInExplorer,
        })
    }

    /// Reviews what the last program left, in a scan from after it was removed.
    pub fn review_left(&mut self, now: Instant) {
        if !self.model.left_here().is_empty()
            && let Some(generation) = self.model.usable_generation()
        {
            self.model.left_asked = Some(generation);
            self.refresh(RefreshTrigger::Manual, now);
        }
    }

    fn start_left_review(&mut self) {
        let model = &mut self.model;
        let old = model.left_asked;
        let Some(generation) = model.usable_generation().filter(|now| Some(*now) != old) else {
            return;
        };
        model.left_asked = None;
        let paths = model.left_here();
        if paths.is_empty() || !model.uncovered() {
            return;
        }
        let mut review = Review::new(RemovalMode::Recycle.into(), Focus::SideAction(0), None);
        review.only_mode = true;
        model.review = Some(review);
        model.review_notice = None;
        model.focus = Focus::Review(ReviewControl::Back);
        model.keyboard_focus = true;
        self.command(Command::ReviewFolders {
            generation,
            paths,
            limit: 0,
        });
    }

    /// Looks at how much a folder could shrink, or how much it would grow, and then asks.
    pub fn estimate(&mut self, way: Way, what: ToShrink, name: String) {
        if !self.model.can_shrink() {
            return;
        }
        self.command(Command::Estimate { way, what, name });
        if self.model.view.shrinking.is_some() {
            self.model.focus = Focus::Shrink(0);
            self.model.keyboard_focus = true;
        }
    }

    pub fn estimate_program(&mut self, way: Way) {
        let listed = programs::current(&self.model);
        let program = listed.map(|listed| listed.program.clone());
        if let Some(program) = program.filter(|program| self.model.shrinkable_program(program))
            && let Some(folder) = program.folder
        {
            self.estimate(way, ToShrink::Folders(vec![folder]), program.name);
        }
    }

    /// Asks about one of the folders that a search found worth it, or about all of them.
    pub fn estimate_advised(&mut self, id: SuggestId, number: Option<u32>) {
        let name = match &self.model.suggestions.detail {
            Some(SuggestionRow::Shrink(folder)) if Some(folder.number) == number => {
                folder.name.clone()
            }
            Some(SuggestionRow::Shrinks(sums)) if number.is_none() => {
                let all = ShrinkNote::Programs(sums.folders);
                text(self.model.locale, TextKey::Shrink(all))
            }
            _ => return,
        };
        self.estimate(Way::Compress, ToShrink::Advised { id, number }, name);
    }

    pub fn press_shrink(&mut self, press: ShrinkPress) {
        self.command(match press {
            ShrinkPress::Leave => Command::LeaveShrink,
            ShrinkPress::Start(id) => Command::Shrink(id),
        });
        // On what stops it, or back where there is nothing more to press.
        self.model.focus = match self.model.view.shrinking {
            Some(_) => Focus::Shrink(0),
            None => Focus::List,
        };
    }

    /// Scans again what was compressed, as soon as nothing is lost by it.
    fn renew_stale(&mut self, now: Instant) {
        let model = &self.model;
        let free = model.stale.is_some()
            && model.stale == model.view.target
            && model.usable_generation().is_some()
            && !model.busy()
            && !model.has_found();
        if free {
            self.refresh(RefreshTrigger::Manual, now);
        }
    }

    /// How the last removal ended was read.
    pub fn close_removal(&mut self) {
        self.model.focus = Focus::List;
        self.command(Command::DismissUninstall);
    }

    /// Shows what the search field searches in: the folders, or the programs on their page.
    pub fn show_searched(&mut self) {
        if self.model.shown_tab() != Tab::Programs {
            self.show_tab(Tab::Folders);
        }
    }

    /// Asks the user about the current program, with the focus on what changes nothing.
    pub fn ask_uninstall(&mut self) {
        if !self.model.can_uninstall() {
            return;
        }
        let asked = programs::current(&self.model).map(|listed| listed.program.id.clone());
        self.model.programs.asked = asked;
        self.model.focus = Focus::SideAction(0);
    }

    pub fn answer_uninstall(&mut self, yes: bool) {
        self.model.focus = Focus::List;
        let asked = self.model.programs.asked.take();
        if let Some(id) = asked.filter(|_| yes && self.model.can_uninstall()) {
            self.command(Command::Uninstall(id));
        }
    }

    pub fn suggest(&mut self) {
        let waiting = |command: &Command| matches!(command, Command::Suggest { .. });
        if self.model.can_seek() && !self.actions.0.iter().any(waiting) {
            let limit = self.model.suggestions.scroll.limit;
            self.command(Command::Suggest { limit });
        }
    }

    pub fn find_duplicates(&mut self, within: Option<RowKey>) {
        let waiting = |command: &Command| matches!(command, Command::FindDuplicates { .. });
        if self.model.can_seek() && !self.actions.0.iter().any(waiting) {
            self.model.asking = false;
            let limit = self.model.duplicates.scroll.limit;
            self.command(Command::FindDuplicates { within, limit });
        }
    }

    /// Chooses again where to look for duplicates, or goes back to those that were found.
    pub fn ask_where(&mut self, asking: bool) {
        if asking {
            self.model.asking = true;
            self.model.focus = Focus::SideAction(0);
        } else {
            self.model.show_results();
        }
    }

    /// Stops the search of the page that is shown.
    pub fn stop_seeking(&mut self) {
        match self.model.shown_tab() {
            Tab::Folders | Tab::Map => {}
            Tab::Suggestions => self.command(Command::CancelSuggest),
            Tab::Duplicates => self.command(Command::CancelDuplicates),
            Tab::Programs => {}
        }
    }

    /// Asks for the picture of a copy, unless it is the one last asked for.
    pub fn show_preview(&mut self, of: CopyId, size: (u32, u32)) {
        let asked = self.model.preview.as_ref();
        if asked.is_some_and(|preview| (preview.of, preview.size) == (of, size)) {
            return;
        }
        self.model.preview = Some(Preview {
            of,
            size,
            picture: None,
        });
        self.actions
            .0
            .retain(|command| !matches!(command, Command::Preview { .. }));
        let (width, height) = size;
        self.command(Command::Preview { of, width, height });
    }

    pub fn request_side(&mut self) {
        match self.model.with_side(|side| side.request()).flatten() {
            Some((PageId::Suggestions(id), viewport)) => {
                self.command(Command::SuggestPage { id, viewport });
            }
            Some((PageId::Duplicates(id), viewport)) => {
                self.command(Command::DuplicatesPage { id, viewport });
            }
            // All of them are here.
            Some((PageId::Programs(_), _)) | None => {}
        }
    }

    pub fn side_geometry(&mut self, limit: u16) {
        match self.model.shown_tab() {
            Tab::Folders | Tab::Map => {}
            Tab::Suggestions => self.model.suggestions.resize(limit),
            Tab::Duplicates => self.model.duplicates.resize(limit),
            Tab::Programs => self.model.programs.list.resize(limit),
        }
        self.request_side();
    }

    /// Asks for the map when it is opened, and again for each size it gets.
    pub fn map_geometry(&mut self, width: f32, height: f32) {
        let asked = Some((self.model.view.session, width, height));
        let waiting = |command: &Command| matches!(command, Command::Map(MapCommand::Show { .. }));
        if self.model.map_asked == asked || !self.model.can_use_rows() {
            return;
        }
        self.actions.0.retain(|command| !waiting(command));
        self.model.map_asked = asked;
        self.command(Command::Map(MapCommand::Show { width, height }));
    }

    pub fn move_map(&mut self, towards: Towards) {
        let tile = |page: &MapPage| page.tiles[page.next(towards)?].key;
        if let Some(key) = self.model.map().and_then(tile) {
            self.command(Command::Map(MapCommand::Current(key)));
        }
    }

    pub fn move_side(&mut self, movement: RowMove) {
        self.model.with_side(|side| side.navigate(movement));
        self.request_side();
    }

    /// Makes the row current. Fails if the list is of another search.
    pub fn choose_side(&mut self, id: PageId, rank: u64) -> bool {
        let chosen = self.model.with_side(|side| side.choose(id, rank));
        self.request_side();
        chosen == Some(true)
    }

    /// Does what the button of a group says, and shows the row that it is of.
    pub fn choose_others(&mut self, id: DuplicatesId, group: u32, clear: bool) {
        let clear = Some(clear);
        self.command(Command::ToggleOtherCopies { id, group, clear });
        self.choose_side(PageId::Duplicates(id), self.model.duplicates.current);
    }

    pub fn check_side(&mut self, id: PageId, rank: u64) {
        if !self.model.can_use_rows() || !self.choose_side(id, rank) {
            return;
        }
        let model = &self.model;
        let command = match id {
            PageId::Suggestions(id) => {
                let row = model.suggestion_page().and_then(|page| page.row_at(rank));
                let (index, item) = match row {
                    Some(SuggestionRow::Suggestion(suggested)) => (suggested.index, None),
                    Some(SuggestionRow::Item {
                        suggestion, item, ..
                    }) => (*suggestion, Some(*item)),
                    _ => return,
                };
                Command::ToggleSuggestion { id, index, item }
            }
            PageId::Duplicates(id) => {
                let row = model.duplicates_page().and_then(|page| page.row_at(rank));
                match row {
                    Some(&DuplicateRow::Group { index, .. }) => Command::ToggleOtherCopies {
                        id,
                        group: index,
                        clear: None,
                    },
                    Some(&DuplicateRow::Copy { group, copy, .. }) => {
                        Command::ToggleCopy { id, group, copy }
                    }
                    None => return,
                }
            }
            PageId::Programs(_) => return,
        };
        self.command(command);
    }

    pub fn open_side(&mut self, id: PageId, rank: u64, open: Option<bool>) {
        if !self.choose_side(id, rank) {
            return;
        }
        let model = &self.model;
        // Whether the row is open, or else how far above it is the one that holds it.
        let (index, is_open) = match id {
            PageId::Suggestions(_) => {
                match model.suggestion_page().and_then(|page| page.row_at(rank)) {
                    Some(SuggestionRow::Suggestion(suggested)) => {
                        (suggested.index, Ok(suggested.open))
                    }
                    Some(SuggestionRow::Item { item, .. }) => (0, Err(u64::from(*item) + 1)),
                    Some(SuggestionRow::Shrinks(sums)) => (SHRINKS, Ok(sums.open)),
                    Some(SuggestionRow::Shrink(folder)) => (0, Err(u64::from(folder.place) + 1)),
                    Some(SuggestionRow::Programs { .. }) if open.is_none() => {
                        return self.show_tab(Tab::Programs);
                    }
                    _ => return,
                }
            }
            PageId::Duplicates(_) => {
                match model.duplicates_page().and_then(|page| page.row_at(rank)) {
                    Some(&DuplicateRow::Group { index, open, .. }) => (index, Ok(open)),
                    Some(&DuplicateRow::Copy { copy, .. }) => (0, Err(u64::from(copy) + 1)),
                    None => return,
                }
            }
            PageId::Programs(_) => return,
        };
        match is_open {
            Ok(is_open) => {
                let open = open.unwrap_or(!is_open);
                if open != is_open {
                    self.command(match id {
                        PageId::Suggestions(id) => Command::SetSuggestionOpen {
                            id,
                            index,
                            open,
                            viewport: self.model.suggestions.viewport(),
                        },
                        PageId::Duplicates(id) => Command::SetGroupOpen {
                            id,
                            index,
                            open,
                            viewport: self.model.duplicates.viewport(),
                        },
                        PageId::Programs(_) => return,
                    });
                }
            }
            // As in a tree, back to what holds the row.
            Err(above) if open == Some(false) => {
                self.choose_side(id, rank - above);
            }
            Err(_) => {}
        }
    }

    /// Reviews the zips of one suggestion, without what is selected.
    pub fn start_suggested_zip(&mut self, id: SuggestId, index: u32) {
        let model = &mut self.model;
        let Some(generation) = model.usable_generation() else {
            return;
        };
        let mut review = Review::new(RemovalMode::Zip.into(), Focus::SideAction(0), None);
        review.only_mode = true;
        model.review = Some(review);
        model.review_notice = None;
        model.focus = Focus::Review(ReviewControl::Back);
        model.keyboard_focus = true;
        self.command(Command::ReviewSuggestedZip {
            generation,
            id,
            index,
            limit: 0,
        });
    }

    pub fn close_result(&mut self, now: Instant) {
        if !self.model.showing_result() {
            return;
        }
        let journal = self.model.review.as_ref().is_some_and(Review::is_journal);
        if self.model.view.error == Some(Problem::WorkerStopped) {
            self.model.close_review();
        } else if journal {
            let id = self.model.review.as_ref().and_then(|review| review.id);
            self.model.close_review();
            self.command(Command::CloseJournal(id.expect("journal id")));
        } else if let Some(id) = self.model.review.as_ref().and_then(|review| review.id) {
            self.command(Command::CloseResult(id));
            // Of the folders that it left, which are told no more.
            if self.model.shown_tab() == Tab::Programs {
                self.command(Command::DismissUninstall);
            }
        }
        if !self.model.showing_result()
            && !self.model.busy()
            && std::mem::take(&mut self.model.refresh_pending)
        {
            self.refresh(RefreshTrigger::Manual, now);
        }
        self.seek();
    }

    pub fn confirm_review(&mut self, id: ReviewId) {
        if let Some(review) = &mut self.model.review
            && review.confirmable() == Some(id)
        {
            review.work = Some(ReviewWork::default());
            self.model.keyboard_focus = true;
            self.model.focus = Focus::Review(ReviewControl::Cancel);
            self.command(Command::AnswerReview { id, accept: true });
        }
    }

    pub fn move_review(&mut self, movement: RowMove) {
        if let Some(review) = &mut self.model.review {
            review.navigate(movement);
            self.request_review_page();
        }
    }

    pub fn request_review_page(&mut self) {
        if let Some(review) = &mut self.model.review
            && let Some((id, viewport)) = review.request()
        {
            let command = if review.is_journal() {
                Command::JournalPage { id, viewport }
            } else if review.result() {
                Command::ResultPage { id, viewport }
            } else {
                Command::ReviewPage { id, viewport }
            };
            self.command(command);
        }
    }

    pub fn review_geometry(&mut self, limit: u16) {
        if let Some(review) = &mut self.model.review {
            review.resize(limit);
            self.request_review_page();
        }
    }

    pub fn cancel(&mut self) {
        if self.model.removing() {
            self.stop_removal(StopRequest::Cancel);
        } else if self.app.submit(Command::Cancel) == Submit::Closed {
            self.model.closed();
        }
    }

    pub fn close_when_stopped(&mut self) -> bool {
        if !self.model.at_work() {
            return false;
        }
        self.model.closing = true;
        if self.model.view.is_shrinking() {
            self.command(Command::LeaveShrink);
        }
        self.stop_removal(StopRequest::Close);
        true
    }

    fn stop_removal(&mut self, stop: StopRequest) {
        if let Some(work) = self
            .model
            .review
            .as_mut()
            .and_then(|review| review.work.as_mut())
        {
            if work.stop.is_none() {
                self.app.cancel_removal();
            }
            if work.stop.is_none() || stop == StopRequest::Close {
                work.stop = Some(stop);
            }
        }
    }

    pub fn activated(&mut self, modal: bool, now: Instant) -> bool {
        if modal {
            return false;
        }
        self.refresh(RefreshTrigger::Return, now);
        true
    }

    pub fn shell_result(&mut self, result: Result<(), TextKey>) {
        self.model.shell_notice = result.err();
    }

    pub fn refresh(&mut self, trigger: RefreshTrigger, now: Instant) {
        if self.model.view.error == Some(Problem::WorkerStopped) {
            return;
        }
        // It would take away the question, or it has to wait for the end of the work.
        let shrinking = self.model.view.shrinking.as_ref();
        if shrinking.is_some_and(|it| {
            it.is_working() || trigger == RefreshTrigger::Return && !it.has_ended()
        }) && !self.model.choose
        {
            return;
        }
        if self.model.has_result() {
            self.model.refresh_pending |= trigger == RefreshTrigger::Manual;
            return;
        }
        if trigger == RefreshTrigger::Manual {
            self.model.shell_notice = None;
            if self
                .model
                .review
                .as_ref()
                .is_some_and(|review| review.work.is_some())
            {
                return;
            }
            self.leave_review();
        }
        if self.model.choose && trigger == RefreshTrigger::Manual {
            if !self.actions.0.contains(&Command::ListVolumes) {
                self.command(Command::ListVolumes);
            }
            return;
        }
        let model = &self.model;
        let state = RefreshState {
            has_target: !model.choose && model.view.target.is_some(),
            quick_volume: !model.choose
                && model
                    .view
                    .scan
                    .is_some_and(|scan| scan.method == Method::FileIndex)
                && model.view.error.is_none()
                && matches!(model.view.target, Some(ScanTarget::Volume { .. })),
            busy: model.busy() || self.actions.0.contains(&Command::Refresh),
            has_selection: model.has_found(),
            since_refresh: model
                .last_refresh
                .map(|end| now.saturating_duration_since(end)),
        };
        match on_refresh_trigger(state, trigger) {
            RefreshDecision::Start => self.command(Command::Refresh),
            RefreshDecision::Queue => self.model.refresh_pending = true,
            RefreshDecision::Ignore => {}
        }
    }

    /// Returns whether the page that is shown has changed at once.
    pub fn edit(&mut self, text: String, now: Instant) -> bool {
        if self.model.shown_tab() == Tab::Programs {
            let changed = self.model.can_search() && self.model.query() != text;
            if changed {
                self.filter_programs(|programs| programs.filter.query = text);
            }
            return changed;
        }
        if self.model.can_search() && self.model.search_text != text {
            self.model.search_text.clone_from(&text);
            self.actions
                .0
                .retain(|command| !matches!(command, Command::Search { .. }));
            self.search.edit(text, now);
        }
        false
    }

    pub fn clear_search(&mut self) {
        if self.model.shown_tab() == Tab::Programs {
            return self.filter_programs(|programs| programs.filter.query.clear());
        }
        self.search = Debounce::default();
        self.model.search_text.clear();
        self.actions
            .0
            .retain(|command| !matches!(command, Command::Search { .. }));
        if self.model.search_active {
            self.command(Command::Search {
                query: String::new(),
            });
        }
    }

    pub fn search_due(&self) -> Option<Instant> {
        self.search.due.filter(|_| self.can_send_search())
    }

    pub fn search_tick(&mut self, now: Instant) {
        if self.can_send_search()
            && let Some(query) = self.search.take(now)
        {
            self.command(Command::Search { query });
        }
    }

    fn can_send_search(&self) -> bool {
        self.model.can_search() && !self.actions.0.contains(&Command::Refresh)
    }

    pub fn geometry(&mut self, rows: u16, volumes: u16) {
        self.model.volumes.limit = volumes;
        self.model.volumes.move_to(self.model.volumes.first);
        if self.model.pages.resize(rows)
            && !self.model.choose
            && self.model.view.error != Some(Problem::WorkerStopped)
        {
            self.request_page();
        }
    }

    pub fn request_page(&mut self) {
        Self::viewport(&mut self.app, &mut self.model);
    }

    fn viewport(app: &mut WindowApp, model: &mut Model) {
        if app.submit(Command::Viewport(model.pages.request())) == Submit::Closed {
            model.closed();
        }
    }

    // Returns whether the frame changed and whether to post a continuation.
    pub fn events(&mut self, now: Instant) -> (bool, bool, Vec<ShellRequest>) {
        let mut remaining = EVENT_BATCH;
        let mut dirty = false;
        let mut correct = false;
        let mut shell = Vec::new();
        while let Some(envelope) = self.app.try_event_in(&mut remaining) {
            if envelope.event == Event::ActionSpace {
                self.actions
                    .space(|command| Self::submit(&mut self.app, &mut self.model, command));
            } else if let Event::RowPath {
                parts,
                folder,
                action,
                ..
            } = envelope.event
            {
                shell.push(ShellRequest {
                    session: envelope.session,
                    task: ShellTask::Path {
                        parts,
                        folder,
                        action,
                    },
                });
            } else {
                correct |= self.model.apply(&envelope.event, self.app.view(), now);
            }
            dirty = true;
        }
        if correct {
            self.request_page();
        }
        if self.model.refresh_pending
            && !self.model.busy()
            && !self.model.has_result()
            && !self.actions.0.contains(&Command::Refresh)
        {
            self.model.refresh_pending = false;
            self.refresh(RefreshTrigger::Manual, now);
        }
        if self.model.left_asked.is_some() {
            self.start_left_review();
        }
        self.renew_stale(now);
        self.ask_journals();
        self.seek();
        (dirty, remaining == 0, shell)
    }
}

#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;
