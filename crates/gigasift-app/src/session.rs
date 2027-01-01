//! The window's commands and snapshots.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::Thread;

use gigasift_actions::Way;
use gigasift_core::scan::{FullScanReason, Method, Progress};

use crate::change_journal::{ChangeJournal, Enlargement, JournalError, VolumeJournal};
use crate::duplicates::{CopyId, Duplicates, DuplicatesId, FindStep, Picture};
use crate::host::{Host, LocalDateTime, ScanTarget, VolumeListing};
use crate::journal::JournalPage;
use crate::map::{MapCommand, MapPage};
use crate::programs::desk::Desk;
use crate::programs::known::Known;
use crate::programs::{Listing, ProgramId, ProgramsView, Removal, RemovalWay, Told};
use crate::removal::{
    FollowUp, RemovalError, RemovalMode, ResultPage, ResultSummary, ReviewId, ReviewPage,
};
use crate::rows::{Page, RowKey, SortOrder, Viewport};
use crate::selection::SelectionSummary;
use crate::settings::{Amount, MOST_IGNORED, Saver, SettingChange, Settings, SettingsNotice};
use crate::shrink::{ShrinkError, ShrinkId, Shrinking, Stage, ToShrink};
use crate::suggest::{SeekStep, SuggestId, Suggestions};
use crate::text::{Locale, TextKey, text};
use crate::worker::{ProgressClock, Publisher};

const ACTION_CAPACITY: usize = 32;
const REVIEW_TAKEN: u64 = u64::MAX;
static NEXT_REVIEW: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    ListVolumes,
    Open(ScanTarget),
    Refresh,
    Cancel,
    Search {
        query: String,
    },
    Viewport(Viewport),
    SetOpen {
        row: RowKey,
        open: bool,
    },
    SetSort(SortOrder),
    SetCurrent(RowKey),
    ToggleChecked {
        row: RowKey,
        make_current: bool,
    },
    ClearSelection {
        generation: u64,
    },
    Review {
        generation: u64,
        mode: RemovalMode,
        limit: u16,
        row_if_empty: Option<RowKey>,
    },
    ReviewPage {
        id: ReviewId,
        viewport: Viewport,
    },
    AnswerReview {
        id: ReviewId,
        accept: bool,
    },
    ResultPage {
        id: ReviewId,
        viewport: Viewport,
    },
    CloseResult(ReviewId),
    /// Reads the journal of the operations again.
    Journal {
        limit: u16,
    },
    JournalPage {
        id: ReviewId,
        viewport: Viewport,
    },
    CloseJournal(ReviewId),
    /// Reads how far the change journals of the volumes can grow.
    ChangeJournals,
    EnlargeJournal(Enlargement),
    /// Looks for suggestions in the live scan, beside everything else.
    Suggest {
        limit: u16,
    },
    CancelSuggest,
    SuggestPage {
        id: SuggestId,
        viewport: Viewport,
    },
    SetSuggestionOpen {
        id: SuggestId,
        /// [`Suggested::index`](crate::suggest::Suggested::index).
        index: u32,
        open: bool,
        viewport: Viewport,
    },
    /// Looks for duplicates in the live scan, beside everything else. Not while suggestions are
    /// looked for, as both read the disk.
    FindDuplicates {
        /// The folder to look in, or else all that was scanned.
        within: Option<RowKey>,
        limit: u16,
    },
    CancelDuplicates,
    /// Reads the installed programs, whatever is scanned.
    ListPrograms,
    /// Starts to remove a program of the list, after the user has confirmed it. One at a time, and
    /// not while something else is being removed.
    Uninstall(ProgramId),
    /// The uninstaller goes on if it is still open.
    StopWaiting,
    /// How the last removal ended was seen.
    DismissUninstall,
    /// Looks at what compressing files where they are would save, or at what bringing them back
    /// would take. It ends with a question, in place of any other that was open.
    Estimate {
        way: Way,
        what: ToShrink,
        /// What the user knows it by.
        name: String,
    },
    /// The yes to the question with this id. One thing that changes the disk goes on at a time.
    Shrink(ShrinkId),
    /// The no to the question, or the stop of the work, which ends after the file that it is at.
    /// Once it has ended, its end was seen.
    LeaveShrink,
    DuplicatesPage {
        id: DuplicatesId,
        viewport: Viewport,
    },
    SetGroupOpen {
        id: DuplicatesId,
        /// [`DuplicateRow::Group::index`](crate::duplicates::DuplicateRow::Group::index).
        index: u32,
        open: bool,
        viewport: Viewport,
    },
    /// Asks for the image in one copy, no larger than this. A folder gets no answer, and neither
    /// does a copy of which another is asked before its turn comes.
    Preview {
        of: CopyId,
        width: u32,
        height: u32,
    },
    /// Does nothing to the last copy that is not checked.
    ToggleCopy {
        id: DuplicatesId,
        group: u32,
        copy: u32,
    },
    /// Checks all the copies of a group but the one proposed to stay, or unchecks them if
    /// `clear`. Without it, does the one of the two that changes something.
    ToggleOtherCopies {
        id: DuplicatesId,
        group: u32,
        clear: Option<bool>,
    },
    /// Of a suggestion, or of one of its items.
    ToggleSuggestion {
        id: SuggestId,
        index: u32,
        item: Option<u32>,
    },
    /// Reviews the zips of one suggestion, without the selection.
    ReviewSuggestedZip {
        generation: u64,
        id: SuggestId,
        index: u32,
        limit: u16,
    },
    /// Reviews these folders for the Recycle Bin by their full paths, without the selection. Those
    /// that are not in the scan are left out.
    ReviewFolders {
        generation: u64,
        paths: Vec<String>,
        limit: u16,
    },
    /// Asks for the list of a permanent action on the operation of a result.
    FollowUp {
        result: ReviewId,
        follow_up: FollowUp,
        limit: u16,
    },
    /// Never suggests an item or what it holds again, nor looks for copies there. Answered by
    /// [`Event::Ignored`].
    Ignore(ToIgnore),
    Navigate(RowMove),
    Map(MapCommand),
    OpenBranch {
        row: Option<RowKey>,
        toggle: bool,
    },
    RowPath {
        row: RowKey,
        action: PathAction,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToIgnore {
    Row(RowKey),
    /// An item of a suggestion.
    Suggested {
        id: SuggestId,
        index: u32,
        item: u32,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowMove {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathAction {
    OpenInExplorer,
    Copy,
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
pub struct SearchState {
    /// All matches seen so far, including those beyond the result limit.
    pub found: u64,
    pub running: bool,
    /// More than 10,000 matches were found. The first 10,000 in the chosen order are kept.
    pub limited: bool,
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
    pub local_scan_time: Option<LocalDateTime>,
    pub saved_at: Option<i64>,
    /// Files can be compressed where they are.
    pub can_shrink: bool,
}

/// Save and fallback status of a scan kept after a refresh.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetainedScan {
    pub saved_at: Option<i64>,
    pub warning: Option<Warning>,
    pub fallback: Option<Problem>,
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
        query_revision: u64,
        page: Page,
        current: Option<RowKey>,
        selection: SelectionSummary,
        /// Search status for this page's tree and query.
        search: Option<SearchState>,
    },
    Search {
        revision: u64,
        state: SearchState,
        current: Option<RowKey>,
    },
    Map(Arc<MapPage>),
    Covered(String),
    ReviewPage(ReviewPage),
    ReviewStarted {
        id: ReviewId,
    },
    ReviewProgress {
        id: ReviewId,
        items: u64,
    },
    ReviewFinished {
        id: ReviewId,
        result: Result<Option<ResultPage>, RemovalError>,
        refreshing: bool,
    },
    ResultPage(ResultPage),
    JournalPage(JournalPage),
    ChangeJournals(Vec<VolumeJournal>),
    JournalEnlarged(Result<ChangeJournal, JournalError>),
    Suggestions {
        id: SuggestId,
        state: Suggestions,
    },
    Duplicates {
        id: DuplicatesId,
        state: Duplicates,
    },
    Programs(Told),
    /// How the compression of files where they are goes on. It does not stop with a new scan.
    Shrink {
        id: ShrinkId,
        stage: Stage,
    },
    /// `None` if there is nothing to show of it.
    Preview {
        of: CopyId,
        picture: Option<Arc<Picture>>,
    },
    SaveFinished {
        saved_at: Option<i64>,
        warning: Option<Warning>,
    },
    Failed {
        problem: Problem,
        previous: Option<RetainedScan>,
    },
    RefreshCancelled {
        scan: RetainedScan,
        error: Option<Problem>,
    },
    RowPath {
        row: RowKey,
        parts: Vec<Vec<u8>>,
        folder: bool,
        action: PathAction,
    },
    /// An item to be ignored from now on. Without a path it cannot be, and the notice of the
    /// settings says so.
    Ignored {
        name: String,
        path: Option<String>,
    },
    /// Whether the last changes of the settings were saved.
    SettingsSaved(bool),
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
    /// While it is shown.
    pub map: Option<Arc<MapPage>>,
    pub selection: SelectionSummary,
    pub review: Option<ReviewPage>,
    pub result: Option<ResultPage>,
    pub result_refreshing: bool,
    pub search: Option<SearchState>,
    pub suggestions: Suggestions,
    pub duplicates: Duplicates,
    pub programs: ProgramsView,
    /// Files being compressed where they are, or about to be.
    pub shrinking: Option<Shrinking>,
    /// The page is from before a refresh. Its row actions are suspended.
    pub previous: bool,
    pub progress: Option<ScanProgress>,
    pub fallback: Option<Problem>,
    pub warning: Option<Warning>,
    pub error: Option<Problem>,
    /// A failed refresh left no scan to display.
    pub no_scan_to_show: bool,
    pub settings: Arc<Settings>,
    pub settings_notice: Option<SettingsNotice>,
    /// Of the volumes that can have one, once asked.
    pub journals: Option<Vec<VolumeJournal>>,
}

impl ViewState {
    /// Files are being compressed or brought back.
    pub fn is_shrinking(&self) -> bool {
        self.shrinking.as_ref().is_some_and(Shrinking::is_working)
    }

    pub fn problem_text(&self, locale: Locale) -> Option<String> {
        let mut message = text(locale, TextKey::Problem(self.error?));
        if self.no_scan_to_show {
            message.push(' ');
            message.push_str(&text(locale, TextKey::NoScanToShow));
        }
        Some(message)
    }

    /// Whether a permanent action on the operation of the open result can be reviewed now.
    pub fn can_follow_up(&self, follow_up: FollowUp) -> bool {
        let result = self.result.as_ref();
        result.is_some_and(|result| self.offers(&result.summary, follow_up))
    }

    /// As [`Self::can_follow_up`], for whoever keeps the result by itself.
    pub fn offers(&self, summary: &ResultSummary, follow_up: FollowUp) -> bool {
        let ready = matches!(self.phase, Phase::Ready | Phase::Saving) && !self.previous;
        !self.result_refreshing
            && self.phase != Phase::Refreshing
            && self.scan.is_some()
            && match follow_up {
                FollowUp::FreeFromBin => summary.can_free > 0,
                // Only a tree from after the operation tells what is there now.
                FollowUp::DeleteSetAside => summary.can_delete > 0 && ready,
            }
    }
}

pub struct WindowApp {
    view: ViewState,
    sort: SortOrder,
    shared: Arc<Shared>,
    actions: Sender<Action>,
    events: Receiver<Envelope>,
    worker: Thread,
    progress: Option<Arc<Progress>>,
    journal: Option<ReviewId>,
    suggest: Option<(SuggestId, Arc<Progress>)>,
    find: Option<(DuplicatesId, Arc<Progress>)>,
    review: Option<(ReviewId, Arc<Progress>)>,
    shrink: Option<Arc<Progress>>,
    request: u64,
    query_revision: u64,
    viewport: Option<ViewportRequest>,
    saver: Saver,
    programs: Desk,
}

/// Loads the settings and starts the worker. The wake function runs on another thread after an
/// event is queued. It must return at once.
pub fn start_worker(
    host: Box<dyn Host>,
    locale: Locale,
    wake: Box<dyn Fn() + Send>,
) -> io::Result<WindowApp> {
    start_with_clock(host, locale, wake, ProgressClock::default())
}

fn start_with_clock(
    mut host: Box<dyn Host>,
    locale: Locale,
    wake: Box<dyn Fn() + Send>,
    clock: ProgressClock,
) -> io::Result<WindowApp> {
    let shared = Arc::new(Shared::default());
    let (actions, inbox) = mpsc::channel();
    let (outbox, events) = mpsc::channel();
    let publisher = Arc::new(Publisher::new(outbox, wake));
    let mut store = host.settings_store();
    let loaded = store.load();
    let saver = {
        // The wake function goes away with the worker, as the window then expects no more events.
        let publisher = Arc::downgrade(&publisher);
        Saver::start(store, move |saved| {
            if let Some(publisher) = publisher.upgrade() {
                publisher.emit(0, Event::SettingsSaved(saved));
            }
        })?
    };
    let programs = Desk::start(host.programs(), Arc::downgrade(&publisher))?;
    let worker = crate::worker::start(host, locale, inbox, publisher, Arc::clone(&shared), clock)?;
    Ok(WindowApp {
        view: ViewState {
            settings_notice: loaded.is_err().then_some(SettingsNotice::StartedAnew),
            settings: Arc::new(loaded.unwrap_or_default()),
            ..ViewState::default()
        },
        sort: SortOrder::default(),
        shared,
        actions,
        events,
        worker,
        progress: None,
        journal: None,
        suggest: None,
        find: None,
        review: None,
        shrink: None,
        request: 0,
        query_revision: 0,
        viewport: None,
        saver,
        programs,
    })
}

impl WindowApp {
    fn list_programs(&mut self) -> Submit {
        let programs = &mut self.view.programs;
        // It is read again after an uninstall.
        if programs.is_reading() || programs.is_waiting() {
            return Submit::Ignored;
        }
        if !self.programs.list() {
            return Submit::Closed;
        }
        programs.listing = Listing::Reading;
        Submit::Accepted
    }

    /// Lets the worker find them in what was scanned.
    fn tell_programs(&self) {
        let from = self.view.settings.little_use();
        let known = Known::new(&self.view.programs.programs, from);
        *self.shared.programs.lock().unwrap() = Some(known);
        self.worker.unpark();
    }

    fn uninstall(&mut self, id: &ProgramId) -> Submit {
        let removing = self.shared.review.load(Ordering::Acquire) != 0 || self.view.is_shrinking();
        let programs = &mut self.view.programs;
        let mut listed = programs.programs.iter();
        let Some(listed) = listed.find(|listed| listed.program.id == *id) else {
            return Submit::Ignored;
        };
        let can = listed.program.removal != RemovalWay::SettingsOnly;
        if !can || removing || programs.is_reading() || programs.is_waiting() {
            return Submit::Ignored;
        }
        let listed = listed.clone();
        if !self.programs.uninstall(listed.clone()) {
            return Submit::Closed;
        }
        programs.removal = Some(Removal { listed, end: None });
        Submit::Accepted
    }

    /// Whether files can be compressed now, or brought back.
    fn can_shrink(&self) -> bool {
        self.view.scan.is_some_and(|scan| scan.can_shrink)
            && matches!(self.view.phase, Phase::Ready | Phase::Saving)
            && !self.view.previous
            && !self.view.is_shrinking()
            && !self.view.programs.is_waiting()
            && self.shared.review.load(Ordering::Acquire) == 0
    }

    fn leave_shrink(&mut self) -> Submit {
        let Some(shrinking) = &mut self.view.shrinking else {
            return Submit::Ignored;
        };
        if let Some(progress) = &self.shrink {
            progress.cancel();
        }
        if let Stage::Working { stopping, .. } = &mut shrinking.stage {
            *stopping = true;
        } else {
            self.view.shrinking = None;
            self.shrink = None;
        }
        Submit::Accepted
    }

    /// A question about a scan that is going, or that something else is about to change.
    fn withdraw_shrink(&mut self) {
        let asks = self.view.shrinking.as_ref();
        if asks.is_some_and(|it| matches!(it.stage, Stage::Estimating | Stage::Asking(_))) {
            self.leave_shrink();
        }
    }

    pub fn submit(&mut self, command: Command) -> Submit {
        if self.shared.closed.load(Ordering::Acquire) {
            return Submit::Closed;
        }
        match command {
            Command::StopWaiting if self.view.programs.is_waiting() => {
                self.programs.stop_waiting();
                return Submit::Accepted;
            }
            Command::DismissUninstall if !self.view.programs.is_waiting() => {
                self.view.programs.removal = None;
                return Submit::Accepted;
            }
            Command::ListPrograms => return self.list_programs(),
            Command::StopWaiting | Command::DismissUninstall => return Submit::Ignored,
            Command::LeaveShrink => return self.leave_shrink(),
            // The scan has to stay as it is, and the disk to itself.
            Command::Refresh
            | Command::Suggest { .. }
            | Command::FindDuplicates { .. }
            | Command::Review { .. }
            | Command::ReviewSuggestedZip { .. }
            | Command::ReviewFolders { .. }
            | Command::FollowUp { .. }
                if self.view.is_shrinking() =>
            {
                return Submit::Ignored;
            }
            // An uninstaller and a removal could be after the same files.
            Command::Review { .. }
            | Command::ReviewSuggestedZip { .. }
            | Command::ReviewFolders { .. }
            | Command::FollowUp { .. }
                if self.view.programs.is_waiting() =>
            {
                return Submit::Ignored;
            }
            _ => {}
        }
        if let Some(result) = &self.view.result {
            match command {
                Command::ResultPage { id, viewport } if id == result.id => {
                    *self.shared.result_viewport.lock().unwrap() = Some((id, viewport));
                    self.worker.unpark();
                    return Submit::Accepted;
                }
                Command::CloseResult(id)
                    if id == result.id && self.shared.review.load(Ordering::Acquire) == 0 => {}
                Command::FollowUp {
                    result: id,
                    follow_up,
                    ..
                } if id == result.id
                    && self.shared.review.load(Ordering::Acquire) == 0
                    && self.view.can_follow_up(follow_up) => {}
                Command::ReviewPage { .. } | Command::AnswerReview { .. } => {}
                Command::ListVolumes | Command::Viewport(_) => {}
                _ => return Submit::Ignored,
            }
        } else if matches!(
            command,
            Command::CloseResult(_) | Command::ResultPage { .. } | Command::FollowUp { .. }
        ) {
            return Submit::Ignored;
        }
        match &command {
            Command::SetSort(sort) if *sort == self.sort => return Submit::Accepted,
            Command::Search { query }
                if !query.trim().is_empty()
                    && (self.view.scan.is_none() || self.view.phase == Phase::Refreshing) =>
            {
                return Submit::Ignored;
            }
            Command::Cancel => {
                self.cancel();
                return Submit::Accepted;
            }
            Command::CancelSuggest => {
                // What is still estimated after it stops too.
                if let (Suggestions::Found(_), Some((_, progress))) =
                    (&self.view.suggestions, &self.suggest)
                {
                    progress.cancel();
                }
                self.stop_seeking();
                return Submit::Accepted;
            }
            Command::Uninstall(id) => return self.uninstall(id),
            Command::Estimate { .. } if !self.can_shrink() => return Submit::Ignored,
            Command::Shrink(id)
                if !self.can_shrink()
                    || (self.view.shrinking.as_ref())
                        .is_none_or(|open| open.id != *id || !open.can_start()) =>
            {
                return Submit::Ignored;
            }
            Command::CancelDuplicates => {
                self.stop_finding();
                return Submit::Accepted;
            }
            Command::Suggest { .. } | Command::FindDuplicates { .. }
                if !matches!(self.view.phase, Phase::Ready | Phase::Saving)
                    || self.view.scan.is_none()
                    || self.view.previous
                    || matches!(self.view.suggestions, Suggestions::Seeking(_))
                    || matches!(self.view.duplicates, Duplicates::Seeking(_)) =>
            {
                return Submit::Ignored;
            }
            Command::SuggestPage { id, .. }
            | Command::SetSuggestionOpen { id, .. }
            | Command::ToggleSuggestion { id, .. }
            | Command::ReviewSuggestedZip { id, .. }
            | Command::Ignore(ToIgnore::Suggested { id, .. })
                if self.suggest.as_ref().is_none_or(|(open, _)| open != id) =>
            {
                return Submit::Ignored;
            }
            Command::DuplicatesPage { id, .. }
            | Command::SetGroupOpen { id, .. }
            | Command::ToggleCopy { id, .. }
            | Command::ToggleOtherCopies { id, .. }
                if self.find.as_ref().is_none_or(|(open, _)| open != id) =>
            {
                return Submit::Ignored;
            }
            Command::Viewport(viewport) => {
                self.request += 1;
                let viewport = Some(ViewportRequest {
                    session: self.view.session,
                    request: self.request,
                    query_revision: self.query_revision,
                    viewport: *viewport,
                });
                self.viewport = viewport;
                *self.shared.viewport.lock().unwrap() = viewport;
                self.worker.unpark();
                return Submit::Accepted;
            }
            Command::Refresh
                if self.view.target.is_none()
                    || matches!(self.view.phase, Phase::Scanning | Phase::Refreshing) =>
            {
                return Submit::Ignored;
            }
            Command::Review { generation, .. }
            | Command::ReviewSuggestedZip { generation, .. }
            | Command::ReviewFolders { generation, .. }
                if !matches!(self.view.phase, Phase::Ready | Phase::Saving)
                    || self
                        .view
                        .scan
                        .is_none_or(|scan| scan.generation != *generation) =>
            {
                return Submit::Ignored;
            }
            Command::ReviewPage { id, .. } | Command::AnswerReview { id, .. } => {
                if self.view.review.as_ref().is_none_or(|page| page.id != *id)
                    || !self.shared.review_is_pending(*id)
                {
                    return Submit::Ignored;
                }
                if matches!(command, Command::AnswerReview { accept: false, .. }) {
                    return if self.invalidate_review() {
                        Submit::Accepted
                    } else {
                        Submit::Ignored
                    };
                }
            }
            Command::Open(_)
            | Command::Refresh
            | Command::Review { .. }
            | Command::ReviewSuggestedZip { .. }
            | Command::ReviewFolders { .. } => {
                if !self.invalidate_review() {
                    return Submit::Ignored;
                }
            }
            _ if self.shared.review.load(Ordering::Acquire) != 0 => return Submit::Ignored,
            Command::SetOpen { .. }
            | Command::SetCurrent(_)
            | Command::ToggleChecked { .. }
            | Command::ClearSelection { .. }
            | Command::Navigate(_)
            | Command::Map(MapCommand::Current(_) | MapCommand::Enter(_) | MapCommand::Up(_))
            | Command::OpenBranch { .. }
            | Command::RowPath { .. }
            | Command::Ignore(_)
                if self.view.phase == Phase::Refreshing =>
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
        let close_result = matches!(command, Command::CloseResult(_));
        let hides_map = command == Command::Map(MapCommand::Hide);
        let target = match &command {
            Command::Open(target) => Some(target.clone()),
            _ => None,
        };
        let query = match &command {
            Command::Search { query } => Some(!query.trim().is_empty()),
            _ => None,
        };
        let sort = match command {
            Command::SetSort(sort) => Some(sort),
            _ => None,
        };
        let moves_view = matches!(
            command,
            Command::Navigate(_)
                | Command::OpenBranch { .. }
                | Command::SetSort(_)
                | Command::Map(MapCommand::Hide)
        );
        let request = self.request + u64::from(query.is_some() || moves_view);
        let query_revision = self.query_revision + u64::from(query.is_some());
        let refresh = command == Command::Refresh;
        let progress = (target.is_some() || refresh).then(|| Arc::new(Progress::default()));
        let session = self.view.session + u64::from(progress.is_some());
        let review = match command {
            Command::Review { generation, .. }
            | Command::ReviewSuggestedZip { generation, .. }
            | Command::ReviewFolders { generation, .. } => Some(generation),
            Command::FollowUp { .. } => Some(self.view.scan.map_or(0, |scan| scan.generation)),
            _ => None,
        };
        if review.is_some() {
            self.withdraw_shrink();
        }
        let mut shrink_id = None;
        let mut suggest_id = None;
        let mut duplicates_id = None;
        let (review_id, action_progress) = if let Some(generation) = review {
            let id = ReviewId {
                session,
                generation,
                serial: NEXT_REVIEW.fetch_add(1, Ordering::Relaxed),
            };
            let progress = Arc::new(Progress::default());
            self.review = Some((id, Arc::clone(&progress)));
            self.shared.review.store(id.serial, Ordering::Release);
            (Some(id), Some(progress))
        } else if matches!(command, Command::Suggest { .. }) {
            let progress = Arc::new(Progress::default());
            let id = SuggestId(NEXT_REVIEW.fetch_add(1, Ordering::Relaxed));
            self.suggest = Some((id, Arc::clone(&progress)));
            self.view.suggestions = Suggestions::Seeking(SeekStep::Looking);
            suggest_id = Some(id);
            (None, Some(progress))
        } else if matches!(command, Command::FindDuplicates { .. }) {
            let progress = Arc::new(Progress::default());
            let id = DuplicatesId(NEXT_REVIEW.fetch_add(1, Ordering::Relaxed));
            self.find = Some((id, Arc::clone(&progress)));
            self.view.duplicates = Duplicates::Seeking(FindStep::default());
            duplicates_id = Some(id);
            (None, Some(progress))
        } else if let Command::Estimate { way, name, .. } = &command {
            self.leave_shrink();
            let progress = Arc::new(Progress::default());
            let id = ShrinkId(NEXT_REVIEW.fetch_add(1, Ordering::Relaxed));
            self.shrink = Some(Arc::clone(&progress));
            self.view.shrinking = Some(Shrinking {
                id,
                way: *way,
                name: name.clone(),
                stage: Stage::Estimating,
                target: self.view.target.clone(),
            });
            shrink_id = Some(id);
            (None, Some(progress))
        } else if let Command::Shrink(id) = command {
            self.stop_seeking();
            self.stop_finding();
            let progress = Arc::new(Progress::default());
            self.shrink = Some(Arc::clone(&progress));
            if let Some(shrinking) = &mut self.view.shrinking {
                shrinking.stage = Stage::Working {
                    done: 0,
                    total: 0,
                    stopping: false,
                };
            }
            shrink_id = Some(id);
            (None, Some(progress))
        } else if matches!(command, Command::Journal { .. }) {
            let id = ReviewId {
                session,
                generation: 0,
                serial: NEXT_REVIEW.fetch_add(1, Ordering::Relaxed),
            };
            self.journal = Some(id);
            (Some(id), None)
        } else {
            (None, progress.clone())
        };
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
            progress: action_progress,
            request,
            query_revision,
            viewport: self.viewport,
            review_id,
            suggest_id,
            duplicates_id,
            shrink_id,
            settings: Arc::clone(&self.view.settings),
        };
        if self.actions.send(action).is_err() {
            self.shared.action_taken();
            return Submit::Closed;
        }
        if close_result {
            self.view.result = None;
            *self.shared.result_viewport.lock().unwrap() = None;
        }
        if let Some(progress) = progress {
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
        if let Some(sort) = sort {
            self.sort = sort;
        }
        if moves_view {
            self.request = request;
        }
        if hides_map {
            self.view.map = None;
        }
        if let Some(nonblank) = query {
            if nonblank {
                self.clear_page();
            }
            self.request = request;
            self.query_revision = query_revision;
            self.viewport = None;
        }
        self.worker.unpark();
        Submit::Accepted
    }

    /// In force at once, whatever the worker is doing, and saved soon after. What was found with
    /// the old limits is no longer shown, and a search that keeps to them is stopped.
    pub fn change_setting(&mut self, change: SettingChange) {
        let mut settings = Settings::clone(&self.view.settings);
        settings.change(change);
        if settings == *self.view.settings {
            return;
        }
        let old = std::mem::replace(&mut self.view.settings, Arc::new(settings));
        let new = Arc::clone(&self.view.settings);
        let no_longer_ignored = new.ignored().len() < old.ignored().len();
        let ignores_differ = new.ignored() != old.ignored();
        if new.thresholds() != old.thresholds() || no_longer_ignored {
            self.hide_suggestions();
        } else if ignores_differ {
            // Those found have let go of what is ignored.
            self.stop_seeking();
        }
        if new.amount(Amount::DuplicateSize) != old.amount(Amount::DuplicateSize) || ignores_differ
        {
            self.hide_duplicates();
        }
        if new.little_use() != old.little_use() {
            self.tell_programs();
        }
        let sent = self.saver.save(new);
        self.view.settings_notice = (!sent).then_some(SettingsNotice::NotSaved);
    }

    /// The user has seen it.
    pub fn dismiss_settings_notice(&mut self) {
        self.view.settings_notice = None;
    }

    pub fn cancel(&mut self) {
        if !self.invalidate_review()
            && let Some((_, progress)) = &self.review
        {
            progress.cancel();
        }
        if let Some(progress) = &self.progress {
            progress.cancel();
        }
        self.stop_seeking();
        self.stop_finding();
    }

    /// What was found stays.
    fn stop_seeking(&mut self) {
        if matches!(self.view.suggestions, Suggestions::Seeking(_))
            && let Some((_, progress)) = self.suggest.take()
        {
            progress.cancel();
            self.view.suggestions = Suggestions::Stopped;
            self.worker.unpark();
        }
    }

    /// What was found stays. Its end still tells whether the next search can go on from it.
    fn stop_finding(&mut self) {
        if matches!(self.view.duplicates, Duplicates::Seeking(_))
            && let Some((_, progress)) = &self.find
        {
            progress.cancel();
            self.view.duplicates = Duplicates::Stopped { kept: false };
            self.worker.unpark();
        }
    }

    /// The suggestions and the duplicates of a scan that is going.
    fn clear_found(&mut self) {
        self.hide_duplicates();
        self.hide_suggestions();
    }

    fn hide_duplicates(&mut self) {
        self.stop_finding();
        self.find = None;
        self.view.duplicates = Duplicates::None;
    }

    fn hide_suggestions(&mut self) {
        self.stop_seeking();
        self.suggest = None;
        self.view.suggestions = Suggestions::None;
    }

    pub fn cancel_removal(&self) {
        if let Some((_, progress)) = &self.review {
            progress.cancel();
        }
    }

    pub fn cancel_review(&mut self) {
        self.invalidate_review();
    }

    /// The id of the last reading of the journal.
    pub fn journal_id(&self) -> Option<ReviewId> {
        self.journal
    }

    pub fn review_id(&self) -> Option<ReviewId> {
        self.review.as_ref().map(|(id, _)| *id)
    }

    fn invalidate_review(&mut self) -> bool {
        if let Some((id, progress)) = &self.review {
            if self.shared.review.compare_exchange(
                id.serial,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) == Err(REVIEW_TAKEN)
            {
                return false;
            }
            progress.cancel();
            self.view.review = None;
            self.worker.unpark();
        }
        true
    }

    pub fn try_event(&mut self) -> Option<Envelope> {
        let mut remaining = usize::MAX;
        self.try_event_in(&mut remaining)
    }

    /// Counts discarded events against the same budget as visible events.
    pub fn try_event_in(&mut self, remaining: &mut usize) -> Option<Envelope> {
        while *remaining > 0 {
            let mut envelope = self.events.try_recv().ok()?;
            *remaining -= 1;
            match envelope.event {
                Event::ActionSpace
                | Event::Volumes { .. }
                | Event::JournalPage(_)
                | Event::ChangeJournals(_)
                | Event::Programs(_)
                | Event::Shrink { .. }
                | Event::JournalEnlarged(_)
                | Event::Ignored { .. }
                | Event::SettingsSaved(_)
                | Event::Stopped => {
                    envelope.session = self.view.session;
                }
                _ if envelope.session != self.view.session => continue,
                _ => {}
            }
            // A newer viewport gets a page for any tree that could send this one.
            if let Event::Page {
                request,
                query_revision,
                ..
            } = &envelope.event
                && (*query_revision != self.query_revision || *request != self.request)
            {
                continue;
            }
            if let Event::Search { revision, .. } = &envelope.event
                && *revision != self.query_revision
            {
                continue;
            }
            match &envelope.event {
                Event::ReviewPage(page) if !self.shared.review_is_pending(page.id) => {
                    continue;
                }
                Event::ReviewStarted { id }
                | Event::ReviewProgress { id, .. }
                | Event::ReviewFinished { id, .. }
                    if self
                        .review
                        .as_ref()
                        .is_none_or(|(current, _)| current != id) =>
                {
                    continue;
                }
                Event::Suggestions { id, .. }
                    if self.suggest.as_ref().is_none_or(|(open, _)| open != id) =>
                {
                    continue;
                }
                Event::Duplicates { id, state }
                    if self.find.as_ref().is_none_or(|(open, progress)| {
                        // A step told before the search was stopped.
                        open != id
                            || progress.is_cancelled() && matches!(state, Duplicates::Seeking(_))
                    }) =>
                {
                    continue;
                }
                Event::Preview { of, .. }
                    if self.find.as_ref().is_none_or(|(open, _)| *open != of.found) =>
                {
                    continue;
                }
                Event::Shrink { id, .. }
                    if (self.view.shrinking.as_ref()).is_none_or(|open| open.id != *id) =>
                {
                    continue;
                }
                Event::ResultPage(page)
                    if self
                        .view
                        .result
                        .as_ref()
                        .is_none_or(|result| result.id != page.id) =>
                {
                    continue;
                }
                _ => {}
            }
            if let Event::ReviewFinished {
                result, refreshing, ..
            } = &mut envelope.event
                && self.shared.review.load(Ordering::Acquire) == 0
            {
                *result = Ok(None);
                *refreshing = false;
            }
            if let Event::RowPath { row, .. } = &envelope.event
                && (self.view.previous
                    || self.view.phase == Phase::Refreshing
                    || self
                        .view
                        .scan
                        .is_none_or(|scan| scan.generation != row.generation))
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
        self.withdraw_shrink();
        self.clear_found();
        self.review = None;
        self.progress = Some(progress);
        self.request = 0;
        self.viewport = None;
        self.view.session = session;
        self.view.progress = None;
        if self.view.selection.count > 0 {
            self.suspend_selection();
        }
        self.clear_notices();
        self.view.error = None;
        self.view.no_scan_to_show = false;
    }

    fn clear_scan(&mut self) {
        self.view.scan = None;
        self.view.map = None;
        self.clear_found();
        self.view.selection = SelectionSummary::default();
        self.clear_page();
        self.clear_notices();
    }

    fn suspend_selection(&mut self) {
        self.view.selection = SelectionSummary::default();
        if let Some(page) = &mut self.view.page {
            page.suspend_checks();
        }
        if let Some(map) = &mut self.view.map {
            Arc::make_mut(map).suspend_checks();
        }
    }

    fn clear_page(&mut self) {
        self.view.page = None;
        self.view.current = None;
        self.view.search = None;
        self.view.previous = false;
    }

    fn clear_notices(&mut self) {
        self.view.fallback = None;
        self.view.warning = None;
    }

    fn apply_retained_scan(&mut self, retained: RetainedScan) {
        if let Some(scan) = &mut self.view.scan {
            scan.saved_at = retained.saved_at;
        }
        self.view.warning = retained.warning;
        self.view.fallback = retained.fallback;
    }

    fn apply(&mut self, event: &Event) {
        match event {
            Event::ActionSpace
            | Event::RowPath { .. }
            | Event::Preview { .. }
            | Event::Covered(_) => {}
            Event::Ignored { path, .. } => {
                let path = path.as_ref().filter(|path| {
                    let ignored = self.view.settings.ignored();
                    ignored.len() < MOST_IGNORED || ignored.contains(path)
                });
                match path {
                    Some(path) => self.change_setting(SettingChange::Ignore(path.clone())),
                    None => self.view.settings_notice = Some(SettingsNotice::NotIgnored),
                }
            }
            Event::SettingsSaved(saved) => {
                self.view.settings_notice = (!saved).then_some(SettingsNotice::NotSaved);
            }
            Event::Volumes { listing, elevated } => {
                self.view.volumes = listing.clone();
                self.view.elevated = *elevated;
            }
            Event::Phase(phase) => {
                self.view.phase = *phase;
                if *phase == Phase::Choose {
                    self.view.target = None;
                    self.view.progress = None;
                    self.clear_scan();
                }
            }
            Event::Progress(progress) => self.view.progress = Some(*progress),
            Event::Fallback(problem) => self.view.fallback = Some(*problem),
            Event::Ready(scan) => {
                self.view.result_refreshing = false;
                self.view.previous = self
                    .view
                    .page
                    .as_ref()
                    .is_some_and(|page| page.generation != scan.generation);
                self.view.scan = Some(*scan);
                self.view.phase = Phase::Ready;
                self.view.progress = None;
            }
            Event::Page {
                page,
                current,
                selection,
                search,
                ..
            } => {
                self.view.page = Some(page.clone());
                self.view.current = *current;
                self.view.selection = *selection;
                self.view.search = *search;
                self.view.previous = matches!(self.view.phase, Phase::Refreshing | Phase::Error)
                    && self
                        .view
                        .scan
                        .is_some_and(|scan| scan.generation == page.generation);
            }
            Event::Search { state, current, .. } => {
                self.view.search = Some(*state);
                self.view.current = *current;
            }
            Event::ReviewPage(page) => self.view.review = Some(page.clone()),
            Event::ReviewStarted { .. } => {
                self.view.review = None;
                self.suspend_selection();
            }
            Event::ReviewProgress { .. } => {}
            Event::ReviewFinished {
                result, refreshing, ..
            } => {
                self.shared.review.store(0, Ordering::Release);
                self.review = None;
                self.view.review = None;
                // A permanent action that was left or failed to start changes no result.
                if let Ok(Some(page)) = result {
                    self.view.result = Some(page.clone());
                }
                if *refreshing {
                    self.clear_found();
                    self.progress = self.shared.refresh_progress.lock().unwrap().take();
                    self.view.result_refreshing = true;
                    self.view.phase = Phase::Refreshing;
                    self.view.previous = self.view.page.is_some();
                    self.view.progress = None;
                    self.view.error = None;
                    self.clear_notices();
                }
            }
            Event::ResultPage(page) => self.view.result = Some(page.clone()),
            Event::Map(page) => self.view.map = Some(Arc::clone(page)),
            Event::JournalPage(_) | Event::JournalEnlarged(_) => {}
            Event::ChangeJournals(journals) => self.view.journals = Some(journals.clone()),
            Event::Suggestions { state, .. } => self.view.suggestions = state.clone(),
            Event::Programs(told) => {
                self.view.programs.follow(told);
                if !self.view.programs.is_reading() {
                    self.tell_programs();
                }
            }
            Event::Duplicates { state, .. } => self.view.duplicates = state.clone(),
            Event::Shrink { stage, .. } => {
                if let Some(shrinking) = &mut self.view.shrinking {
                    let was_stopping =
                        matches!(shrinking.stage, Stage::Working { stopping: true, .. });
                    shrinking.stage = stage.clone();
                    if let Stage::Working { stopping, .. } = &mut shrinking.stage {
                        *stopping = was_stopping;
                    }
                }
            }
            Event::SaveFinished { saved_at, warning } => {
                self.view.phase = Phase::Ready;
                if let Some(scan) = &mut self.view.scan {
                    scan.saved_at = *saved_at;
                }
                self.view.warning = *warning;
            }
            Event::Failed { problem, previous } => {
                self.view.no_scan_to_show = self.view.phase == Phase::Refreshing
                    && previous.is_none()
                    && *problem != Problem::RescanRequired;
                if let Some(scan) = previous {
                    self.apply_retained_scan(*scan);
                }
                self.fail(*problem, previous.is_some());
            }
            Event::RefreshCancelled { scan, error } => {
                self.view.result_refreshing = false;
                self.apply_retained_scan(*scan);
                if let Some(problem) = error {
                    self.fail(*problem, true);
                } else {
                    self.view.phase = Phase::Ready;
                    self.view.previous = false;
                    self.view.progress = None;
                }
            }
            Event::Stopped => {
                self.cancel();
                if let Some(shrinking) = self.view.shrinking.take_if(|it| it.is_working()) {
                    // Nobody is left to tell how it ended.
                    self.view.shrinking = Some(Shrinking {
                        stage: Stage::Ended(Err(ShrinkError::Broken)),
                        ..shrinking
                    });
                }
                self.withdraw_shrink();
                self.clear_found();
                self.review = None;
                self.clear_notices();
                self.view.no_scan_to_show = false;
                if self.view.search.is_some() {
                    self.clear_page();
                }
                self.fail(Problem::WorkerStopped, self.view.page.is_some());
            }
        }
    }

    fn fail(&mut self, problem: Problem, previous: bool) {
        self.view.result_refreshing = false;
        if previous {
            self.suspend_selection();
        } else {
            self.clear_scan();
        }
        self.view.phase = Phase::Error;
        self.view.previous = previous && self.view.page.is_some();
        self.view.progress = None;
        self.view.error = Some(problem);
    }
}

impl Drop for WindowApp {
    fn drop(&mut self) {
        self.cancel();
        if let Some(progress) = &self.shrink {
            progress.cancel();
        }
        self.shared.closed.store(true, Ordering::Release);
        self.worker.unpark();
    }
}

pub(crate) struct Action {
    pub session: u64,
    pub command: Command,
    pub progress: Option<Arc<Progress>>,
    pub request: u64,
    pub query_revision: u64,
    pub viewport: Option<ViewportRequest>,
    pub review_id: Option<ReviewId>,
    pub suggest_id: Option<SuggestId>,
    pub duplicates_id: Option<DuplicatesId>,
    pub shrink_id: Option<ShrinkId>,
    pub settings: Arc<Settings>,
}

#[derive(Default)]
pub(crate) struct Shared {
    pub closed: AtomicBool,
    pub session: AtomicU64,
    pub choice: AtomicU64,
    // Zero when idle, the serial while pending, and REVIEW_TAKEN until the window handles the result.
    review: AtomicU64,
    pub result_viewport: Mutex<Option<(ReviewId, Viewport)>>,
    pub refresh_progress: Mutex<Option<Arc<Progress>>>,
    pending: AtomicUsize,
    pub viewport: Mutex<Option<ViewportRequest>>,
    /// Newer than what the worker knows.
    pub programs: Mutex<Option<Known>>,
}

impl Shared {
    pub fn action_taken(&self) -> bool {
        self.pending.fetch_sub(1, Ordering::AcqRel) == ACTION_CAPACITY
    }

    pub fn review_is_pending(&self, id: ReviewId) -> bool {
        self.review.load(Ordering::Acquire) == id.serial
    }

    pub fn take_review(&self, id: ReviewId) -> bool {
        self.review
            .compare_exchange(id.serial, REVIEW_TAKEN, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ViewportRequest {
    pub session: u64,
    pub request: u64,
    pub query_revision: u64,
    pub viewport: Viewport,
}

#[cfg(test)]
mod tests;
