//! Serial work on the live scan.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use gigasift_actions::{History, Irrevocable, Request, Way};
use gigasift_core::{
    scan::Progress,
    tree::{NodeId, Tree},
};
use gigasift_dupes::Group;

use crate::display::display_name;
use crate::duplicates::{self, CopyId, Duplicates, DuplicatesId, Previews, Wanted};
use crate::host::{Host, HostError, OpenedScan, ScanSignals, ScanTarget};
use crate::journal::JournalPage;
use crate::map::{Map, MapCommand};
use crate::programs::known::{InTree, Known};
use crate::removal::{
    FollowUp, RemovalConsent, RemovalError, RemovalMode, RemovalResult, ResultMessage, ResultPage,
    ResultSummary, ReviewId, ReviewPage, ReviewSummary,
};
use crate::rows::{FolderRows, RowKey, SortOrder, Viewport};
use crate::search::{BATCH, Search};
use crate::selection::Selection;
use crate::session::{
    Action, Command, Envelope, Event, Phase, Problem, RetainedScan, ScanInfo, ScanProgress, Shared,
    ToIgnore, ViewportRequest, Warning,
};
use crate::settings::{Settings, nodes_at, path_of};
use crate::shrink::{self, Chosen, ShrinkError, ShrinkId, Shrinker, Stage, ToShrink, advice};
use crate::suggest::{self, Found, Looking, Seen, Shown, SuggestId, Suggestions};
use crate::text::{Locale, ProgramNote, TextKey, covered_selection, format_date, text};

const FIRST_PAGE: Viewport = Viewport {
    first: 0,
    limit: 256,
};
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

pub(crate) struct ProgressClock {
    pub now: Box<dyn Fn() -> Duration + Send + Sync>,
    pub wait: Box<dyn Fn() + Send + Sync>,
}

impl Default for ProgressClock {
    fn default() -> Self {
        let started = Instant::now();
        Self {
            now: Box::new(move || started.elapsed()),
            wait: Box::new(|| thread::park_timeout(PROGRESS_INTERVAL)),
        }
    }
}

pub(crate) fn start(
    host: Box<dyn Host>,
    locale: Locale,
    inbox: Receiver<Action>,
    events: Arc<Publisher>,
    shared: Arc<Shared>,
    clock: ProgressClock,
) -> io::Result<Thread> {
    let handle = thread::Builder::new()
        .name("gigasift-worker".into())
        .spawn(move || {
            let clock = Arc::new(clock);
            let result = catch_unwind(AssertUnwindSafe(|| {
                Worker {
                    host,
                    locale,
                    shared: &shared,
                    events: &events,
                    clock: &clock,
                    session: 0,
                    generation: 0,
                    choice: 0,
                    target: None,
                    scan: None,
                    rows: None,
                    selection: None,
                    sort: SortOrder::default(),
                    viewport: FIRST_PAGE,
                    search: None,
                    search_viewport: FIRST_PAGE,
                    query_revision: 0,
                    search_page_revision: 0,
                    request: 0,
                    dirty: false,
                    save_pending: false,
                    save_warning: None,
                    fallback: None,
                    scan_error: None,
                    journal: None,
                    seeking: None,
                    found: None,
                    advising: None,
                    sought_by: Arc::default(),
                    finding: None,
                    shrinking: None,
                    previews: None,
                    duplicates: None,
                    duplicates_viewport: FIRST_PAGE,
                    suggestion_viewport: FIRST_PAGE,
                    checks_changed: false,
                    result: None,
                    restoring_search: false,
                    map: None,
                    programs: Known::default(),
                    programs_in: None,
                }
                .run(inbox);
            }));
            let was_closed = shared.closed.swap(true, Ordering::AcqRel);
            if result.is_err() && !was_closed {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    events.emit(0, Event::Stopped);
                }));
            }
        })?;
    Ok(handle.thread().clone())
}

pub(crate) struct Publisher {
    outbox: Sender<Envelope>,
    wake: Mutex<Box<dyn Fn() + Send>>,
}

impl Publisher {
    pub fn new(outbox: Sender<Envelope>, wake: Box<dyn Fn() + Send>) -> Self {
        Self {
            outbox,
            wake: Mutex::new(wake),
        }
    }

    pub fn emit(&self, session: u64, event: Event) {
        if self.outbox.send(Envelope { session, event }).is_ok() {
            let wake = self.wake.lock().unwrap_or_else(|error| error.into_inner());
            wake();
        }
    }

    fn take_action(&self, shared: &Shared, inbox: &Receiver<Action>) -> Option<Action> {
        let action = inbox.try_recv().ok()?;
        if shared.action_taken() {
            self.emit(0, Event::ActionSpace);
        }
        Some(action)
    }

    fn wait_for_review(
        &self,
        shared: &Shared,
        inbox: &Receiver<Action>,
        id: ReviewId,
        has_items: bool,
        page: &dyn Fn(Viewport) -> ReviewPage,
        next: &mut Option<Action>,
    ) -> bool {
        while shared.review_is_pending(id) {
            let Some(action) = self.take_action(shared, inbox) else {
                thread::park();
                continue;
            };
            match action.command {
                Command::ReviewPage {
                    id: requested,
                    viewport,
                } => {
                    if requested == id && shared.review_is_pending(id) {
                        self.emit(id.session, Event::ReviewPage(page(viewport)));
                    }
                }
                Command::AnswerReview {
                    id: answered,
                    accept,
                } => {
                    if answered == id && accept && has_items && shared.take_review(id) {
                        return true;
                    }
                }
                _ => {
                    // This command may have arrived after invalidation and before the receive.
                    *next = Some(action);
                    return false;
                }
            }
        }
        false
    }
}

/// Shows one page of a review, waits for the answer and, if it is a yes, runs what is given
/// before the action starts.
type Ask<'a> = dyn FnMut(&dyn Fn(Viewport) -> ReviewPage, bool, &mut dyn FnMut()) -> bool + 'a;

/// What a review is about.
#[derive(Eq, PartialEq)]
enum Reviewed {
    Selection,
    Zip(SuggestId, u32),
    Folders(Vec<String>),
}

struct ReviewCall<'a> {
    events: &'a Publisher,
    shared: &'a Shared,
    clock: &'a ProgressClock,
    inbox: &'a Receiver<Action>,
    id: ReviewId,
    limit: u16,
    progress: &'a Progress,
}

impl ReviewCall<'_> {
    /// Also returns whether the consent was given, after which an error may follow a change.
    fn run<T>(
        &self,
        next: &mut Option<Action>,
        call: impl FnOnce(&mut Ask<'_>) -> Result<T, RemovalError>,
    ) -> (Result<T, RemovalError>, bool) {
        let Self {
            events,
            shared,
            clock,
            inbox,
            id,
            limit,
            progress,
        } = *self;
        let done = AtomicBool::new(false);
        let mut consented = false;
        let result = thread::scope(|scope| {
            let mut stop = None;
            let result = catch_unwind(AssertUnwindSafe(|| {
                call(&mut |page, has_items, starting| {
                    if consented || !shared.review_is_pending(id) {
                        return false;
                    }
                    events.emit(
                        id.session,
                        Event::ReviewPage(page(Viewport { first: 0, limit })),
                    );
                    if !events.wait_for_review(shared, inbox, id, has_items, page, next) {
                        return false;
                    }
                    starting();
                    events.emit(id.session, Event::ReviewStarted { id });
                    let baseline = progress.items();
                    let done = &done;
                    let observer = scope.spawn(move || {
                        watch_removal(events, clock, id, progress, baseline, done);
                    });
                    stop = Some(StopObserver {
                        done,
                        thread: observer.thread().clone(),
                    });
                    consented = true;
                    true
                })
            }))
            .unwrap_or(Err(RemovalError::Failed));
            drop(stop);
            result
        });
        (result, consented)
    }
}

struct Worker<'a> {
    host: Box<dyn Host>,
    locale: Locale,
    shared: &'a Shared,
    events: &'a Arc<Publisher>,
    clock: &'a Arc<ProgressClock>,
    session: u64,
    generation: u64,
    choice: u64,
    target: Option<ScanTarget>,
    /// Shared only with the thread that looks for suggestions or duplicates.
    scan: Option<Arc<OpenedScan>>,
    rows: Option<FolderRows>,
    selection: Option<Selection>,
    sort: SortOrder,
    viewport: Viewport,
    search: Option<Search>,
    search_viewport: Viewport,
    query_revision: u64,
    search_page_revision: u64,
    request: u64,
    dirty: bool,
    save_pending: bool,
    save_warning: Option<Warning>,
    fallback: Option<Problem>,
    scan_error: Option<Problem>,
    result: Option<ResultProjection>,
    journal: Option<(ReviewId, Result<History, HostError>)>,
    seeking: Option<Seeking<SuggestId, Seen>>,
    found: Option<(SuggestId, Found)>,
    /// What of it is worth compressing, looked for after the rest.
    advising: Option<Seeking<SuggestId, Advice>>,
    /// The settings of the last search.
    sought_by: Arc<Settings>,
    finding: Option<Seeking<DuplicatesId, duplicates::Seen>>,
    shrinking: Option<ToldToShrink>,
    /// Started by the first question.
    previews: Option<Previews>,
    duplicates: Option<(DuplicatesId, duplicates::Found)>,
    duplicates_viewport: Viewport,
    suggestion_viewport: Viewport,
    /// The boxes of the suggestions and of the duplicates may no longer be as last shown.
    checks_changed: bool,
    restoring_search: bool,
    /// While it is shown.
    map: Option<Map>,
    programs: Known,
    /// Where they are in the tree of this generation.
    programs_in: Option<(u64, InTree)>,
}

/// A search for suggestions or for duplicates on its own thread.
struct Seeking<I, S> {
    id: I,
    limit: u16,
    stop: Arc<Progress>,
    seen: Receiver<S>,
    thread: thread::JoinHandle<()>,
}

/// What the search for folders worth compressing tells.
enum Advice {
    Step(advice::Step),
    /// How many were not estimated.
    End(u64),
}

/// What was last asked to be compressed or brought back.
struct ToldToShrink {
    id: ShrinkId,
    way: Way,
    chosen: Chosen,
    stop: Arc<Progress>,
    /// It has a hold on the scan until it ends.
    thread: Option<thread::JoinHandle<()>>,
    /// What was gone through, once it has ended.
    done: Arc<Mutex<Option<Vec<NodeId>>>>,
}

/// The scan to change. The search has been stopped before.
fn sole(scan: &mut Arc<OpenedScan>) -> &mut OpenedScan {
    Arc::get_mut(scan).expect("nobody else has the scan")
}

struct ResultProjection {
    id: ReviewId,
    report: RemovalResult,
    summary: ResultSummary,
    locale: Locale,
}

impl ResultProjection {
    fn page(&self, viewport: Viewport) -> ResultPage {
        self.report
            .page_with_summary(self.id, self.locale, viewport, self.summary.clone())
    }

    fn publish_requested(&self, shared: &Shared, events: &Publisher) {
        let request = shared.result_viewport.lock().unwrap().take();
        if let Some((id, viewport)) = request
            && id == self.id
        {
            events.emit(id.session, Event::ResultPage(self.page(viewport)));
        }
    }
}

impl Worker<'_> {
    fn run(&mut self, inbox: Receiver<Action>) {
        let mut next = None;
        while !self.shared.closed.load(Ordering::Acquire) {
            self.follow_seeking();
            self.follow_advice();
            self.follow_shrinking();
            self.follow_finding();
            self.follow_previews();
            if let Some(action) = next
                .take()
                .or_else(|| self.events.take_action(self.shared, &inbox))
            {
                match action.command {
                    Command::Review { .. }
                    | Command::ReviewSuggestedZip { .. }
                    | Command::ReviewFolders { .. } => {
                        self.stop_seeking();
                        self.stop_finding();
                        self.stop_shrinking();
                        self.review(action, &inbox, &mut next);
                    }
                    Command::FollowUp { .. } => {
                        self.stop_seeking();
                        self.stop_finding();
                        self.stop_shrinking();
                        self.follow_up(action, &inbox, &mut next);
                    }
                    _ => self.act(action),
                }
                continue;
            }

            if self.active(self.session) {
                if let Some(result) = &self.result {
                    result.publish_requested(self.shared, self.events);
                }
                self.update_viewport();
                self.follow_programs();
                if std::mem::take(&mut self.checks_changed) {
                    if let Some((id, _)) = self.found {
                        self.emit_suggestions(id, self.suggestion_viewport);
                    }
                    if let Some((id, _)) = self.duplicates {
                        self.emit_duplicates(id, self.duplicates_viewport);
                    }
                }
                if self.dirty && self.rows.is_some() {
                    self.publish_page();
                    continue;
                }
                if self
                    .search
                    .as_ref()
                    .is_some_and(|search| search.state().running)
                {
                    self.advance_search();
                    continue;
                }
                if self.save_pending {
                    self.save();
                    continue;
                }
            }
            thread::park();
        }
        for stop in [
            self.seeking.take().map(|seeking| seeking.stop),
            self.advising.take().map(|advising| advising.stop),
        ] {
            stop.inspect(|stop| stop.cancel());
        }
        self.stop_shrinking();
        self.finish_pending_save();
    }

    fn review(&mut self, action: Action, inbox: &Receiver<Action>, next: &mut Option<Action>) {
        let (mode, limit, row_if_empty, of) = match action.command {
            Command::Review {
                mode,
                limit,
                row_if_empty,
                ..
            } => (mode, limit, row_if_empty, Reviewed::Selection),
            Command::ReviewSuggestedZip {
                id, index, limit, ..
            } => (RemovalMode::Zip, limit, None, Reviewed::Zip(id, index)),
            Command::ReviewFolders { paths, limit, .. } => {
                (RemovalMode::Recycle, limit, None, Reviewed::Folders(paths))
            }
            _ => unreachable!(),
        };
        let id = action.review_id.expect("review id");
        let progress = action.progress.expect("review progress");
        let shared = self.shared;
        let events = self.events;
        let current = || shared.review_is_pending(id);
        let mut result = Ok(None);
        let mut executing = false;
        if id.session == self.session
            && self.active(id.session)
            && self.can_change_rows()
            && current()
        {
            if let Some(row) = row_if_empty
                && self.selection.as_ref().is_some_and(Selection::is_empty)
            {
                self.toggle_checked(row, false);
                if self.dirty {
                    self.update_viewport();
                    self.publish_page();
                }
            }
            let Some(selection) = &mut self.selection else {
                events.emit(
                    id.session,
                    Event::ReviewFinished {
                        id,
                        result: Ok(None),
                        refreshing: false,
                    },
                );
                return;
            };
            let choice = mode.choice();
            let asked = |nodes: &[NodeId]| -> Vec<Request> {
                nodes.iter().map(|&node| Request { node, choice }).collect()
            };
            let requests = match &of {
                Reviewed::Selection => selection.requests(id.generation, choice),
                Reviewed::Zip(suggest_id, index) => {
                    let found = self.found.as_ref().filter(|(found_id, _)| {
                        found_id == suggest_id && id.generation == self.generation
                    });
                    asked(found.map_or(&[][..], |(_, found)| found.zip(*index)))
                }
                Reviewed::Folders(paths) => {
                    let outcome = self.scan.iter().flat_map(|scan| &scan.outcome);
                    let nodes: Vec<_> = outcome
                        .flat_map(|outcome| {
                            let tree = &outcome.tree;
                            let nodes = paths.iter().flat_map(|path| nodes_at(tree, path));
                            nodes.filter(|&node| node != tree.root())
                        })
                        .collect();
                    if nodes.is_empty() {
                        let note = TextKey::Programs(ProgramNote::LeftNotFound);
                        events.emit(id.session, Event::Covered(text(self.locale, note)));
                    }
                    asked(&nodes)
                }
            };
            // The zips of a suggestion go without the selection, and so without its copies.
            let kept: Vec<Group> = match (&self.duplicates, &self.scan) {
                (Some((_, found)), Some(scan)) if of == Reviewed::Selection => scan
                    .outcome
                    .iter()
                    .flat_map(|outcome| found.kept(&outcome.tree, selection))
                    .cloned()
                    .collect(),
                _ => Vec::new(),
            };
            if !requests.is_empty() {
                let scan = sole(self.scan.as_mut().expect("live scan"));
                let call = ReviewCall {
                    events,
                    shared,
                    clock: self.clock,
                    inbox,
                    id,
                    limit,
                    progress: &progress,
                };
                let host = &mut self.host;
                let dirty = &mut self.dirty;
                (result, executing) = call.run(next, |ask| {
                    host.remove(
                        scan,
                        &requests,
                        &kept,
                        mode,
                        Arc::clone(&progress),
                        &mut |review| {
                            let summary = ReviewSummary::from(review);
                            let page = |viewport| {
                                ReviewPage::from_review(review, &summary, id, mode, viewport)
                            };
                            let has_items = !review.prepared.plan.items().is_empty();
                            // Even an action that stops halfway has changed what was selected.
                            let mut starting = || *dirty |= selection.clear(id.generation);
                            ask(&page, has_items, &mut starting)
                                .then(RemovalConsent::confirmed_by_user)
                        },
                    )
                });
            }
        }
        let refresh = matches!(&result, Ok(Some(report)) if report.executed)
            || (result.is_err() && executing);
        let result = if refresh && let Err(error) = result {
            Ok(Some(RemovalResult {
                cancelled: error == RemovalError::Cancelled,
                failure: Some(ResultMessage::new(|locale| {
                    text(locale, TextKey::ReviewError(error))
                })),
                ..RemovalResult::default()
            }))
        } else {
            result
        };
        self.finish_review(id, limit, result, refresh);
    }

    /// Reviews and carries out one permanent action on the operation of the open result.
    fn follow_up(&mut self, action: Action, inbox: &Receiver<Action>, next: &mut Option<Action>) {
        let Command::FollowUp {
            result: operation,
            follow_up,
            limit,
        } = action.command
        else {
            unreachable!();
        };
        let id = action.review_id.expect("review id");
        let progress = action.progress.expect("review progress");
        let result = self.result.take_if(|result| result.id == operation);
        let (Some(result), true) = (result, self.active(id.session)) else {
            return self.finish_review(id, limit, Ok(None), false);
        };
        let mut report = result.report;
        // Without a selection the tree is not from after the operation.
        let fresh = self.selection.is_some() && self.can_change_rows();
        let (outcome, consented) = match &self.scan {
            Some(scan)
                if scan.outcome.is_some() && (fresh || follow_up == FollowUp::FreeFromBin) =>
            {
                let call = ReviewCall {
                    events: self.events,
                    shared: self.shared,
                    clock: self.clock,
                    inbox,
                    id,
                    limit,
                    progress: &progress,
                };
                let host = &mut self.host;
                call.run(next, |ask| {
                    host.follow_up(
                        scan,
                        follow_up,
                        &mut report,
                        Arc::clone(&progress),
                        &mut |details| {
                            let page = |viewport| details.page(id, viewport);
                            ask(&page, details.actions > 0, &mut || {})
                                .then(Irrevocable::confirmed_by_user)
                        },
                    )
                })
            }
            _ => (Err(RemovalError::Unavailable), false),
        };
        if consented && let Err(error) = &outcome {
            // What was done is not known, so nothing more is offered on it.
            report.fail(*error);
            self.host.close_removal_result();
        }
        match outcome {
            Err(error) if !consented => {
                self.result = Some(ResultProjection { report, ..result });
                self.finish(id, Err(error), false);
            }
            Ok(false) if !consented => {
                self.result = Some(ResultProjection { report, ..result });
                self.finish(id, Ok(None), false);
            }
            _ => {
                let page = self.project(operation, limit, report);
                self.finish(id, Ok(Some(page)), true);
            }
        }
    }

    fn finish_review(
        &mut self,
        id: ReviewId,
        limit: u16,
        result: Result<Option<RemovalResult>, RemovalError>,
        refresh: bool,
    ) {
        let page = result.map(|report| report.map(|report| self.project(id, limit, report)));
        self.finish(id, page, refresh);
    }

    fn project(&mut self, id: ReviewId, limit: u16, mut report: RemovalResult) -> ResultPage {
        report.order_rows();
        let summary = report.summary(self.locale);
        let result = ResultProjection {
            id,
            report,
            summary,
            locale: self.locale,
        };
        let page = result.page(Viewport { first: 0, limit });
        self.result = Some(result);
        page
    }

    fn finish(
        &mut self,
        id: ReviewId,
        result: Result<Option<ResultPage>, RemovalError>,
        refresh: bool,
    ) {
        let progress = refresh.then(|| Arc::new(Progress::default()));
        // The window takes it with the event, to be able to cancel.
        self.shared
            .refresh_progress
            .lock()
            .unwrap()
            .clone_from(&progress);
        self.events.emit(
            id.session,
            Event::ReviewFinished {
                id,
                result,
                refreshing: refresh,
            },
        );
        if let Some(progress) = progress {
            self.refresh(progress, true);
        }
    }

    fn active(&self, session: u64) -> bool {
        self.shared.session.load(Ordering::Acquire) == session
            && !self.shared.closed.load(Ordering::Acquire)
    }

    fn emit(&self, event: Event) {
        self.events.emit(self.session, event);
    }

    fn can_change_rows(&self) -> bool {
        self.rows.is_some()
            && self.scan_error.is_none()
            && self.choice == self.shared.choice.load(Ordering::Acquire)
    }

    fn suggest(&mut self, id: SuggestId, limit: u16, settings: Arc<Settings>, stop: Arc<Progress>) {
        // A save changes the scan, so none may be left for later.
        self.finish_pending_save();
        self.stop_seeking();
        self.stop_finding();
        // What was safe for the last search may not be for this one.
        if let (Some((_, found)), Some(selection), Some(outcome)) = (
            self.found.take(),
            &mut self.selection,
            self.scan.as_ref().and_then(|scan| scan.outcome.as_ref()),
        ) {
            found.unselect(&outcome.tree, selection);
            self.dirty = true;
        }
        let fail = |problem| Event::Suggestions {
            id,
            state: Suggestions::Failed(problem),
        };
        let Some(scan) = self.scan.as_ref().filter(|_| self.can_change_rows()) else {
            return self.emit(fail(Problem::RescanRequired));
        };
        let (suggester, scan) = (self.host.suggester(), Arc::clone(scan));
        let (send, seen) = mpsc::channel();
        let (stopped, worker) = (Arc::clone(&stop), thread::current());
        self.sought_by = Arc::clone(&settings);
        let thread = thread::Builder::new()
            .name("gigasift-suggest".into())
            .spawn(move || {
                let wake = || worker.unpark();
                suggest::run(suggester, scan, &settings, stopped, &send, wake);
            });
        match thread {
            Ok(thread) => {
                self.seeking = Some(Seeking {
                    id,
                    limit,
                    stop,
                    seen,
                    thread,
                });
            }
            Err(_) => self.emit(fail(Problem::ReadFailed)),
        }
    }

    fn follow_seeking(&mut self) {
        let Some(seeking) = &self.seeking else {
            return;
        };
        let (id, limit) = (seeking.id, seeking.limit);
        let mut end = None;
        for seen in seeking.seen.try_iter() {
            match seen {
                Seen::Step(step) => self.emit(Event::Suggestions {
                    id,
                    state: Suggestions::Seeking(step),
                }),
                Seen::End(found) => end = Some(found),
            }
        }
        let Some(end) = end else {
            return;
        };
        let Some(seeking) = self.seeking.take() else {
            return;
        };
        let _ = seeking.thread.join();
        let stop = seeking.stop;
        let state = match end {
            Ok(Some(mut found)) => {
                if let (Some(selection), Some(outcome)) = (
                    &mut self.selection,
                    self.scan.as_ref().and_then(|scan| scan.outcome.as_ref()),
                ) {
                    found.preselect(&outcome.tree, selection);
                    self.dirty = true;
                }
                self.found = Some((id, *found));
                self.start_advising(id, limit, stop);
                // Whoever hears of them finds them selected too.
                if self.active(self.session) && self.dirty && self.rows.is_some() {
                    self.publish_page();
                }
                return self.emit_suggestions(id, Viewport { first: 0, limit });
            }
            Ok(None) => Suggestions::Stopped,
            Err(error) => Suggestions::Failed(problem(error)),
        };
        self.emit(Event::Suggestions { id, state });
    }

    /// Looks for folders worth compressing, until `stop`. What was found can be used meanwhile.
    fn start_advising(&mut self, id: SuggestId, limit: u16, stop: Arc<Progress>) {
        self.find_programs();
        let Some((_, found)) = self.found.as_mut().filter(|(_, found)| found.can_shrink()) else {
            return;
        };
        let scan = self.scan.as_ref();
        let shrinker = scan.and_then(|scan| self.host.shrinker(scan));
        let (Some(scan), Some(shrinker)) = (scan, shrinker) else {
            return;
        };
        let programs = self.programs_in.iter();
        let programs = programs.flat_map(|(_, programs)| programs.folders.keys());
        let looking = Looking {
            shrinker,
            programs: programs.copied().collect(),
            settings: Arc::clone(&self.sought_by),
        };
        let (send, seen) = mpsc::channel();
        let (scan, stopped, worker) = (Arc::clone(scan), Arc::clone(&stop), thread::current());
        let thread = thread::Builder::new()
            .name("gigasift-advise".into())
            .spawn(move || {
                let tell = |advice| {
                    let _ = send.send(advice);
                    worker.unpark();
                };
                let step = |step| tell(Advice::Step(step));
                let left = suggest::advise(&looking, scan, &stopped, step);
                tell(Advice::End(left));
            });
        if let Ok(thread) = thread {
            found.shrinks.begin();
            self.advising = Some(Seeking {
                id,
                limit,
                stop,
                seen,
                thread,
            });
        }
    }

    fn follow_advice(&mut self) {
        let Some(advising) = &self.advising else {
            return;
        };
        let (id, told) = (advising.id, advising.seen.try_iter().collect());
        if self.hear_advice(id, told)
            && let Some(advising) = self.advising.take()
        {
            let _ = advising.thread.join();
        }
    }

    /// Returns whether that was all.
    fn hear_advice(&mut self, id: SuggestId, told: Vec<Advice>) -> bool {
        let tree = (self.scan.as_ref()).and_then(|scan| Some(&scan.outcome.as_ref()?.tree));
        let found = self.found.as_mut().filter(|(found, _)| *found == id);
        let (Some(tree), Some((_, found))) = (tree, found) else {
            return told.iter().any(|advice| matches!(advice, Advice::End(_)));
        };
        let mut ended = false;
        for advice in told {
            let was_shown = found.shrinks.is_shown();
            match advice {
                Advice::Step(step) => found.shrinks.follow(tree, step),
                Advice::End(left) => {
                    found.shrinks.end(left);
                    ended = true;
                }
            }
            // Where nothing is worth it, no one hears of it.
            if was_shown || found.shrinks.is_shown() {
                found.place_rows();
                self.checks_changed = true;
            }
        }
        ended
    }

    /// Waits for the thread to let go of the scan. What it has found stays.
    fn stop_advising(&mut self) {
        if let Some(advising) = self.advising.take() {
            advising.stop.cancel();
            let _ = advising.thread.join();
            self.hear_advice(advising.id, advising.seen.try_iter().collect());
        }
    }

    /// What was compressed is no longer among what could be.
    fn follow_shrinking(&mut self) {
        let asked = self.shrinking.as_ref();
        let Some(through) = asked.and_then(|asked| asked.done.lock().unwrap().take()) else {
            return;
        };
        let tree = (self.scan.as_ref()).and_then(|scan| Some(&scan.outcome.as_ref()?.tree));
        if let (Some(tree), Some((_, found))) = (tree, &mut self.found) {
            for node in through {
                found.shrinks.leave_out(tree, node);
            }
            found.place_rows();
            self.checks_changed = true;
        }
    }

    fn follow_programs(&mut self) {
        if let Some(programs) = self.shared.programs.lock().unwrap().take() {
            self.programs = programs;
            self.programs_in = None;
            self.dirty = true;
            self.checks_changed = true;
        }
    }

    /// Looks for the programs in a tree where that was not done yet.
    fn find_programs(&mut self) {
        let known = (self.programs_in.as_ref()).is_some_and(|(of, _)| *of == self.generation);
        let outcome = self.scan.as_ref().and_then(|scan| scan.outcome.as_ref());
        if let Some(outcome) = outcome.filter(|_| !known) {
            self.programs_in = Some((self.generation, self.programs.find(&outcome.tree)));
        }
    }

    fn row_node(&self, row: RowKey) -> Option<NodeId> {
        self.can_change_rows().then(|| self.shown_node(row))?
    }

    /// The node of a row of what is shown: what was found, the rows, or the map.
    fn shown_node(&self, row: RowKey) -> Option<NodeId> {
        let rows = self.rows.as_ref().expect("live rows");
        let scan = self.scan.as_ref().expect("open scan");
        let tree = &scan.outcome.as_ref().expect("live tree").tree;
        if self.map.is_some() {
            node_of(tree, rows.generation(), row)
        } else if let Some(search) = &self.search {
            search.node(row)
        } else {
            rows.node(tree, row)
        }
    }

    /// Drops what was found of it, and leaves it to the window to remember it.
    fn ignore(&mut self, node: NodeId) {
        let Some(outcome) = self.scan.as_ref().and_then(|scan| scan.outcome.as_ref()) else {
            return;
        };
        let tree = &outcome.tree;
        // Nothing would be left to look at.
        if node == tree.root() {
            return;
        }
        let name = display_name(tree.name(node));
        let path = path_of(tree, node);
        if path.is_some()
            && let (Some((_, found)), Some(selection)) = (&mut self.found, &mut self.selection)
        {
            found.leave_out(tree, selection, node);
            self.dirty = true;
            self.checks_changed = true;
        }
        self.events.emit(0, Event::Ignored { name, path });
    }

    /// Waits for the threads to let go of the scan.
    fn stop_seeking(&mut self) {
        self.stop_advising();
        if let Some(seeking) = self.seeking.take() {
            seeking.stop.cancel();
            let _ = seeking.thread.join();
            self.emit(Event::Suggestions {
                id: seeking.id,
                state: Suggestions::Stopped,
            });
        }
    }

    fn find_duplicates(
        &mut self,
        id: DuplicatesId,
        within: Option<RowKey>,
        limit: u16,
        settings: Arc<Settings>,
        stop: Arc<Progress>,
    ) {
        // As for the suggestions. What was found before stays until there is more: its groups
        // still tell which copies an action has to compare.
        self.finish_pending_save();
        self.stop_seeking();
        self.stop_finding();
        let fail = |problem| Event::Duplicates {
            id,
            state: Duplicates::Failed(problem),
        };
        let Some(scan) = self.scan.clone().filter(|_| self.can_change_rows()) else {
            return self.emit(fail(Problem::RescanRequired));
        };
        let within = match within {
            None => None,
            Some(row) => {
                let found = self.search.as_ref().map(|search| search.node(row));
                let (rows, tree) = self.live_rows();
                match found.unwrap_or_else(|| rows.node(tree, row)) {
                    Some(node) if duplicates::is_folder(tree, node) => Some(node),
                    _ => return self.emit(fail(Problem::RescanRequired)),
                }
            }
        };
        let finder = self.host.finder();
        let (send, seen) = mpsc::channel();
        let (progress, worker) = (Arc::clone(&stop), thread::current());
        let thread = thread::Builder::new()
            .name("gigasift-duplicates".into())
            .spawn(move || {
                let wake = || worker.unpark();
                duplicates::run(
                    finder.as_ref(),
                    scan,
                    within,
                    &settings,
                    &progress,
                    &send,
                    wake,
                );
            });
        match thread {
            Ok(thread) => {
                self.finding = Some(Seeking {
                    id,
                    limit,
                    stop,
                    seen,
                    thread,
                });
            }
            Err(_) => self.emit(fail(Problem::ReadFailed)),
        }
    }

    fn follow_finding(&mut self) {
        let Some(finding) = &self.finding else {
            return;
        };
        let id = finding.id;
        let mut end = None;
        for seen in finding.seen.try_iter() {
            match seen {
                duplicates::Seen::Step(step) => self.emit(Event::Duplicates {
                    id,
                    state: Duplicates::Seeking(step),
                }),
                duplicates::Seen::End(found) => end = Some(found),
            }
        }
        if let Some(end) = end
            && let Some(finding) = self.finding.take()
        {
            let _ = finding.thread.join();
            self.finish_finding(id, finding.limit, end);
        }
    }

    fn finish_finding(
        &mut self,
        id: DuplicatesId,
        limit: u16,
        end: Result<duplicates::End, HostError>,
    ) {
        let state = match end {
            Ok(duplicates::End::Found(found)) => {
                self.duplicates = Some((id, *found));
                return self.emit_duplicates(id, Viewport { first: 0, limit });
            }
            Ok(duplicates::End::Stopped { kept }) => Duplicates::Stopped { kept },
            Err(error) => Duplicates::Failed(problem(error)),
        };
        self.emit(Event::Duplicates { id, state });
    }

    /// Waits for the thread to let go of the scan. What it has found by then is not lost.
    fn stop_finding(&mut self) {
        if let Some(finding) = self.finding.take() {
            finding.stop.cancel();
            let _ = finding.thread.join();
            let end = finding.seen.try_iter().find_map(|seen| match seen {
                duplicates::Seen::End(end) => Some(end),
                duplicates::Seen::Step(_) => None,
            });
            let stopped = Ok(duplicates::End::Stopped { kept: false });
            self.finish_finding(finding.id, finding.limit, end.unwrap_or(stopped));
        }
    }

    fn estimate(&mut self, id: ShrinkId, way: Way, what: &ToShrink, stop: Arc<Progress>) {
        // A save changes the scan, so none may be left for later.
        self.finish_pending_save();
        self.stop_shrinking();
        let nodes = self.nodes_to_shrink(what);
        let shown = |node: NodeId, tree: &Tree| {
            let parts: Vec<_> = tree.path(node).into_iter().map(<[u8]>::to_vec).collect();
            (node, self.host.display_path(&parts))
        };
        let outcome = self.scan.as_ref().and_then(|scan| scan.outcome.as_ref());
        let mut chosen: Chosen = outcome
            .into_iter()
            .flat_map(|outcome| nodes.iter().map(|&node| shown(node, &outcome.tree)))
            .collect();
        let mut known = None;
        if let (&ToShrink::Advised { id, number }, Some(outcome)) = (what, outcome)
            && let Some((_, found)) = self.found.as_ref().filter(|(found, _)| *found == id)
            && self.can_change_rows()
        {
            let path = |node| shown(node, &outcome.tree).1;
            let (advised, offer) = found.shrinks.offer(number, path);
            (chosen, known) = (advised, Some(offer));
        }
        self.shrinking = Some(ToldToShrink {
            id,
            way,
            chosen: Arc::clone(&chosen),
            stop: Arc::clone(&stop),
            thread: None,
            done: Arc::default(),
        });
        if chosen.is_empty() {
            return self.end_shrink(id, ShrinkError::NotFound);
        }
        if let Some(offer) = known {
            let stage = Stage::Asking(offer);
            return self.events.emit(0, Event::Shrink { id, stage });
        }
        self.start_shrink(move |shrinker, scan, events, _| {
            let found = shrink::offer(shrinker, scan, way, &chosen, &stop);
            let stage = match found {
                Ok(Some(offer)) => Stage::Asking(offer),
                // Nobody waits for it any more.
                Ok(None) => return,
                Err(error) => Stage::Ended(Err(error)),
            };
            events.emit(0, Event::Shrink { id, stage });
        });
    }

    fn nodes_to_shrink(&self, what: &ToShrink) -> Vec<NodeId> {
        if !self.can_change_rows() {
            return Vec::new();
        }
        match what {
            ToShrink::Row(row) => self.shown_node(*row).into_iter().collect(),
            ToShrink::Folders(paths) => {
                let outcome = self.scan.iter().flat_map(|scan| &scan.outcome);
                let nodes = outcome.flat_map(|outcome| {
                    paths.iter().flat_map(|path| nodes_at(&outcome.tree, path))
                });
                nodes.collect()
            }
            // Known to what was found.
            ToShrink::Advised { .. } => Vec::new(),
        }
    }

    /// Carries out what the user has said yes to.
    fn shrink(&mut self, id: ShrinkId, progress: Arc<Progress>) {
        self.finish_pending_save();
        self.stop_seeking();
        self.stop_finding();
        self.stop_shrinking();
        let asked = self.shrinking.as_mut().filter(|asked| asked.id == id);
        let Some(asked) = asked else {
            return self.end_shrink(id, ShrinkError::Changed);
        };
        asked.stop = Arc::clone(&progress);
        let (way, chosen) = (asked.way, Arc::clone(&asked.chosen));
        let (through, worker) = (Arc::clone(&asked.done), thread::current());
        self.start_shrink(move |shrinker, scan, events, clock| {
            let tell = |done: &AtomicBool| watch_shrink(events, clock, id, &progress, done);
            let ended = shrink::carry_out(shrinker, scan, way, &chosen, &progress, tell);
            if let Ok(ended) = &ended {
                *through.lock().unwrap() = Some(shrink::gone_through(&chosen, ended));
                worker.unpark();
            }
            let stage = Stage::Ended(ended);
            events.emit(0, Event::Shrink { id, stage });
        });
    }

    /// Runs `work` on a thread of its own, which has its own hold on the scan.
    fn start_shrink(
        &mut self,
        work: impl FnOnce(&dyn Shrinker, &OpenedScan, &Publisher, &ProgressClock) + Send + 'static,
    ) {
        let Some(asked) = &mut self.shrinking else {
            return;
        };
        let id = asked.id;
        let scan = self.scan.as_ref().filter(|scan| scan.outcome.is_some());
        let shrinker = scan.and_then(|scan| self.host.shrinker(scan));
        let (Some(scan), Some(shrinker)) = (scan.map(Arc::clone), shrinker) else {
            return self.end_shrink(id, ShrinkError::Changed);
        };
        let (events, clock) = (Arc::clone(self.events), Arc::clone(self.clock));
        let thread = thread::Builder::new()
            .name("gigasift-shrink".into())
            .spawn(move || {
                let work = || work(shrinker.as_ref(), &scan, &events, &clock);
                if catch_unwind(AssertUnwindSafe(work)).is_err() {
                    let stage = Stage::Ended(Err(ShrinkError::Broken));
                    events.emit(0, Event::Shrink { id, stage });
                }
            });
        match thread {
            Ok(thread) => asked.thread = Some(thread),
            Err(error) => self.end_shrink(id, ShrinkError::System(error.to_string())),
        }
    }

    fn end_shrink(&self, id: ShrinkId, error: ShrinkError) {
        let stage = Stage::Ended(Err(error));
        self.events.emit(0, Event::Shrink { id, stage });
    }

    /// Waits for the thread to let go of the scan. While files are being changed nothing that
    /// needs this is asked for, but for the end of the program.
    fn stop_shrinking(&mut self) {
        if let Some(asked) = &mut self.shrinking
            && let Some(thread) = asked.thread.take()
        {
            asked.stop.cancel();
            let _ = thread.join();
        }
    }

    fn preview(&mut self, of: CopyId, width: u32, height: u32) {
        let found = self.duplicates.as_ref().filter(|(id, _)| *id == of.found);
        let outcome = self.scan.as_ref().and_then(|scan| scan.outcome.as_ref());
        let (Some((_, found)), Some(outcome)) = (found, outcome) else {
            return;
        };
        let Some(file) = found.file(&outcome.tree, of.group, of.copy) else {
            return;
        };
        if self.previews.is_none() {
            let worker = thread::current();
            let wake = move || worker.unpark();
            self.previews = Previews::start(self.host.previewer(), wake).ok();
        }
        if let Some(previews) = &self.previews {
            previews.ask(Wanted {
                of,
                file,
                width,
                height,
            });
        }
    }

    fn follow_previews(&mut self) {
        let made = self
            .previews
            .iter()
            .flat_map(|previews| previews.made.try_iter());
        for (of, picture) in made.collect::<Vec<_>>() {
            self.emit(Event::Preview { of, picture });
        }
    }

    fn emit_duplicates(&mut self, id: DuplicatesId, viewport: Viewport) {
        if let Some((_, found)) = self.duplicates.as_ref().filter(|(open, _)| *open == id)
            && let Some(outcome) = self.scan.as_ref().and_then(|scan| scan.outcome.as_ref())
        {
            let date = |time| {
                let known = (time != i64::MIN).then(|| self.host.local_date(time));
                let local = known.flatten();
                local.map_or_else(String::new, |local| format_date(self.locale, Some(local)))
            };
            let shown = duplicates::Shown {
                tree: &outcome.tree,
                date: &date,
                selection: self.selection.as_ref(),
                locale: self.locale,
            };
            let page = found.page(id, &shown, viewport);
            self.duplicates_viewport = viewport;
            self.emit(Event::Duplicates {
                id,
                state: Duplicates::Found(page),
            });
        }
    }

    /// Of one copy, or of all but the one proposed to stay.
    fn toggle_copies(
        &mut self,
        id: DuplicatesId,
        group: u32,
        copy: Option<u32>,
        clear: Option<bool>,
    ) {
        let (Some((found_id, found)), Some(selection), Some(scan)) =
            (&mut self.duplicates, &mut self.selection, &self.scan)
        else {
            return;
        };
        let Some(outcome) = scan.outcome.as_ref().filter(|_| *found_id == id) else {
            return;
        };
        let tree = &outcome.tree;
        let around = match copy {
            Some(copy) => found.toggle(tree, selection, group, copy),
            None => found.toggle_others(tree, selection, group, clear),
        };
        self.show_toggled(around.err());
    }

    /// Shows the boxes again, and the checked folder around one that could not change.
    fn show_toggled(&mut self, around: Option<NodeId>) {
        self.dirty = true;
        self.checks_changed = true;
        let outcome = self.scan.as_ref().and_then(|scan| scan.outcome.as_ref());
        if let (Some(folder), Some(outcome)) = (around, outcome) {
            let folder = display_name(outcome.tree.name(folder));
            self.emit(Event::Covered(covered_selection(self.locale, &folder)));
        }
    }

    fn set_group_open(&mut self, id: DuplicatesId, index: u32, open: bool) {
        if let Some((_, found)) = self.duplicates.as_mut().filter(|(found, _)| *found == id)
            && let Some(outcome) = self.scan.as_ref().and_then(|scan| scan.outcome.as_ref())
        {
            found.set_open(&outcome.tree, self.host.as_ref(), index, open);
        }
    }

    fn toggle_suggestion(&mut self, id: SuggestId, index: u32, item: Option<u32>) {
        let (Some((found_id, found)), Some(selection), Some(scan)) =
            (&self.found, &mut self.selection, &self.scan)
        else {
            return;
        };
        let Some(outcome) = scan.outcome.as_ref().filter(|_| *found_id == id) else {
            return;
        };
        let around = found.toggle(&outcome.tree, selection, index, item).err();
        self.show_toggled(around);
    }

    fn emit_suggestions(&mut self, id: SuggestId, viewport: Viewport) {
        self.find_programs();
        if let (Some((_, found)), Some((_, programs))) = (&mut self.found, &self.programs_in) {
            found.set_programs(programs.little);
        }
        let (Some((found_id, found)), Some(scan)) = (&self.found, &self.scan) else {
            return;
        };
        if *found_id == id
            && let Some(outcome) = &scan.outcome
        {
            let shown = Shown {
                tree: &outcome.tree,
                host: self.host.as_ref(),
                selection: self.selection.as_ref(),
                locale: self.locale,
                little_used: (self.programs_in.as_ref())
                    .map(|(_, programs)| &programs.little_folders),
            };
            let page = found.page(id, &shown, viewport);
            self.suggestion_viewport = viewport;
            self.emit(Event::Suggestions {
                id,
                state: Suggestions::Found(page),
            });
        }
    }

    fn emit_change_journals(&mut self) {
        let journals = self.host.change_journals();
        self.events.emit(0, Event::ChangeJournals(journals));
    }

    fn emit_journal(&self, id: ReviewId, viewport: Viewport) {
        if let Some((_, history)) = self.journal.as_ref().filter(|(open, _)| *open == id) {
            let date = |seconds| self.host.local_date(seconds);
            let page = JournalPage::new(self.locale, id, history, viewport, date);
            self.events.emit(0, Event::JournalPage(page));
        }
    }

    fn act(&mut self, action: Action) {
        let progress = || action.progress.expect("scan progress");
        match action.command {
            Command::ListVolumes => {
                let listing = self.host.volumes();
                let elevated = self.host.is_elevated();
                self.events.emit(0, Event::Volumes { listing, elevated });
            }
            Command::Open(target) => {
                self.close_result();
                self.finish_pending_save();
                self.session = action.session;
                self.choice = action.session;
                self.query_revision = action.query_revision;
                self.request = 0;
                self.viewport = FIRST_PAGE;
                self.open(target, progress(), false);
            }
            Command::Refresh => {
                self.apply_viewport(action.viewport);
                self.finish_pending_save();
                self.session = action.session;
                self.request = 0;
                self.refresh(progress(), false);
            }
            Command::CloseResult(id)
                if self.result.as_ref().is_some_and(|result| result.id == id) =>
            {
                self.close_result();
            }
            Command::Journal { limit } => {
                let id = action.review_id.expect("journal id");
                self.journal = Some((id, self.host.action_history()));
                self.emit_journal(id, Viewport { first: 0, limit });
            }
            Command::JournalPage { id, viewport } => self.emit_journal(id, viewport),
            Command::CloseJournal(id) => {
                self.journal.take_if(|(open, _)| *open == id);
            }
            Command::ChangeJournals => self.emit_change_journals(),
            Command::EnlargeJournal(asked) => {
                let result = self.host.enlarge_journal(&asked);
                // First how they are now, so that what is said of it finds them right.
                self.emit_change_journals();
                self.events.emit(0, Event::JournalEnlarged(result));
            }
            Command::Suggest { limit } if action.session == self.session => {
                let id = action.suggest_id.expect("suggest id");
                self.suggest(id, limit, action.settings, progress());
            }
            Command::FindDuplicates { within, limit } if action.session == self.session => {
                let id = action.duplicates_id.expect("duplicates id");
                self.find_duplicates(id, within, limit, action.settings, progress());
            }
            Command::DuplicatesPage { id, viewport } => self.emit_duplicates(id, viewport),
            Command::Estimate { way, what, .. } if action.session == self.session => {
                let id = action.shrink_id.expect("shrink id");
                self.estimate(id, way, &what, progress());
            }
            Command::Shrink(id) => self.shrink(id, progress()),
            Command::SetGroupOpen {
                id,
                index,
                open,
                viewport,
            } => {
                self.set_group_open(id, index, open);
                self.emit_duplicates(id, viewport);
            }
            Command::Preview { of, width, height } => self.preview(of, width, height),
            Command::ToggleCopy { id, group, copy } if self.active(action.session) => {
                self.toggle_copies(id, group, Some(copy), None);
            }
            Command::ToggleOtherCopies { id, group, clear } if self.active(action.session) => {
                self.toggle_copies(id, group, None, clear);
            }
            Command::SuggestPage { id, viewport } => self.emit_suggestions(id, viewport),
            Command::ToggleSuggestion { id, index, item } if self.active(action.session) => {
                self.toggle_suggestion(id, index, item);
            }
            Command::SetSuggestionOpen {
                id,
                index,
                open,
                viewport,
            } => {
                if let Some((found_id, found)) = &mut self.found
                    && *found_id == id
                {
                    found.set_open(index, open);
                }
                self.emit_suggestions(id, viewport);
            }
            Command::Search { query } if action.session == self.session => {
                let blank = query.trim().is_empty();
                if !blank && self.rows.is_none() {
                    return;
                }
                self.apply_viewport(action.viewport);
                self.request = action.request;
                self.query_revision = action.query_revision;
                if blank {
                    self.search = None;
                    self.dirty = true;
                } else {
                    self.start_search(query);
                }
            }
            Command::SetSort(sort) if action.session == self.session => {
                self.apply_viewport(action.viewport);
                self.request = action.request;
                self.set_sort(sort);
            }
            Command::Navigate(movement) if action.session == self.session => {
                self.apply_viewport(action.viewport);
                self.request = action.request;
                if self.can_change_rows() {
                    if let Some(search) = &mut self.search {
                        search.navigate(movement, &mut self.search_viewport);
                    } else {
                        let mut viewport = self.viewport;
                        let (rows, tree) = self.live_rows();
                        rows.navigate(tree, movement, &mut viewport);
                        self.viewport = viewport;
                    }
                }
                self.dirty = true;
            }
            Command::Map(MapCommand::Hide) if action.session == self.session => {
                self.apply_viewport(action.viewport);
                self.request = action.request;
                self.map = None;
                if self.search.is_none() && self.can_change_rows() {
                    let mut viewport = self.viewport;
                    let (rows, tree) = self.live_rows();
                    rows.reveal_current(tree, &mut viewport);
                    self.viewport = viewport;
                }
                self.dirty = true;
            }
            Command::Map(command) if action.session == self.session && self.can_change_rows() => {
                self.change_map(command);
            }
            Command::OpenBranch { row, toggle } if action.session == self.session => {
                self.apply_viewport(action.viewport);
                self.request = action.request;
                if self.search.is_none() && self.can_change_rows() {
                    let mut viewport = self.viewport;
                    let (rows, tree) = self.live_rows();
                    rows.open_branch(tree, row, toggle, &mut viewport);
                    self.viewport = viewport;
                }
                self.dirty = true;
            }
            Command::RowPath {
                row,
                action: path_action,
            } if action.session == self.session
                && action.query_revision == self.query_revision
                && self.can_change_rows()
                && self.active(action.session) =>
            {
                let tree = &self.scan.as_ref().unwrap().outcome.as_ref().unwrap().tree;
                if let Some(node) = self.shown_node(row) {
                    self.emit(Event::RowPath {
                        row,
                        parts: tree.path(node).into_iter().map(<[u8]>::to_vec).collect(),
                        folder: tree
                            .flags(node)
                            .contains(gigasift_core::record::Flags::DIRECTORY),
                        action: path_action,
                    });
                }
            }
            Command::Ignore(what) if action.session == self.session => {
                let node = match what {
                    ToIgnore::Row(row) if action.query_revision == self.query_revision => {
                        self.row_node(row)
                    }
                    ToIgnore::Row(_) => None,
                    ToIgnore::Suggested { id, index, item } => self
                        .found
                        .as_ref()
                        .filter(|(found, _)| *found == id)
                        .and_then(|(_, found)| found.item(index, item)),
                };
                if let Some(node) = node {
                    self.ignore(node);
                }
            }
            Command::SetOpen { row, open } if self.search.is_none() && self.can_change_rows() => {
                let (rows, tree) = self.live_rows();
                self.dirty |= rows.set_open(tree, row, open);
            }
            Command::SetCurrent(row) if self.can_change_rows() => {
                self.set_current(row);
            }
            Command::ToggleChecked { row, make_current }
                if action.session == self.session
                    && action.query_revision == self.query_revision
                    && self.active(action.session) =>
            {
                self.toggle_checked(row, make_current);
            }
            Command::ClearSelection { generation }
                if action.session == self.session && self.active(action.session) =>
            {
                let cleared = self.selection.as_mut().is_some_and(|s| s.clear(generation));
                self.dirty |= cleared;
                self.checks_changed |= cleared;
            }
            _ => {}
        }
    }

    fn close_result(&mut self) {
        if self.result.take().is_some() {
            self.host.close_removal_result();
        }
    }

    fn set_current(&mut self, row: RowKey) {
        if self.map.is_some() {
            self.change_map(MapCommand::Current(row));
        } else if let Some(search) = &mut self.search {
            self.dirty |= search.set_current(row);
        } else {
            let (rows, tree) = self.live_rows();
            self.dirty |= rows.set_current(tree, row);
        }
    }

    fn change_map(&mut self, command: MapCommand) {
        let found = self.search.as_mut().and_then(Search::current);
        let rows = self.rows.as_mut().expect("live rows");
        let scan = self.scan.as_ref().expect("open scan");
        let tree = &scan.outcome.as_ref().expect("live tree").tree;
        let generation = rows.generation();
        let node = |row| node_of(tree, generation, row);
        let current = match (command, &mut self.map) {
            (MapCommand::Show { width, height }, Some(map)) => {
                map.resize(width, height);
                None
            }
            (MapCommand::Show { width, height }, map @ None) => {
                // What was found is shown in its folder.
                let found = found.and_then(node);
                let current = found.or_else(|| Some(NodeId(rows.current(tree)?.slot)));
                *map = Some(Map::new(tree, current, width, height));
                current
            }
            (_, None) => return,
            (MapCommand::Current(row), Some(map)) => {
                node(row).inspect(|&node| map.follow(tree, node))
            }
            (MapCommand::Enter(row), Some(map)) => {
                node(row).and_then(|folder| map.enter(tree, folder))
            }
            (MapCommand::Up(levels), Some(map)) => map.up(tree, levels),
            (MapCommand::Hide, _) => unreachable!("handled before"),
        };
        if let Some(node) = current {
            rows.show(tree, node);
        }
        self.dirty = true;
    }

    fn publish_map(&mut self) {
        let Some(map) = &mut self.map else {
            return;
        };
        let rows = self.rows.as_mut().expect("live rows");
        let scan = self.scan.as_ref().expect("open scan");
        let tree = &scan.outcome.as_ref().expect("live tree").tree;
        let current = rows.current(tree).map(|row| NodeId(row.slot));
        let page = map.page(
            tree,
            rows.generation(),
            current,
            self.selection.as_ref(),
            self.host.as_ref(),
            self.locale,
        );
        self.emit(Event::Map(Arc::new(page)));
    }

    fn toggle_checked(&mut self, row: RowKey, make_current: bool) {
        if self.selection.is_none() {
            return;
        }
        let node = self.shown_node(row);
        let selection = self.selection.as_mut().unwrap();
        let tree = &self.scan.as_ref().unwrap().outcome.as_ref().unwrap().tree;
        if let Some(node) = node {
            match selection.toggle(tree, node) {
                Ok(()) => {
                    self.dirty = true;
                    self.checks_changed = true;
                    if make_current {
                        self.set_current(row);
                    }
                }
                Err(folder) => self.emit(Event::Covered(covered_selection(
                    self.locale,
                    &display_name(tree.name(folder)),
                ))),
            }
        }
    }

    fn start_search(&mut self, query: String) {
        self.restoring_search = false;
        if self.search.is_none() {
            self.search_viewport = self.viewport;
        }
        self.search_viewport.first = 0;
        let generation = self.rows.as_ref().unwrap().generation();
        let mut search = Search::new(generation, query);
        search.sort = self.sort;
        self.search = Some(search);
        self.dirty = true;
    }

    fn set_sort(&mut self, sort: SortOrder) {
        self.dirty = true;
        if self.sort == sort {
            return;
        }
        self.sort = sort;
        if let Some(rows) = &mut self.rows {
            rows.set_sort(sort);
        }
        if let Some(search) = &mut self.search {
            let tree = &self.scan.as_ref().unwrap().outcome.as_ref().unwrap().tree;
            search.set_sort(tree, sort);
            self.search_viewport.first = 0;
        } else {
            self.viewport.first = 0;
        }
    }

    fn advance_search(&mut self) {
        let tree = &self.scan.as_ref().unwrap().outcome.as_ref().unwrap().tree;
        let search = self.search.as_mut().unwrap();
        let previous = search.state();
        let count = search.len();
        let state = search.advance(tree, BATCH);
        let changed = search.len() != count || search.visible_changed(self.search_viewport);
        let mut current = search.current();
        if self.map.is_some() {
            current = self.rows.as_mut().unwrap().current(tree);
        }
        if self.active(self.session) {
            if changed {
                self.dirty = true;
                self.publish_page();
            }
            if state != previous {
                self.emit(Event::Search {
                    revision: self.query_revision,
                    state,
                    current,
                });
            }
        }
    }

    fn finish_pending_save(&mut self) {
        if self.save_pending {
            self.save();
        }
    }

    fn open(&mut self, target: ScanTarget, progress: Arc<Progress>, retry: bool) {
        self.restoring_search = false;
        self.target = Some(target.clone());
        // Another drive need not wait for a search on this one, which has its own hold on it.
        if let Some(seeking) = self.seeking.take() {
            seeking.stop.cancel();
        }
        if let Some(advising) = self.advising.take() {
            advising.stop.cancel();
        }
        if let Some(finding) = self.finding.take() {
            finding.stop.cancel();
        }
        self.found = None;
        self.duplicates = None;
        self.scan = None;
        self.rows = None;
        self.map = None;
        self.selection = None;
        self.search = None;
        self.save_pending = false;
        self.save_warning = None;
        self.fallback = None;
        self.scan_error = None;
        let (result, fallback) = if !self.active(self.session) || progress.is_cancelled() {
            (Err(HostError::Cancelled), None)
        } else {
            watch(
                self.events,
                self.shared,
                self.clock,
                self.session,
                &progress,
                || {},
                |signals| self.host.open_scan(&target, signals),
            )
        };
        if !self.active(self.session) {
            return;
        }
        match result {
            result if progress.is_cancelled() || matches!(result, Err(HostError::Cancelled)) => {
                if retry {
                    self.fail(Problem::RescanRequired, false);
                } else {
                    self.target = None;
                    self.emit(Event::Phase(Phase::Choose));
                }
            }
            Ok(scan) if scan.outcome.is_some() => {
                self.scan = Some(Arc::new(scan));
                self.advance_generation();
                self.rows = Some(FolderRows::new(self.generation, self.sort));
                self.ready(fallback, false);
            }
            Ok(_) => self.fail(Problem::RescanRequired, false),
            Err(error) => self.fail(problem(error), false),
        }
    }

    fn advance_generation(&mut self) {
        self.generation = (self.generation + 1).max(self.session);
    }

    fn refresh(&mut self, progress: Arc<Progress>, after_action: bool) {
        self.selection = None;
        if !self.active(self.session) {
            return;
        }
        let Some(target) = self.target.clone() else {
            return;
        };
        self.stop_seeking();
        self.stop_finding();
        self.stop_shrinking();
        self.found = None;
        self.duplicates = None;
        let Some(scan) = self.scan.as_mut().map(sole) else {
            self.open(target, progress, true);
            return;
        };
        let memory = scan
            .outcome
            .as_ref()
            .zip(self.rows.as_ref())
            .map(|(outcome, rows)| rows.remember(&outcome.tree));
        let (result, fallback) = if progress.is_cancelled() {
            (Err(HostError::Cancelled), None)
        } else {
            watch(
                self.events,
                self.shared,
                self.clock,
                self.session,
                &progress,
                || {
                    if let Some(result) = &self.result {
                        result.publish_requested(self.shared, self.events);
                    }
                },
                |signals| self.host.refresh_scan(&target, scan, signals),
            )
        };
        if !self.active(self.session) {
            // Actions queued before the new choice must not read rows of a changed tree.
            self.rows = None;
            self.search = None;
            return;
        }
        let scan = self.scan.as_ref().expect("refresh target");
        match (result, &scan.outcome) {
            (Ok(()), Some(outcome)) => {
                self.generation = (self.generation + 1).max(self.session);
                self.rows = None;
                let mut rows = FolderRows::new(self.generation, self.sort);
                if let Some(memory) = memory {
                    rows.restore(&outcome.tree, memory);
                }
                self.rows = Some(rows);
                self.ready(fallback, after_action);
            }
            (Err(error), outcome)
                if after_action || (!progress.is_cancelled() && error != HostError::Cancelled) =>
            {
                self.fail(problem(error), outcome.is_some() && self.rows.is_some());
            }
            (Err(_), Some(_)) if self.rows.is_some() => {
                if self.scan_error.is_none() {
                    self.selection = Some(Selection::new(self.rows.as_ref().unwrap().generation()));
                }
                let scan = self.publish_retained_page();
                self.emit(Event::RefreshCancelled {
                    scan,
                    error: self.scan_error,
                });
            }
            _ => self.fail(Problem::RescanRequired, false),
        }
    }

    fn fail(&mut self, problem: Problem, previous: bool) {
        if !previous {
            self.rows = None;
            self.search = None;
            self.save_warning = None;
            self.fallback = None;
        }
        self.scan_error = previous.then_some(problem);
        self.save_pending = false;
        let previous = previous.then(|| self.publish_retained_page());
        self.emit(Event::Failed { problem, previous });
    }

    fn publish_retained_page(&mut self) -> RetainedScan {
        self.update_viewport();
        self.publish_page();
        let scan = self.scan.as_ref().expect("open scan");
        RetainedScan {
            saved_at: scan.save_history.saved_at,
            warning: self.save_warning,
            fallback: self.fallback,
        }
    }

    fn ready(&mut self, fallback: Option<Problem>, after_action: bool) {
        self.selection = Some(Selection::new(self.generation));
        self.save_warning = None;
        self.fallback = fallback;
        self.scan_error = None;
        if let Some(search) = &mut self.search {
            search.restart(self.generation);
            self.restoring_search = after_action && self.search_viewport.first > 0;
            if !after_action {
                self.search_viewport.first = 0;
            }
        }
        if self.map.is_some() {
            let (rows, tree) = self.live_rows();
            let current = rows.current(tree).map(|row| NodeId(row.slot));
            let tree = &self.scan.as_ref().unwrap().outcome.as_ref().unwrap().tree;
            self.map.as_mut().unwrap().renew(tree, current);
        }
        self.update_viewport();
        self.dirty = true;
        self.publish_page();
        let scan = self.scan.as_ref().expect("open scan");
        let outcome = scan.outcome.as_ref().expect("live tree");
        let totals = outcome.tree.totals(outcome.tree.root());
        self.save_pending = scan.save_due;
        self.emit(Event::Ready(ScanInfo {
            generation: self.generation,
            method: outcome.method,
            full_scan_reason: scan.full_scan_reason,
            allocated: totals.allocated,
            used_bytes: scan.used_bytes,
            files: totals.files,
            folders: totals.dirs.saturating_sub(1),
            unreadable: outcome.unreadable,
            scanned_at: outcome.meta.taken_at,
            local_scan_time: self.host.local_date(outcome.meta.taken_at),
            saved_at: scan.save_history.saved_at,
            can_shrink: self.host.shrinker(scan).is_some(),
        }));
    }

    fn update_viewport(&mut self) {
        let latest = *self.shared.viewport.lock().unwrap();
        self.apply_viewport(latest);
    }

    fn apply_viewport(&mut self, latest: Option<ViewportRequest>) {
        if let Some(latest) = latest
            && latest.session == self.session
            && latest.query_revision == self.query_revision
            && latest.request > self.request
        {
            self.request = latest.request;
            if self.search.is_some() {
                self.search_viewport = latest.viewport;
            } else {
                self.viewport = latest.viewport;
            }
            self.dirty = true;
        }
    }

    fn live_rows(&mut self) -> (&mut FolderRows, &Tree) {
        let rows = self.rows.as_mut().expect("live rows");
        let scan = self.scan.as_ref().expect("open scan");
        let tree = &scan.outcome.as_ref().expect("live tree").tree;
        (rows, tree)
    }

    fn publish_page(&mut self) {
        if self.restoring_search {
            let search = self.search.as_ref();
            if search.is_some_and(|search| {
                search.state().running
                    && (search.len() as u64)
                        < self.search_viewport.first + u64::from(self.search_viewport.limit)
            }) {
                self.dirty = false;
                return;
            }
            self.restoring_search = false;
        }
        self.find_programs();
        let rows = self.rows.as_mut().expect("live rows");
        let scan = self.scan.as_ref().expect("open scan");
        let tree = &scan.outcome.as_ref().expect("live tree").tree;
        let (mut page, mut current) = if let Some(search) = &mut self.search {
            self.search_page_revision += u64::from(self.dirty);
            search.page(
                tree,
                self.search_viewport,
                self.search_page_revision,
                self.host.as_ref(),
                self.locale,
            )
        } else {
            let current = rows.current(tree);
            let page = rows.page(tree, self.viewport, self.host.as_ref(), self.locale);
            (page, current)
        };
        let selection = self
            .selection
            .as_ref()
            .map_or_else(Default::default, |selection| {
                for row in &mut page.rows {
                    row.check = selection.check(tree, row.key, self.locale);
                }
                selection.summary(tree.totals(tree.root()).allocated)
            });
        if let Some((_, programs)) = &self.programs_in {
            for row in &mut page.rows {
                let node = NodeId(row.key.parts().1);
                row.program = programs.folders.get(&node).cloned();
            }
        }
        if self.map.is_some() {
            current = rows.current(tree);
        }
        self.dirty = false;
        self.publish_map();
        self.emit(Event::Page {
            request: self.request,
            query_revision: self.query_revision,
            page,
            current,
            selection,
            search: self.search.as_ref().map(Search::state),
        });
    }

    fn save(&mut self) {
        self.save_pending = false;
        self.emit(Event::Phase(Phase::Saving));
        let scan = sole(self.scan.as_mut().expect("open scan"));
        self.save_warning = self.host.save_scan(scan).err().map(|_| Warning::SaveFailed);
        let saved_at = scan.save_history.saved_at;
        self.emit(Event::SaveFinished {
            saved_at,
            warning: self.save_warning,
        });
    }
}

/// The node of any row, also one that is not in sight. Not of the root.
fn node_of(tree: &Tree, generation: u64, row: RowKey) -> Option<NodeId> {
    let node = NodeId(row.slot);
    let here = row.generation == generation && node != tree.root();
    (here && tree.contains(node)).then_some(node)
}

fn problem(error: HostError) -> Problem {
    match error {
        HostError::NotFound => Problem::NotFound,
        HostError::VolumeChanged => Problem::VolumeChanged,
        HostError::InvalidPath => Problem::InvalidPath,
        HostError::AccessDenied => Problem::AccessDenied,
        HostError::Unsupported(_) => Problem::Unsupported,
        HostError::ReadFailed(_) | HostError::SaveFailed(_) => Problem::ReadFailed,
        HostError::Cancelled => Problem::RescanRequired,
    }
}

// The observer sees only scan signals. The host and tree stay on the worker.
fn watch<T>(
    events: &Publisher,
    shared: &Shared,
    clock: &ProgressClock,
    session: u64,
    progress: &Arc<Progress>,
    poll: impl Fn() + Send,
    scan: impl FnOnce(ScanSignals) -> Result<T, HostError>,
) -> (Result<T, HostError>, Option<Problem>) {
    let done = AtomicBool::new(false);
    let (fallback, reasons) = mpsc::channel();
    let started = (clock.now)();
    thread::scope(|scope| {
        let done = &done;
        let observer = scope.spawn(move || {
            let mut sampler = ProgressSampler::default();
            let mut last_fallback = None;
            while !shared.closed.load(Ordering::Acquire) {
                poll();
                let finished = done.load(Ordering::Acquire);
                for reason in reasons.try_iter() {
                    let reason = problem(reason);
                    last_fallback = Some(reason);
                    events.emit(session, Event::Fallback(reason));
                }
                if finished {
                    break;
                }
                if !progress.is_cancelled()
                    && let Some(sample) =
                        sampler.sample((clock.now)().saturating_sub(started), progress)
                {
                    events.emit(session, Event::Progress(sample));
                }
                (clock.wait)();
            }
            if shared.closed.load(Ordering::Acquire) {
                progress.cancel();
            }
            last_fallback
        });
        let stop = StopObserver {
            done,
            thread: observer.thread().clone(),
        };
        let result = scan(ScanSignals {
            progress: Arc::clone(progress),
            fallback,
        });
        drop(stop);
        (result, observer.join().unwrap())
    })
}

struct StopObserver<'a> {
    done: &'a AtomicBool,
    thread: Thread,
}

impl Drop for StopObserver<'_> {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

fn watch_removal(
    events: &Publisher,
    clock: &ProgressClock,
    id: ReviewId,
    progress: &Progress,
    baseline: u64,
    done: &AtomicBool,
) {
    let started = (clock.now)();
    let mut last_items = 0;
    let mut sampler = ProgressSampler::default();
    while !done.load(Ordering::Acquire) {
        let items = progress.items().saturating_sub(baseline);
        if items != last_items && sampler.due((clock.now)().saturating_sub(started)) {
            last_items = items;
            events.emit(id.session, Event::ReviewProgress { id, items });
        }
        (clock.wait)();
    }
}

fn watch_shrink(
    events: &Publisher,
    clock: &ProgressClock,
    id: ShrinkId,
    progress: &Progress,
    ended: &AtomicBool,
) {
    let started = (clock.now)();
    let mut last = None;
    let mut sampler = ProgressSampler::default();
    while !ended.load(Ordering::Acquire) {
        let now = (progress.bytes_done(), progress.bytes_total());
        if last != Some(now) && sampler.due((clock.now)().saturating_sub(started)) {
            last = Some(now);
            let stage = Stage::Working {
                done: now.0,
                total: now.1,
                stopping: false,
            };
            events.emit(0, Event::Shrink { id, stage });
        }
        (clock.wait)();
    }
}

#[derive(Default)]
struct ProgressSampler {
    last: Duration,
}

impl ProgressSampler {
    fn due(&mut self, now: Duration) -> bool {
        if now.saturating_sub(self.last) < PROGRESS_INTERVAL {
            return false;
        }
        self.last = now;
        true
    }

    fn sample(&mut self, now: Duration, progress: &Progress) -> Option<ScanProgress> {
        if !self.due(now) {
            return None;
        }
        let total = progress.bytes_total();
        Some(ScanProgress {
            items: progress.items(),
            bytes: (total > 0).then(|| (progress.bytes_done(), total)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_uses_the_supplied_clock_and_only_reports_known_bytes() {
        let progress = Progress::default();
        let mut sampler = ProgressSampler::default();
        let mut millis = 99;
        let mut sample = |millis| sampler.sample(Duration::from_millis(millis), &progress);
        progress.add_items(5);
        progress.add_bytes(10);
        assert_eq!(sample(millis), None);
        millis += 1;
        assert_eq!(
            sample(millis),
            Some(ScanProgress {
                items: 5,
                bytes: None
            })
        );
        progress.add_items(1);
        progress.set_bytes_total(20);
        assert_eq!(sample(199), None);
        assert_eq!(
            sample(200),
            Some(ScanProgress {
                items: 6,
                bytes: Some((10, 20))
            })
        );
        assert_eq!(sample(200), None);
    }
}
