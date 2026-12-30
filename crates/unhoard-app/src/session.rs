//! The window's commands and snapshots.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::Thread;

use unhoard_core::scan::{FullScanReason, Method, Progress};

use crate::host::{Host, ScanTarget, VolumeListing};
use crate::rows::{Page, RowKey, SortOrder, Viewport};
use crate::text::{Locale, TextKey, text};
use crate::worker::ProgressClock;

const ACTION_CAPACITY: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    ListVolumes,
    Open(ScanTarget),
    Refresh,
    Cancel,
    Viewport(Viewport),
    SetOpen { row: RowKey, open: bool },
    SetSort(SortOrder),
    SetCurrent(RowKey),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Submit {
    Accepted,
    /// Retry this action at the next wake, ahead of later actions.
    Full(Command),
    Ignored,
    Closed,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Phase {
    #[default]
    Choose,
    Scanning,
    Refreshing,
    Ready,
    Saving,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Problem {
    NotFound,
    VolumeChanged,
    InvalidPath,
    AccessDenied,
    Unsupported,
    ReadFailed,
    RescanRequired,
    WorkerStopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Warning {
    SaveFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanProgress {
    pub items: u64,
    /// Bytes done and total, when the total is known.
    pub bytes: Option<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanInfo {
    pub generation: u64,
    pub method: Method,
    pub full_scan_reason: Option<FullScanReason>,
    pub allocated: u64,
    pub used_bytes: Option<u64>,
    pub files: u64,
    pub folders: u64,
    pub unreadable: u64,
    pub scanned_at: i64,
    pub saved_at: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    /// There is room to retry an action in the queue.
    ActionSpace,
    Volumes {
        listing: VolumeListing,
        elevated: bool,
    },
    Phase(Phase),
    Progress(ScanProgress),
    Fallback(Problem),
    Ready(ScanInfo),
    Page {
        request: u64,
        page: Page,
        current: Option<RowKey>,
    },
    SaveFinished {
        saved_at: Option<i64>,
        warning: Option<Warning>,
    },
    Failed {
        problem: Problem,
        previous: bool,
    },
    RefreshCancelled,
    Stopped,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Envelope {
    pub session: u64,
    pub event: Event,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ViewState {
    pub session: u64,
    pub phase: Phase,
    pub volumes: VolumeListing,
    pub elevated: bool,
    pub target: Option<ScanTarget>,
    pub scan: Option<ScanInfo>,
    pub page: Option<Page>,
    pub current: Option<RowKey>,
    /// The page is from before a refresh. Its row actions are suspended.
    pub previous: bool,
    pub progress: Option<ScanProgress>,
    pub fallback: Option<Problem>,
    pub warning: Option<Warning>,
    pub error: Option<Problem>,
    /// A failed refresh left no scan to display.
    pub no_scan_to_show: bool,
}

impl ViewState {
    pub fn problem_text(&self, locale: Locale) -> Option<String> {
        let mut message = text(locale, TextKey::Problem(self.error?));
        if self.no_scan_to_show {
            message.push(' ');
            message.push_str(&text(locale, TextKey::NoScanToShow));
        }
        Some(message)
    }
}

struct BeforeRefresh {
    phase: Phase,
    previous: bool,
    fallback: Option<Problem>,
    warning: Option<Warning>,
    error: Option<Problem>,
}

pub struct WindowApp {
    view: ViewState,
    shared: Arc<Shared>,
    actions: Sender<Action>,
    events: Receiver<Envelope>,
    worker: Thread,
    progress: Option<Arc<Progress>>,
    request: u64,
    before_refresh: Option<BeforeRefresh>,
}

/// Starts the worker. The wake function runs on a worker thread after an event
/// is queued. It must return at once.
pub fn start_worker(
    host: Box<dyn Host>,
    locale: Locale,
    wake: Box<dyn Fn() + Send>,
) -> io::Result<WindowApp> {
    start_with_clock(host, locale, wake, ProgressClock::default())
}

fn start_with_clock(
    host: Box<dyn Host>,
    locale: Locale,
    wake: Box<dyn Fn() + Send>,
    clock: ProgressClock,
) -> io::Result<WindowApp> {
    let shared = Arc::new(Shared::default());
    let (actions, inbox) = mpsc::channel();
    let (outbox, events) = mpsc::channel();
    let worker = crate::worker::start(
        host,
        locale,
        inbox,
        outbox,
        wake,
        Arc::clone(&shared),
        clock,
    )?;
    Ok(WindowApp {
        view: ViewState::default(),
        shared,
        actions,
        events,
        worker,
        progress: None,
        request: 0,
        before_refresh: None,
    })
}

impl WindowApp {
    pub fn submit(&mut self, command: Command) -> Submit {
        if self.shared.closed.load(Ordering::Acquire) {
            return Submit::Closed;
        }
        match command {
            Command::Cancel => {
                self.cancel();
                return Submit::Accepted;
            }
            Command::Viewport(viewport) => {
                self.request += 1;
                *self.shared.viewport.lock().unwrap() = Some(ViewportRequest {
                    session: self.view.session,
                    request: self.request,
                    viewport,
                });
                self.worker.unpark();
                return Submit::Accepted;
            }
            Command::Refresh
                if self.view.target.is_none()
                    || matches!(self.view.phase, Phase::Scanning | Phase::Refreshing) =>
            {
                return Submit::Ignored;
            }
            _ => {}
        }
        if self.shared.pending.load(Ordering::Acquire) == ACTION_CAPACITY {
            if matches!(command, Command::Open(_)) {
                self.cancel();
            }
            return Submit::Full(command);
        }
        let target = match &command {
            Command::Open(target) => Some(target.clone()),
            _ => None,
        };
        let refresh = command == Command::Refresh;
        let progress = (target.is_some() || refresh).then(|| Arc::new(Progress::default()));
        let session = self.view.session + u64::from(progress.is_some());
        // The worker can take the action as soon as it is sent.
        if target.is_some() {
            self.shared.choice.store(session, Ordering::Release);
        }
        if progress.is_some() {
            self.shared.session.store(session, Ordering::Release);
        }
        self.shared.pending.fetch_add(1, Ordering::AcqRel);
        let action = Action {
            session,
            command,
            progress: progress.clone(),
        };
        if self.actions.send(action).is_err() {
            self.shared.action_taken();
            return Submit::Closed;
        }
        if let Some(progress) = progress {
            self.before_refresh = refresh.then_some(BeforeRefresh {
                phase: self.view.phase,
                previous: self.view.previous,
                fallback: self.view.fallback,
                warning: self.view.warning,
                error: self.view.error,
            });
            self.begin(session, progress);
            if let Some(target) = target {
                self.view.phase = Phase::Scanning;
                self.view.target = Some(target);
                self.clear_scan();
            } else {
                self.view.phase = Phase::Refreshing;
                self.view.previous = self.view.page.is_some();
            }
        }
        self.worker.unpark();
        Submit::Accepted
    }

    pub fn cancel(&mut self) {
        if let Some(progress) = &self.progress {
            progress.cancel();
        }
    }

    pub fn try_event(&mut self) -> Option<Envelope> {
        while let Ok(mut envelope) = self.events.try_recv() {
            match envelope.event {
                Event::ActionSpace | Event::Stopped => envelope.session = self.view.session,
                _ if envelope.session != self.view.session => continue,
                _ => {}
            }
            if let Event::Page { request, .. } = &envelope.event
                && *request != self.request
            {
                continue;
            }
            self.apply(&envelope.event);
            return Some(envelope);
        }
        None
    }

    pub fn view(&self) -> ViewState {
        self.view.clone()
    }

    fn begin(&mut self, session: u64, progress: Arc<Progress>) {
        self.cancel();
        self.progress = Some(progress);
        self.request = 0;
        self.view.session = session;
        self.view.progress = None;
        self.view.fallback = None;
        self.view.warning = None;
        self.view.error = None;
        self.view.no_scan_to_show = false;
    }

    fn clear_scan(&mut self) {
        self.view.scan = None;
        self.view.page = None;
        self.view.current = None;
        self.view.previous = false;
    }

    fn apply(&mut self, event: &Event) {
        match event {
            Event::ActionSpace => {}
            Event::Volumes { listing, elevated } => {
                self.view.volumes = listing.clone();
                self.view.elevated = *elevated;
            }
            Event::Phase(phase) => {
                self.view.phase = *phase;
                if *phase == Phase::Choose {
                    self.view.target = None;
                    self.view.progress = None;
                    self.view.fallback = None;
                }
            }
            Event::Progress(progress) => self.view.progress = Some(*progress),
            Event::Fallback(problem) => self.view.fallback = Some(*problem),
            Event::Ready(scan) => {
                self.before_refresh = None;
                if self
                    .view
                    .page
                    .as_ref()
                    .is_some_and(|page| page.generation != scan.generation)
                {
                    self.view.page = None;
                    self.view.current = None;
                }
                self.view.scan = Some(*scan);
                self.view.phase = Phase::Ready;
                self.view.progress = None;
                self.view.previous = false;
            }
            Event::Page { page, current, .. } => {
                self.view.page = Some(page.clone());
                self.view.current = *current;
            }
            Event::SaveFinished { saved_at, warning } => {
                self.view.phase = Phase::Ready;
                if let Some(scan) = &mut self.view.scan {
                    scan.saved_at = *saved_at;
                }
                self.view.warning = *warning;
            }
            Event::Failed { problem, previous } => {
                self.view.no_scan_to_show = self.before_refresh.take().is_some()
                    && !previous
                    && *problem != Problem::RescanRequired;
                self.fail(*problem, *previous);
            }
            Event::RefreshCancelled => {
                let before = self.before_refresh.take().expect("refresh in progress");
                self.view.phase = match before.phase {
                    Phase::Saving => Phase::Ready,
                    phase => phase,
                };
                self.view.previous = before.previous;
                self.view.progress = None;
                self.view.fallback = before.fallback;
                self.view.warning = before.warning;
                self.view.error = before.error;
            }
            Event::Stopped => {
                self.before_refresh = None;
                self.view.no_scan_to_show = false;
                self.fail(Problem::WorkerStopped, self.view.page.is_some());
            }
        }
    }

    fn fail(&mut self, problem: Problem, previous: bool) {
        if !previous {
            self.clear_scan();
        }
        self.view.phase = Phase::Error;
        self.view.previous = previous;
        self.view.progress = None;
        self.view.error = Some(problem);
    }
}

impl Drop for WindowApp {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        self.cancel();
        self.worker.unpark();
    }
}

pub(crate) struct Action {
    pub session: u64,
    pub command: Command,
    pub progress: Option<Arc<Progress>>,
}

#[derive(Default)]
pub(crate) struct Shared {
    pub closed: AtomicBool,
    pub session: AtomicU64,
    pub choice: AtomicU64,
    pending: AtomicUsize,
    pub viewport: Mutex<Option<ViewportRequest>>,
}

impl Shared {
    pub fn action_taken(&self) -> bool {
        self.pending.fetch_sub(1, Ordering::AcqRel) == ACTION_CAPACITY
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ViewportRequest {
    pub session: u64,
    pub request: u64,
    pub viewport: Viewport,
}

#[cfg(test)]
mod tests;
