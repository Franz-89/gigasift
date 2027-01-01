use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use unhoard_app::{
    CheckState, Command, Event, PathAction, Phase, Problem, RowKey, RowMove, SortColumn, SortOrder,
    Submit, ViewState, WindowApp,
    host::ScanTarget,
    removal::{FollowUp, RemovalError, RemovalMode, ReviewId, ReviewKind},
    suggest::{SuggestId, SuggestionPage, SuggestionRow, Suggestions},
    text::{Locale, SuggestNote, TextKey, text},
};
use unhoard_core::scan::Method;

use crate::{
    background::{EVENT_BATCH, ShellRequest, ShellTask},
    grid::{PageWindow, Scroll},
    input::{Focus, next_sort},
    review::{Review, ReviewControl, ReviewInput, ReviewWork, StopRequest},
    suggestions::{SuggestionList, notes, row_at},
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
    pub suggestions: SuggestionList,
}

impl Model {
    pub(crate) fn new(locale: Locale) -> Self {
        Self {
            elevation: crate::ElevationState::Elevated,
            locale,
            view: ViewState::default(),
            pages: PageWindow::default(),
            review: None,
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
            suggestions: SuggestionList::default(),
        }
    }

    /// The page of the suggestions is shown in place of the folders.
    pub fn suggesting(&self) -> bool {
        self.suggestions.active && self.folders()
    }

    pub fn suggestion_page(&self) -> Option<&SuggestionPage> {
        match &self.view.suggestions {
            Suggestions::Found(page) => Some(page),
            _ => None,
        }
    }

    pub fn can_suggest(&self) -> bool {
        self.review.is_none()
            && self.folders()
            && !self.view.previous
            && !self.view.result_refreshing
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
        self.review.is_none()
            && self.folders()
            && !self.busy()
            && self.view.error != Some(Problem::WorkerStopped)
    }

    pub fn can_choose_folder(&self) -> bool {
        !self.removing() && self.view.error != Some(Problem::WorkerStopped)
    }

    pub fn can_sort(&self) -> bool {
        self.folders()
            && !self.suggesting()
            && !self.removing()
            && !self.view.result_refreshing
            && !self.cancellable()
            && self.view.error != Some(Problem::WorkerStopped)
    }

    pub fn can_use_rows(&self) -> bool {
        self.review.is_none() && self.folders() && !self.previous() && !self.waiting_query
    }

    pub fn usable_generation(&self) -> Option<u64> {
        self.view
            .scan
            .filter(|scan| {
                self.can_use_rows()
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
            can_use_rows: self.can_use_rows() && !self.suggesting(),
            current: self.current,
            suggesting: self.suggesting(),
            suggestion: self
                .suggestion_page()
                .filter(|page| page.total > 0)
                .map(|page| (page.id, self.suggestions.current)),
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
        if self.suggesting()
            && let Some(page) = self.suggestion_page()
        {
            messages.extend(notes(page).map(|key| text(self.locale, key)));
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
        self.suggestions = SuggestionList::default();
    }

    fn apply(&mut self, event: &Event, mut view: ViewState, now: Instant) -> bool {
        let page = view.page.take();
        let review_page = view.review.take();
        let result_page = view.result.take();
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
                    if first && page.summary.preselected > 0 {
                        let note = SuggestNote::Preselected(page.summary.preselected);
                        self.selection_notice = Some(text(self.locale, TextKey::Suggest(note)));
                    }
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
        self.review.is_none()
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
        );
        let sorts = matches!(command, Command::SetSort(_));
        let changes_projection = matches!(command, Command::SetOpen { .. });
        let starts_review = matches!(
            command,
            Command::Review { .. } | Command::ReviewSuggestedZip { .. } | Command::FollowUp { .. }
        );
        let seeks = matches!(command, Command::Suggest { .. } | Command::CancelSuggest);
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
            model.view.suggestions = app.view().suggestions;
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
        self.model.review = Some(Review::new(mode.into(), return_focus, row_if_empty));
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
                    | Command::FollowUp { .. }
                    | Command::ReviewPage { .. }
                    | Command::AnswerReview { .. }
            )
        });
        self.app.cancel_review();
        self.seek();
    }

    pub fn show_tab(&mut self, suggestions: bool) {
        self.model.suggestions.active = suggestions;
        self.seek();
    }

    /// Looks for suggestions if their page is open and nobody has looked yet.
    fn seek(&mut self) {
        if self.model.suggesting() && self.model.view.suggestions == Suggestions::None {
            self.suggest();
        }
    }

    pub fn suggest(&mut self) {
        let waiting = |command: &Command| matches!(command, Command::Suggest { .. });
        if self.model.can_suggest() && !self.actions.0.iter().any(waiting) {
            let limit = self.model.suggestions.scroll.limit;
            self.command(Command::Suggest { limit });
        }
    }

    pub fn stop_suggesting(&mut self) {
        self.command(Command::CancelSuggest);
    }

    pub fn request_suggestions(&mut self) {
        if let Suggestions::Found(page) = &self.model.view.suggestions
            && let Some(viewport) = self.model.suggestions.request(page)
        {
            let id = page.id;
            self.command(Command::SuggestPage { id, viewport });
        }
    }

    pub fn suggestion_geometry(&mut self, limit: u16) {
        self.model.suggestions.resize(limit);
        self.request_suggestions();
    }

    pub fn move_suggestion(&mut self, movement: RowMove) {
        if let Suggestions::Found(page) = &self.model.view.suggestions {
            self.model.suggestions.navigate(movement, page);
            self.request_suggestions();
        }
    }

    /// Makes the row current. Fails if the list is of another search.
    pub fn choose_suggestion(&mut self, id: SuggestId, rank: u64) -> bool {
        let Suggestions::Found(page) = &self.model.view.suggestions else {
            return false;
        };
        if page.id != id || rank >= page.total {
            return false;
        }
        self.model.suggestions.set_current(rank, page);
        self.request_suggestions();
        true
    }

    fn suggestion(&self, rank: u64) -> Option<&SuggestionRow> {
        row_at(self.model.suggestion_page()?, rank)
    }

    pub fn check_suggestion(&mut self, id: SuggestId, rank: u64) {
        if !self.model.can_use_rows() || !self.choose_suggestion(id, rank) {
            return;
        }
        let (index, item) = match self.suggestion(rank) {
            Some(SuggestionRow::Suggestion(suggested)) => (suggested.index, None),
            Some(SuggestionRow::Item {
                suggestion, item, ..
            }) => (*suggestion, Some(*item)),
            _ => return,
        };
        self.command(Command::ToggleSuggestion { id, index, item });
    }

    pub fn open_suggestion(&mut self, id: SuggestId, rank: u64, open: Option<bool>) {
        if !self.choose_suggestion(id, rank) {
            return;
        }
        match self.suggestion(rank) {
            Some(SuggestionRow::Suggestion(suggested)) => {
                let open = open.unwrap_or(!suggested.open);
                if open != suggested.open {
                    let command = Command::SetSuggestionOpen {
                        id,
                        index: suggested.index,
                        open,
                        viewport: self.model.suggestions.viewport(),
                    };
                    self.command(command);
                }
            }
            // As in a tree, back to what holds the item.
            Some(SuggestionRow::Item { item, .. }) if open == Some(false) => {
                let parent = rank - u64::from(*item) - 1;
                self.choose_suggestion(id, parent);
            }
            _ => {}
        }
    }

    /// Reviews the zips of one suggestion, without what is selected.
    pub fn start_suggested_zip(&mut self, id: SuggestId, index: u32) {
        let model = &mut self.model;
        let Some(generation) = model.usable_generation() else {
            return;
        };
        let mut review = Review::new(RemovalMode::Zip.into(), Focus::SuggestAction, None);
        review.suggested = true;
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
        if !self.model.removing() {
            return false;
        }
        self.model.closing = true;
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
            has_selection: model.view.selection.count > 0
                || model.review.is_some()
                || matches!(
                    model.view.suggestions,
                    Suggestions::Seeking(_) | Suggestions::Found(_)
                ),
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

    pub fn edit(&mut self, text: String, now: Instant) {
        if self.model.can_search() && self.model.search_text != text {
            self.model.search_text.clone_from(&text);
            self.actions
                .0
                .retain(|command| !matches!(command, Command::Search { .. }));
            self.search.edit(text, now);
        }
    }

    pub fn clear_search(&mut self) {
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
        self.seek();
        (dirty, remaining == 0, shell)
    }
}

#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;
