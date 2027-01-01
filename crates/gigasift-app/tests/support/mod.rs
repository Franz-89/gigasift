mod removal_fixture;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use gigasift_actions::{
    Action, Ending, Guard, History, InPlaceItem, InPlaceOutcome, InPlacePlan, InPlaceStop,
    Irrevocable, Logged, NoBin, Place as Protected, ROOM_TO_LEAVE, Request, Resized, Ticket, Way,
};
use gigasift_app::duplicates::{CopyFile, Finder, Picture, Previewer, SearchNotes, Sought};
use gigasift_app::host::{
    Host, HostError, LocalDateTime, OpenedScan, SaveHistory, ScanSignals, ScanTarget, VolumeListing,
};
use gigasift_app::programs::{
    ListedProgram, Program, ProgramId, Programs, Space, UninstallError, Waited,
};
use gigasift_app::removal::{
    FinalItem, FollowUp, FollowUpDetails, RemovalConsent, RemovalEngine, RemovalError, RemovalMode,
    RemovalResult, ReviewDetails, ReviewRow, has_all_names, prepare, zip_space_warnings,
};
use gigasift_app::settings::{Limits, NoStore, SettingsStore};
use gigasift_app::shrink::{ShrinkError, Shrinker};
use gigasift_app::suggest::{Suggester, SuggestionFacts};
use gigasift_app::text::Locale;
use gigasift_app::{
    Command, Envelope, Event, Page, Row, Submit, ViewState, WindowApp, start_worker,
};
use gigasift_core::change::Change;
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::{Method, Progress, ScanOutcome};
use gigasift_core::snapshot::SnapshotMeta;
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};
use gigasift_dupes::{Group, KeepReason, Kind, Report};
use gigasift_rules::{
    Action as Proposed, Answer, Evidence, Facts, Level, Outcome, Place, PlaceKind, Question,
    RuleId, Suggestion,
};
use removal_fixture::TestEngine;

pub enum Call {
    Open(
        ScanTarget,
        ScanSignals,
        Sender<Result<OpenedScan, HostError>>,
    ),
    Refresh(ScanSignals, Sender<Refresh>),
    Save(Sender<Result<(), HostError>>),
    Estimating(Arc<Progress>, Sender<()>),
    Executed(RemovalMode),
    ExecutedResult(Arc<Progress>, Sender<Result<RemovalResult, RemovalError>>),
    /// What was confirmed, with where to send the report after it.
    FollowedUp(FollowUp, Sender<Result<RemovalResult, RemovalError>>),
    ResultClosed,
    /// Whether what the rules ask about is in use, asked by a search with this stop.
    InUse(Arc<Progress>, Sender<InUse>),
    /// A search for duplicates in this folder, which goes on once it is told to.
    Finding(Option<NodeId>, Sender<Find>),
    Previewing(CopyFile, Sender<Option<Picture>>),
    /// The groups that came with what is to go.
    KeptCopies(Vec<Group>),
    Listing(Sender<Result<Vec<Program>, HostError>>),
    /// An uninstaller was started, and is waited for.
    Waiting(Sender<Waited>),
    WaitStopped,
    /// How small one of the chosen folders can get is asked for.
    Expecting(Sender<u64>),
    /// So many files are being compressed or brought back.
    Shrinking(Way, usize, Sender<Shrinking>),
    Dropped,
}

pub enum Shrinking {
    /// Goes on by this much of this whole.
    Step(u64, u64),
    Done,
    Panic,
}

pub enum Find {
    Done,
    Panic,
}

pub enum InUse {
    No,
    Unknown,
    Panic,
}

/// The drive of a cloud service.
pub const CLOUD: u64 = 77;

/// Suggestions that the real rules make only of large or special items, told by the name.
fn invented(tree: &Tree) -> impl Iterator<Item = Suggestion> + '_ {
    tree.children(tree.root()).filter_map(|node| {
        let (rule, level, action, after) = match tree.name(node) {
            b"still" => (RuleId::StillFolders, Level::Review, Proposed::Zip, vec![]),
            b"project" => {
                let after = tree.children(node).collect();
                (RuleId::StillFolders, Level::Review, Proposed::Zip, after)
            }
            b"old" => (
                RuleId::OldDownloads,
                Level::Review,
                Proposed::Delete,
                vec![],
            ),
            b"system" => (
                RuleId::VirtualMemory,
                Level::Info,
                Proposed::Explain,
                vec![],
            ),
            _ => return None,
        };
        Some(Suggestion {
            rule,
            level,
            action,
            nodes: vec![node],
            bytes: tree.totals(node).allocated,
            after,
            evidence: Evidence {
                app: None,
                days_still: None,
                use_unchecked: false,
            },
            synced: false,
        })
    })
}

struct FakeSuggester(Sender<Call>);

impl Suggester for FakeSuggester {
    fn facts(
        &self,
        scan: &OpenedScan,
        limits: Limits,
        stop: Arc<Progress>,
    ) -> Result<Box<dyn SuggestionFacts>, HostError> {
        Ok(Box::new(FakeFacts {
            calls: self.0.clone(),
            limits,
            stop,
            cloud: scan.target == target(CLOUD),
        }))
    }
}

struct FakeShrinker(Sender<Call>);

impl Shrinker for FakeShrinker {
    fn places(&self, _: &OpenedScan) -> Result<Vec<Protected>, ShrinkError> {
        Ok(Vec::new())
    }

    fn free_space(&self) -> Option<u64> {
        Some(ROOM_TO_LEAVE + 4096)
    }

    fn expected(&self, _: &InPlacePlan<'_>, _: &InPlaceItem, stop: &Progress) -> Option<u64> {
        let (send, receive) = mpsc::channel();
        self.0.send(Call::Expecting(send)).unwrap();
        loop {
            match receive.recv_timeout(Duration::from_millis(5)) {
                Ok(bytes) => return Some(bytes),
                Err(RecvTimeoutError::Disconnected) => panic!("asked for by the test"),
                Err(RecvTimeoutError::Timeout) if stop.is_cancelled() => return None,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn carry_out(
        &self,
        _: &OpenedScan,
        plan: &InPlacePlan<'_>,
        progress: &Progress,
    ) -> Result<InPlaceOutcome, ShrinkError> {
        let (send, receive) = mpsc::channel();
        let files = plan.items().iter().map(|item| item.files.len()).sum();
        let call = Call::Shrinking(plan.way(), files, send);
        self.0.send(call).unwrap();
        loop {
            let stopped = match receive.recv_timeout(Duration::from_millis(5)) {
                Ok(Shrinking::Step(done, total)) => {
                    progress.set_bytes_total(total);
                    progress.add_bytes(done);
                    continue;
                }
                Ok(Shrinking::Done) => None,
                Ok(Shrinking::Panic) | Err(RecvTimeoutError::Disconnected) => {
                    panic!("asked for by the test")
                }
                Err(RecvTimeoutError::Timeout) if progress.is_cancelled() => {
                    Some(InPlaceStop::Cancelled)
                }
                Err(RecvTimeoutError::Timeout) => continue,
            };
            let results = plan.items().iter().map(|item| Resized {
                before: item.allocated,
                after: item.allocated / 2,
                files: item.files.len() as u64,
                ..Resized::default()
            });
            return Ok(InPlaceOutcome {
                results: results.collect(),
                stopped,
            });
        }
    }
}

struct FakePreviewer(Sender<Call>);

impl Previewer for FakePreviewer {
    fn preview(&self, file: &CopyFile, _: u32, _: u32) -> Option<Picture> {
        let (send, answer) = mpsc::channel();
        self.0.send(Call::Previewing(file.clone(), send)).unwrap();
        answer.recv().expect("the preview failed")
    }
}

struct FakePrograms(Sender<Call>);

impl Programs for FakePrograms {
    fn list(&mut self, _: &Progress) -> Result<Vec<Program>, HostError> {
        let (send, receive) = mpsc::channel();
        self.0.send(Call::Listing(send)).unwrap();
        receive.recv().expect("a fault asked for by the test")
    }

    fn measure(&mut self, programs: &[Program], _: &Progress) -> Option<Vec<Space>> {
        let space = |program: &Program| match program.declared {
            Some(bytes) if bytes > 1 << 20 => Space::Measured(bytes),
            _ => Space::Measured(7),
        };
        Some(programs.iter().map(space).collect())
    }

    fn start(&mut self, _: &ProgramId) -> Result<(), UninstallError> {
        Ok(())
    }

    fn wait(&mut self, _: &ProgramId, stop: &Progress) -> Waited {
        let (send, receive) = mpsc::channel();
        self.0.send(Call::Waiting(send)).unwrap();
        loop {
            match receive.recv_timeout(Duration::from_millis(5)) {
                Ok(waited) => return waited,
                Err(RecvTimeoutError::Disconnected) => panic!("asked for by the test"),
                Err(RecvTimeoutError::Timeout) if stop.is_cancelled() => {
                    let _ = self.0.send(Call::WaitStopped);
                    return Waited::StillThere;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn local_date(&self, _: i64) -> Option<LocalDateTime> {
        None
    }

    fn log_start(&mut self, _: &ListedProgram) -> Result<Ticket, String> {
        Ok(Ticket(1))
    }

    fn log_end(&mut self, _: Ticket, _: &Ending) -> Result<(), String> {
        Ok(())
    }

    fn left_behind(&mut self, _: &Program, _: &[Program]) -> Option<Vec<String>> {
        Some(vec!["left".into()])
    }
}

/// Takes files of one length for copies, and the first of them for the one to stay.
struct FakeFinder(Sender<Call>);

impl Finder for FakeFinder {
    fn find(
        &self,
        scan: &OpenedScan,
        within: Option<NodeId>,
        limits: &Limits,
        progress: &Progress,
    ) -> Result<Sought, HostError> {
        progress.set_bytes_total(8);
        progress.add_bytes(2);
        progress.add_items(1);
        let (send, receive) = mpsc::channel();
        self.0.send(Call::Finding(within, send)).unwrap();
        match receive.recv_timeout(Duration::from_secs(15)).unwrap() {
            Find::Panic => panic!("asked for by the test"),
            Find::Done if progress.is_cancelled() => {
                return Ok(Sought {
                    kept: true,
                    ..Sought::default()
                });
            }
            Find::Done => {}
        }
        let tree = &scan.outcome.as_ref().unwrap().tree;
        let mut groups: BTreeMap<u64, Vec<NodeId>> = BTreeMap::new();
        let mut left = vec![within.unwrap_or(tree.root())];
        while let Some(node) = left.pop() {
            if limits.ignored.contains(&node) {
                continue;
            }
            if tree.flags(node).contains(Flags::DIRECTORY) {
                left.extend(tree.children(node));
            } else {
                let length = tree.totals(node).logical;
                groups.entry(length).or_default().push(node);
            }
        }
        let groups: Vec<Group> = groups
            .into_iter()
            .filter(|&(length, ref members)| length >= limits.duplicate_bytes && members.len() > 1)
            .map(|(length, mut members)| {
                members.sort_unstable_by_key(|node| node.0);
                Group {
                    tree: tree.number(),
                    kind: Kind::Files,
                    seen: vec![0; members.len()],
                    keep: members[0],
                    reason: KeepReason::Oldest,
                    recoverable: length * (members.len() as u64 - 1),
                    members,
                    digest: [0; 32],
                }
            })
            .collect();
        Ok(Sought {
            report: Some(Report {
                recoverable: groups.iter().map(|group| group.recoverable).sum(),
                groups,
                unread: Vec::new(),
                fingerprints: Vec::new(),
            }),
            kept: true,
            notes: SearchNotes::default(),
        })
    }
}

struct FakeFacts {
    calls: Sender<Call>,
    limits: Limits,
    stop: Arc<Progress>,
    cloud: bool,
}

impl SuggestionFacts for FakeFacts {
    fn cloud_drive(&self) -> bool {
        self.cloud
    }

    fn whole_volume(&self) -> bool {
        true
    }

    fn suggest(&self, tree: &Tree, answers: &[Answer]) -> Outcome {
        let places: Vec<_> = tree
            .children(tree.root())
            .filter(|&node| tree.name(node) == b"Temp")
            .map(|node| Place {
                node,
                kind: PlaceKind::Temp,
            })
            .collect();
        let mut outcome = gigasift_rules::suggest(
            tree,
            &Facts {
                now: SCANNED_AT + 400 * 86_400,
                thresholds: self.limits.rules,
                cloud_drive: self.cloud,
                places: &places,
                running: Some(&[]),
                ignored: &self.limits.ignored,
                kept: &[],
                answers,
                unreadable: &[],
                whole_volume: true,
            },
        );
        outcome.suggestions.extend(invented(tree));
        outcome
    }

    fn answers_in_use(&self, _: &Tree, nodes: &[NodeId], _: Instant) -> Vec<Answer> {
        let (send, receive) = mpsc::channel();
        let call = Call::InUse(Arc::clone(&self.stop), send);
        self.calls.send(call).unwrap();
        let answer = receive.recv_timeout(Duration::from_secs(15)).unwrap();
        nodes
            .iter()
            .map(|&node| match answer {
                InUse::No => Answer::InUse(node, false),
                InUse::Unknown => Answer::InUseUnknown(node),
                InUse::Panic => panic!("asked for by the test"),
            })
            .collect()
    }

    fn answer(&self, _: &Tree, _: &Question, _: Option<Instant>, _: &Progress) -> Option<Answer> {
        None
    }
}

pub enum Refresh {
    Keep,
    Replace(Tree),
    Apply {
        changes: Vec<Change>,
        reused: NodeId,
    },
    Cancel(bool),
    Fail,
    LoseTree(Result<(), HostError>),
}

struct FakeHost {
    calls: Sender<Call>,
    formatted: Arc<AtomicUsize>,
    on_path: Box<dyn Fn() + Send>,
    review_all: bool,
    block_estimate: bool,
    result_fixture: bool,
    settings: Option<Box<dyn SettingsStore>>,
}

impl Drop for FakeHost {
    fn drop(&mut self) {
        let _ = self.calls.send(Call::Dropped);
    }
}

impl Host for FakeHost {
    fn volumes(&mut self) -> VolumeListing {
        VolumeListing::default()
    }

    fn suggester(&self) -> Box<dyn Suggester> {
        Box::new(FakeSuggester(self.calls.clone()))
    }

    fn previewer(&self) -> Box<dyn Previewer> {
        Box::new(FakePreviewer(self.calls.clone()))
    }

    /// Not in the cloud, as on a disk that is not NTFS.
    fn shrinker(&self, scan: &OpenedScan) -> Option<Box<dyn Shrinker>> {
        let can = scan.target != target(CLOUD);
        can.then(|| Box::new(FakeShrinker(self.calls.clone())) as _)
    }

    fn programs(&self) -> Box<dyn Programs> {
        Box::new(FakePrograms(self.calls.clone()))
    }

    fn finder(&self) -> Box<dyn Finder> {
        Box::new(FakeFinder(self.calls.clone()))
    }

    fn action_history(&self) -> Result<History, HostError> {
        if !self.result_fixture {
            return Err(HostError::ReadFailed("fixture".into()));
        }
        let entry = |name: &[u8], action, ending| Logged {
            started: 1_589_448_600,
            ended: None,
            path: vec![b"root".to_vec(), name.to_vec()],
            action,
            size: 8192,
            ending,
        };
        Ok(History {
            operations: vec![
                entry(
                    b"older",
                    Action::Recycle,
                    Some(Ending::SetAside(NoBin::Full)),
                ),
                entry("a\u{202e}b".as_bytes(), Action::DeleteForGood, None),
            ],
            damaged: 1,
        })
    }

    fn is_elevated(&self) -> bool {
        true
    }

    fn settings_store(&mut self) -> Box<dyn SettingsStore> {
        self.settings.take().expect("asked for once")
    }

    fn open_scan(
        &mut self,
        target: &ScanTarget,
        signals: ScanSignals,
    ) -> Result<OpenedScan, HostError> {
        let (send, receive) = mpsc::channel();
        self.calls
            .send(Call::Open(target.clone(), signals, send))
            .unwrap();
        receive.recv().unwrap()
    }

    fn refresh_scan(
        &mut self,
        _: &ScanTarget,
        scan: &mut OpenedScan,
        signals: ScanSignals,
    ) -> Result<(), HostError> {
        let (send, receive) = mpsc::channel();
        self.calls.send(Call::Refresh(signals, send)).unwrap();
        match receive.recv().unwrap() {
            Refresh::Keep => Ok(()),
            Refresh::Replace(tree) => {
                scan.outcome = opened(scan.target.clone(), tree, false).outcome;
                Ok(())
            }
            Refresh::Apply { changes, reused } => {
                let tree = &mut scan.outcome.as_mut().unwrap().tree;
                assert_eq!(tree.name(reused), b"gone");
                tree.apply(&changes);
                assert_eq!(tree.name(reused), b"new");
                Ok(())
            }
            Refresh::Cancel(lose_tree) => {
                if lose_tree {
                    scan.outcome = None;
                    scan.save_due = false;
                }
                Err(HostError::Cancelled)
            }
            Refresh::Fail => Err(HostError::ReadFailed("test error".into())),
            Refresh::LoseTree(result) => {
                scan.outcome = None;
                scan.save_due = false;
                result
            }
        }
    }

    fn save_scan(&mut self, scan: &mut OpenedScan) -> Result<(), HostError> {
        let (send, receive) = mpsc::channel();
        self.calls.send(Call::Save(send)).unwrap();
        receive.recv().unwrap()?;
        scan.save_due = false;
        scan.save_history.saved_at = Some(42);
        Ok(())
    }

    fn remove(
        &mut self,
        scan: &mut OpenedScan,
        requests: &[Request],
        kept_copies: &[Group],
        mode: RemovalMode,
        progress: Arc<Progress>,
        review: &mut dyn FnMut(&ReviewDetails<'_, '_>) -> Option<RemovalConsent>,
    ) -> Result<Option<RemovalResult>, RemovalError> {
        if !kept_copies.is_empty() {
            let kept = Call::KeptCopies(kept_copies.to_vec());
            self.calls.send(kept).unwrap();
        }
        let outcome = scan.outcome.as_ref().unwrap();
        let tree = &outcome.tree;
        let all;
        let requests = if self.review_all {
            all = tree
                .children(tree.root())
                .map(|node| Request {
                    node,
                    choice: requests[0].choice,
                })
                .collect::<Vec<_>>();
            &all
        } else {
            requests
        };
        let guard = Guard::new(tree, &[]).unwrap();
        let engine = TestEngine {
            free: Cell::new(537_971_915),
            ..TestEngine::default()
        };
        let mut zip_refusals = Vec::new();
        let prepared = prepare(
            &engine,
            &guard,
            requests,
            mode,
            &progress,
            |engine, folder, estimate_progress| {
                if self.block_estimate {
                    let (release, resume) = mpsc::channel();
                    self.calls
                        .send(Call::Estimating(Arc::clone(&progress), release))
                        .unwrap();
                    resume.recv_timeout(Duration::from_secs(15)).unwrap();
                }
                engine.estimate(folder, estimate_progress)
            },
            |node, reason| zip_refusals.push((node, reason)),
        )
        .map_err(|_| RemovalError::Cancelled)?;
        let warnings = zip_space_warnings(&engine, [&prepared]);
        if review(&ReviewDetails {
            prepared: &prepared,
            unopenable: &[],
            last_copies: &[],
            zip_refusals: &zip_refusals,
            all_names: has_all_names(outcome),
            zip_space_warnings: &warnings,
        })
        .is_some()
        {
            if self.result_fixture {
                let (send, receive) = mpsc::channel();
                self.calls
                    .send(Call::ExecutedResult(progress, send))
                    .unwrap();
                return receive
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .map(Some);
            }
            self.calls.send(Call::Executed(mode)).unwrap();
            return Ok(Some(RemovalResult {
                executed: true,
                ..RemovalResult::default()
            }));
        }
        Ok(None)
    }

    fn follow_up(
        &mut self,
        _: &OpenedScan,
        follow_up: FollowUp,
        report: &mut RemovalResult,
        _: Arc<Progress>,
        review: &mut dyn FnMut(&FollowUpDetails) -> Option<Irrevocable>,
    ) -> Result<bool, RemovalError> {
        let item = ReviewRow::Final(FinalItem {
            follow_up,
            path: vec![b"root".to_vec(), b"binned".to_vec()],
            space: 8192,
            is_directory: false,
            zipped: false,
            warnings: Vec::new(),
            refused_by_bin: None,
        });
        let details = FollowUpDetails {
            follow_up,
            rows: vec![item],
            actions: 1,
            space: 8192,
            all_names: true,
        };
        if review(&details).is_none() {
            return Ok(false);
        }
        assert!(review(&details).is_none(), "a consent is spent once");
        let (send, receive) = mpsc::channel();
        self.calls.send(Call::FollowedUp(follow_up, send)).unwrap();
        *report = receive.recv_timeout(Duration::from_secs(5)).unwrap()?;
        Ok(true)
    }

    fn close_removal_result(&mut self) {
        if self.result_fixture {
            self.calls.send(Call::ResultClosed).unwrap();
        }
    }

    fn display_path(&self, parts: &[Vec<u8>]) -> String {
        (self.on_path)();
        parts
            .iter()
            .map(|part| gigasift_app::display::display_name(part))
            .collect::<Vec<_>>()
            .join("/")
    }

    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime> {
        if unix_seconds != SCANNED_AT {
            self.formatted.fetch_add(1, Ordering::Relaxed);
        }
        None
    }
}

pub struct Harness {
    pub app: WindowApp,
    pub calls: Receiver<Call>,
    wakes: Receiver<()>,
    seen: usize,
    woken: Arc<AtomicUsize>,
    pub formatted: Arc<AtomicUsize>,
}

impl Harness {
    pub fn new() -> Self {
        Self::with_hooks(|| {}, |_| {})
    }

    pub fn with_hooks(
        path: impl Fn() + Send + 'static,
        on_wake: impl Fn(&AtomicUsize) + Send + 'static,
    ) -> Self {
        Self::with_review_fixture(path, on_wake, false, false, false)
    }

    pub fn with_result() -> Self {
        Self::with_review_fixture(|| {}, |_| {}, false, false, true)
    }

    pub fn with_wide_review() -> Self {
        Self::with_review_fixture(|| {}, |_| {}, true, false, false)
    }

    pub fn with_blocked_estimate(on_wake: impl Fn(&AtomicUsize) + Send + 'static) -> Self {
        Self::with_review_fixture(|| {}, on_wake, false, true, false)
    }

    pub fn with_settings(store: Box<dyn SettingsStore>) -> Self {
        Self::with_store(|| {}, |_| {}, false, false, false, store)
    }

    fn with_review_fixture(
        path: impl Fn() + Send + 'static,
        on_wake: impl Fn(&AtomicUsize) + Send + 'static,
        review_all: bool,
        block_estimate: bool,
        result_fixture: bool,
    ) -> Self {
        Self::with_store(
            path,
            on_wake,
            review_all,
            block_estimate,
            result_fixture,
            Box::new(NoStore),
        )
    }

    fn with_store(
        path: impl Fn() + Send + 'static,
        on_wake: impl Fn(&AtomicUsize) + Send + 'static,
        review_all: bool,
        block_estimate: bool,
        result_fixture: bool,
        settings: Box<dyn SettingsStore>,
    ) -> Self {
        let (calls, receive) = mpsc::channel();
        let (wake, wakes) = mpsc::channel();
        let formatted = Arc::new(AtomicUsize::new(0));
        let wake_formatted = Arc::clone(&formatted);
        let woken = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&woken);
        let app = start_worker(
            Box::new(FakeHost {
                calls,
                formatted: Arc::clone(&formatted),
                on_path: Box::new(path),
                review_all,
                block_estimate,
                result_fixture,
                settings: Some(settings),
            }),
            Locale::En,
            Box::new(move || {
                let _ = wake.send(());
                on_wake(&wake_formatted);
                count.fetch_add(1, Ordering::Release);
            }),
        )
        .unwrap();
        Self {
            app,
            calls: receive,
            wakes,
            seen: 0,
            woken,
            formatted,
        }
    }

    pub fn submit(&mut self, command: Command) {
        assert_eq!(self.app.submit(command), Submit::Accepted);
    }

    pub fn open(
        &mut self,
        choice: &ScanTarget,
    ) -> (ScanSignals, Sender<Result<OpenedScan, HostError>>) {
        self.submit(Command::Open(choice.clone()));
        self.open_call(choice)
    }

    pub fn open_call(
        &self,
        choice: &ScanTarget,
    ) -> (ScanSignals, Sender<Result<OpenedScan, HostError>>) {
        let Call::Open(actual, signals, release) = self.calls.recv().unwrap() else {
            panic!("expected an open");
        };
        assert_eq!(&actual, choice);
        (signals, release)
    }

    pub fn refresh(&mut self) -> (ScanSignals, Sender<Refresh>) {
        self.submit(Command::Refresh);
        let Call::Refresh(signals, release) = self.calls.recv().unwrap() else {
            panic!("expected a refresh");
        };
        (signals, release)
    }

    pub fn save(&self) -> Sender<Result<(), HostError>> {
        let Call::Save(release) = self.calls.recv().unwrap() else {
            panic!("expected a save");
        };
        release
    }

    pub fn event(&mut self) -> Envelope {
        loop {
            let mut remaining = usize::MAX;
            let event = self.app.try_event_in(&mut remaining);
            self.seen += usize::MAX - remaining;
            if let Some(event) = event {
                return event;
            }
            self.wakes.recv_timeout(Duration::from_secs(15)).unwrap();
        }
    }

    /// Waits until the wake hook has returned for every event read so far. An event can be read
    /// before its wake, so a hook armed without this could stop on the one before.
    pub fn settle(&self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while self.woken.load(Ordering::Acquire) < self.seen {
            assert!(Instant::now() < deadline, "a wake never returned");
            std::thread::yield_now();
        }
    }

    pub fn clear_wakes(&self) {
        while self.wakes.try_recv().is_ok() {}
    }

    pub fn wait_for_wake(&self) {
        self.wakes.recv().unwrap();
    }

    pub fn until(&mut self, test: impl Fn(&Event) -> bool) -> ViewState {
        while !test(&self.event().event) {}
        self.app.view()
    }

    pub fn ready(&mut self) -> ViewState {
        self.until(|event| matches!(event, Event::Ready(_)))
    }

    pub fn row(&self, name: &str) -> Row {
        self.app
            .view()
            .page
            .unwrap()
            .rows
            .into_iter()
            .find(|row| row.cells.name == name)
            .unwrap()
    }
}

pub fn target(id: u64) -> ScanTarget {
    ScanTarget::Volume {
        key: gigasift_app::host::VolumeKey::new(id),
    }
}

pub fn tree(entries: &[(u64, u64, &[u8], bool, u64)]) -> Tree {
    let mut builder = TreeBuilder::new(1, b"root");
    for &(file_id, parent_id, name, directory, allocated) in entries {
        builder.add(&Record {
            file_id,
            links: &[Link { parent_id, name }],
            flags: if directory {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
            logical: allocated,
            allocated,
            modified: 0,
        });
    }
    builder.finish()
}

pub fn pair() -> Tree {
    tree(&[(2, 1, b"a", false, 8192), (3, 1, b"z", false, 0)])
}

pub fn suspended(mut page: Option<Page>) -> Option<Page> {
    page.as_mut().unwrap().suspend_checks();
    page
}

const SCANNED_AT: i64 = 21;

pub fn opened(target: ScanTarget, tree: Tree, save_due: bool) -> OpenedScan {
    OpenedScan {
        target,
        outcome: Some(ScanOutcome {
            tree,
            meta: SnapshotMeta {
                volume_id: 1,
                taken_at: SCANNED_AT,
                cursor: vec![],
            },
            method: Method::Walk,
            unreadable: 1,
            unreadable_folders: vec![],
        }),
        full_scan_reason: None,
        used_bytes: Some(9999),
        save_due,
        save_history: SaveHistory::default(),
    }
}
