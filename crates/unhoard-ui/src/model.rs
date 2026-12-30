use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use unhoard_app::{
    Command, Event, Phase, Problem, RowKey, Submit, ViewState, WindowApp,
    host::ScanTarget,
    text::{Locale, TextKey},
};
use unhoard_core::scan::{FullScanReason, Method};

use crate::{
    background::EVENT_BATCH,
    grid::{PageWindow, Scroll},
};

const RETURN_PAUSE: Duration = Duration::from_secs(3);
pub(crate) const SEARCH_PAUSE: Duration = Duration::from_millis(180);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefreshState {
    pub has_target: bool,
    /// A volume with a valid scan by its file index, so that its changes are read at once.
    pub quick_volume: bool,
    pub busy: bool,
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

#[derive(Clone)]
pub(crate) struct Model {
    pub locale: Locale,
    pub view: ViewState,
    pub pages: PageWindow,
    pub volumes: Scroll,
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
}

impl Model {
    pub(crate) fn new(locale: Locale) -> Self {
        Self {
            locale,
            view: ViewState::default(),
            pages: PageWindow::default(),
            volumes: Scroll::default(),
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
        }
    }

    pub fn busy(&self) -> bool {
        !self.choose && (self.cancellable() || self.view.phase == Phase::Saving)
    }

    pub fn cancellable(&self) -> bool {
        !self.choose && matches!(self.view.phase, Phase::Scanning | Phase::Refreshing)
    }

    pub fn folders(&self) -> bool {
        !self.choose && self.view.scan.is_some()
    }

    pub fn can_search(&self) -> bool {
        self.folders() && !self.busy() && self.view.error != Some(Problem::WorkerStopped)
    }

    pub fn notices(&self) -> Vec<TextKey> {
        if self.choose {
            return (self.view.error == Some(Problem::WorkerStopped))
                .then_some(TextKey::Problem(Problem::WorkerStopped))
                .into_iter()
                .collect();
        }
        let mut notices = Vec::new();
        if self.folders() {
            notices.extend(self.view.error.map(TextKey::Problem));
            notices.extend(self.outdated().then_some(TextKey::PreviousRows));
        }
        notices.extend(self.view.warning.map(TextKey::Warning));
        notices.extend(self.view.fallback.map(TextKey::Fallback).or_else(|| {
            self.view
                .scan?
                .full_scan_reason
                .filter(|reason| {
                    // Nothing went wrong here.
                    !matches!(
                        reason,
                        FullScanReason::NoSnapshot | FullScanReason::Requested
                    )
                })
                .map(TextKey::FullScan)
        }));
        notices
    }

    /// Old rows that no running refresh is about to replace.
    pub fn outdated(&self) -> bool {
        self.view.phase == Phase::Error && self.previous()
    }

    pub fn previous(&self) -> bool {
        self.pages.shown.as_ref().is_some_and(|page| {
            self.view.previous
                || self.cancellable()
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
        self.view.error = Some(Problem::WorkerStopped);
        self.view.phase = Phase::Error;
        self.view.previous = self.pages.shown.is_some();
        self.view.progress = None;
        self.refresh_pending = false;
        self.refreshing = false;
    }

    fn clear_rows(&mut self) {
        self.pages.reset();
        self.current = None;
        self.search_active = false;
        self.waiting_query = false;
        self.search_text.clear();
        self.folder_position = (0, 0);
    }

    fn apply(&mut self, event: &Event, mut view: ViewState, now: Instant) -> bool {
        let page = view.page.take();
        self.view = view;
        match event {
            Event::Volumes { .. } => {
                self.listed = true;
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
            self.clear_rows();
        }
        if matches!(event, Event::Page { .. })
            && let Some(page) = page
        {
            let at_requested_rank = page.first == self.pages.scroll.first;
            let correct = self.pages.receive(page);
            if at_requested_rank && !correct {
                self.current = self.view.current;
                self.waiting_query = false;
            }
            return correct;
        }
        false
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
        let changes_projection = matches!(command, Command::SetOpen { .. });
        let search = match &command {
            Command::Search { query } => Some(!query.trim().is_empty()),
            _ => None,
        };
        let result = app.submit(command);
        if result == Submit::Closed {
            model.closed();
        }
        if result != Submit::Accepted {
            return result;
        }
        if opens {
            model.choose = false;
            model.clear_rows();
            model.last_refresh = None;
            model.refreshing = false;
            model.refresh_pending = false;
        }
        if refreshes {
            model.refreshing = true;
            if model.search_active {
                model.pages.scroll.first = 0;
            }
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

    pub fn open(&mut self, target: ScanTarget) {
        self.actions
            .0
            .retain(|command| !matches!(command, Command::Open(_)));
        self.search = Debounce::default();
        self.command(Command::Open(target));
    }

    pub fn back(&mut self) {
        self.app.cancel();
        self.actions.0.clear();
        self.search = Debounce::default();
        self.model.choose = true;
        self.model.refresh_pending = false;
        self.model.refreshing = false;
        self.model.clear_rows();
        self.command(Command::ListVolumes);
    }

    pub fn cancel(&mut self) {
        if self.app.submit(Command::Cancel) == Submit::Closed {
            self.model.closed();
        }
    }

    pub fn refresh(&mut self, trigger: RefreshTrigger, now: Instant) {
        if self.model.view.error == Some(Problem::WorkerStopped) {
            return;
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
    pub fn events(&mut self, now: Instant) -> (bool, bool) {
        let mut remaining = EVENT_BATCH;
        let mut dirty = false;
        let mut correct = false;
        while let Some(envelope) = self.app.try_event_in(&mut remaining) {
            if envelope.event == Event::ActionSpace {
                self.actions
                    .space(|command| Self::submit(&mut self.app, &mut self.model, command));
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
            && !self.actions.0.contains(&Command::Refresh)
        {
            self.model.refresh_pending = false;
            self.refresh(RefreshTrigger::Manual, now);
        }
        (dirty, remaining == 0)
    }
}

#[cfg(test)]
mod fixture;
#[cfg(test)]
mod tests;
