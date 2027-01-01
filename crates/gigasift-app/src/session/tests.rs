use super::*;
use crate::host::{HostError, LocalDateTime, OpenedScan, ScanSignals};
use crate::programs::NoPrograms;
use crate::settings::NoStore;
use gigasift_core::scan::Method;
use std::sync::Weak;
use std::time::Duration;

fn channels() -> (WindowApp, Receiver<Action>, Sender<Envelope>) {
    let (actions, inbox) = mpsc::channel();
    let (outbox, events) = mpsc::channel();
    let app = WindowApp {
        journal: None,
        suggest: None,
        find: None,
        view: ViewState::default(),
        sort: SortOrder::default(),
        shared: Arc::new(Shared::default()),
        actions,
        events,
        worker: std::thread::current(),
        progress: None,
        review: None,
        shrink: None,
        request: 0,
        query_revision: 0,
        viewport: None,
        saver: Saver::start(Box::new(NoStore), |_| {}).unwrap(),
        programs: Desk::start(Box::new(NoPrograms), Weak::new()).unwrap(),
    };
    (app, inbox, outbox)
}

#[test]
fn an_answer_for_the_pending_id_is_ignored_before_its_page_is_seen() {
    let (mut app, inbox, outbox) = channels();
    app.view.scan = Some(ScanInfo {
        generation: 1,
        method: Method::Walk,
        full_scan_reason: None,
        allocated: 0,
        used_bytes: None,
        files: 0,
        folders: 0,
        unreadable: 0,
        scanned_at: 0,
        local_scan_time: None,
        saved_at: None,
        can_shrink: false,
    });
    app.view.phase = Phase::Ready;
    assert_eq!(
        app.submit(Command::Review {
            generation: 1,
            mode: RemovalMode::Recycle,
            limit: 24,
            row_if_empty: None,
        }),
        Submit::Accepted
    );
    let id = inbox.try_recv().unwrap().review_id.unwrap();
    let answer = Command::AnswerReview { id, accept: true };
    let page = Event::ReviewPage(ReviewPage {
        id,
        kind: RemovalMode::Recycle.into(),
        first: 0,
        total: 0,
        actions: 0,
        rows: Vec::new(),
        summary: crate::removal::ReviewSummary {
            gross_space: 0,
            net_space: 0,
            shared_groups: 0,
            all_names: false,
            zip_space_warnings: Vec::new(),
        },
    });
    queue(&outbox, 0, page.clone());
    assert_eq!(app.submit(answer.clone()), Submit::Ignored);
    assert!(inbox.try_recv().is_err());
    assert!(matches!(
        app.try_event().unwrap().event,
        Event::ReviewPage(_)
    ));
    assert_eq!(app.submit(answer), Submit::Accepted);
    queue(&outbox, 0, page);
    app.cancel();
    assert!(app.try_event().is_none());
    assert!(app.view().review.is_none());
}

fn target() -> ScanTarget {
    ScanTarget::Folder {
        path: b"root".to_vec(),
    }
}

fn queue(outbox: &Sender<Envelope>, session: u64, event: Event) {
    outbox.send(Envelope { session, event }).unwrap();
}

fn page(request: u64) -> Event {
    Event::Page {
        request,
        query_revision: 0,
        page: Page {
            sort: SortOrder::default(),
            generation: 1,
            revision: 0,
            first: request,
            total: 0,
            rows: Vec::new(),
        },
        current: None,
        selection: SelectionSummary::default(),
        search: None,
    }
}

#[test]
fn queue_space_survives_a_new_choice() {
    let (mut app, _inbox, outbox) = channels();
    queue(&outbox, 0, Event::ActionSpace);
    assert_eq!(app.submit(Command::Open(target())), Submit::Accepted);
    assert_eq!(app.try_event().unwrap().event, Event::ActionSpace);
}

#[test]
fn a_disconnected_submit_leaves_the_view_untouched() {
    let (mut app, inbox, outbox) = channels();
    assert_eq!(app.submit(Command::Open(target())), Submit::Accepted);
    queue(&outbox, 1, page(0));
    queue(&outbox, 1, Event::Phase(Phase::Ready));
    while app.try_event().is_some() {}
    let before = app.view();
    drop(inbox);
    assert_eq!(app.submit(Command::Refresh), Submit::Closed);
    assert_eq!(app.view(), before);
    assert_eq!(app.submit(Command::Open(target())), Submit::Closed);
    assert_eq!(app.view(), before);
}

#[test]
fn a_late_page_cannot_replace_the_latest_viewport() {
    let (mut app, _inbox, outbox) = channels();
    assert_eq!(
        app.submit(Command::Viewport(Viewport { first: 1, limit: 1 })),
        Submit::Accepted
    );
    queue(&outbox, 0, page(1));
    assert_eq!(
        app.submit(Command::Viewport(Viewport { first: 2, limit: 1 })),
        Submit::Accepted
    );
    queue(&outbox, 0, page(2));
    assert_eq!(app.try_event().unwrap().event, page(2));
    assert_eq!(app.view().page.unwrap().first, 2);
    assert!(app.try_event().is_none());
}

#[test]
fn queued_pages_and_ready_events_cannot_cross_sessions() {
    let (mut app, _inbox, outbox) = channels();
    queue(&outbox, 0, page(0));
    let ready = Event::Ready(ScanInfo {
        generation: 1,
        method: Method::Walk,
        full_scan_reason: None,
        allocated: 0,
        used_bytes: None,
        files: 0,
        folders: 0,
        unreadable: 0,
        scanned_at: 0,
        local_scan_time: None,
        saved_at: None,
        can_shrink: false,
    });
    queue(&outbox, 0, ready.clone());
    assert_eq!(app.submit(Command::Open(target())), Submit::Accepted);
    let before = app.view();
    assert!(app.try_event().is_none());
    assert_eq!(app.view(), before);
    queue(&outbox, 1, page(0));
    queue(&outbox, 1, ready.clone());
    assert_eq!(app.try_event().unwrap().event, page(0));
    assert_eq!(app.try_event().unwrap().event, ready);
    assert_eq!(app.view().phase, Phase::Ready);
}

type OpenCall = (Arc<Progress>, Sender<Result<OpenedScan, HostError>>);

struct ScanGate(Sender<OpenCall>);

#[test]
fn a_queued_query_after_an_unsuccessful_open_does_not_survive_retry() {
    use gigasift_core::record::{Flags, Link, Record};
    use gigasift_core::scan::ScanOutcome;
    use gigasift_core::snapshot::SnapshotMeta;
    use gigasift_core::tree::TreeBuilder;

    for error in [HostError::AccessDenied, HostError::Cancelled] {
        let (calls, opened) = mpsc::channel();
        let (wake, wakes) = mpsc::channel();
        let mut app = start_worker(
            Box::new(ScanGate(calls)),
            Locale::En,
            Box::new(move || {
                let _ = wake.send(());
            }),
        )
        .unwrap();
        let until = |app: &mut WindowApp, test: fn(&Event) -> bool| loop {
            if let Some(event) = app.try_event() {
                if test(&event.event) {
                    break;
                }
            } else {
                wakes.recv().unwrap();
            }
        };
        assert_eq!(app.submit(Command::Open(target())), Submit::Accepted);
        let (_, release) = opened.recv().unwrap();
        release.send(Err(HostError::AccessDenied)).unwrap();
        until(&mut app, |event| matches!(event, Event::Failed { .. }));

        assert_eq!(app.submit(Command::Refresh), Submit::Accepted);
        let (_, release) = opened.recv().unwrap();
        // Send a queued action directly to exercise the worker's own guard.
        app.shared.pending.fetch_add(1, Ordering::AcqRel);
        assert!(
            app.actions
                .send(Action {
                    session: app.view.session,
                    command: Command::Search {
                        query: "hit".into()
                    },
                    progress: None,
                    request: 0,
                    query_revision: 0,
                    viewport: None,
                    review_id: None,
                    suggest_id: None,
                    duplicates_id: None,
                    shrink_id: None,
                    settings: Arc::default(),
                })
                .is_ok()
        );
        release.send(Err(error)).unwrap();
        until(&mut app, |event| matches!(event, Event::Failed { .. }));

        assert_eq!(app.submit(Command::Refresh), Submit::Accepted);
        let (_, release) = opened.recv().unwrap();
        let mut builder = TreeBuilder::new(1, b"root");
        builder.add(&Record {
            file_id: 2,
            links: &[Link {
                parent_id: 1,
                name: b"other",
            }],
            flags: Flags::default(),
            logical: 1,
            allocated: 1,
            modified: 0,
        });
        release
            .send(Ok(OpenedScan {
                target: target(),
                outcome: Some(ScanOutcome {
                    tree: builder.finish(),
                    meta: SnapshotMeta {
                        volume_id: 1,
                        taken_at: 0,
                        cursor: vec![],
                    },
                    method: Method::Walk,
                    unreadable: 0,
                    unreadable_folders: vec![],
                }),
                full_scan_reason: None,
                used_bytes: None,
                save_due: false,
                save_history: Default::default(),
            }))
            .unwrap();
        until(&mut app, |event| matches!(event, Event::Ready(_)));
        assert_eq!(app.view().page.unwrap().total, 1);
        assert_eq!(app.view().search, None);
    }
}

impl Host for ScanGate {
    fn open_scan(&mut self, _: &ScanTarget, signals: ScanSignals) -> Result<OpenedScan, HostError> {
        let (release, gate) = mpsc::channel();
        self.0.send((signals.progress, release)).unwrap();
        gate.recv().unwrap()
    }

    fn volumes(&mut self) -> VolumeListing {
        unreachable!()
    }

    fn is_elevated(&self) -> bool {
        unreachable!()
    }

    fn refresh_scan(
        &mut self,
        _: &ScanTarget,
        _: &mut OpenedScan,
        _: ScanSignals,
    ) -> Result<(), HostError> {
        unreachable!()
    }

    fn save_scan(&mut self, _: &mut OpenedScan) -> Result<(), HostError> {
        unreachable!()
    }

    fn display_path(&self, _: &[Vec<u8>]) -> String {
        unreachable!()
    }

    fn local_date(&self, _: i64) -> Option<LocalDateTime> {
        None
    }
}

#[test]
fn progress_reaches_the_window_and_old_progress_is_discarded() {
    let (calls, opened) = mpsc::channel();
    let (sampled, samples) = mpsc::channel();
    let (wake, wakes) = mpsc::channel();
    let millis = Arc::new(AtomicU64::new(0));
    let now = Arc::clone(&millis);
    let mut app = start_with_clock(
        Box::new(ScanGate(calls)),
        Locale::En,
        Box::new(move || {
            let _ = wake.send(());
        }),
        ProgressClock {
            now: Box::new(move || Duration::from_millis(now.load(Ordering::Relaxed))),
            wait: Box::new(move || {
                if sampled.send(std::thread::current()).is_ok() {
                    std::thread::park();
                }
            }),
        },
    )
    .unwrap();
    let tick = |at, observer: Thread| {
        millis.store(at, Ordering::Relaxed);
        observer.unpark();
        samples.recv().unwrap()
    };
    let expect_progress = |app: &mut WindowApp, session, items, bytes| {
        let progress = ScanProgress { items, bytes };
        wakes.try_recv().unwrap();
        assert_eq!(
            app.try_event(),
            Some(Envelope {
                session,
                event: Event::Progress(progress)
            })
        );
        assert_eq!(app.view().progress, Some(progress));
    };

    assert_eq!(app.submit(Command::Open(target())), Submit::Accepted);
    let (first, release_first) = opened.recv().unwrap();
    let observer = samples.recv().unwrap();
    first.add_items(5);
    first.add_bytes(10);
    let observer = tick(99, observer);
    assert!(app.try_event().is_none());
    let observer = tick(100, observer);
    expect_progress(&mut app, 1, 5, None);
    first.add_items(1);
    first.set_bytes_total(20);
    let observer = tick(199, observer);
    assert!(app.try_event().is_none());
    let observer = tick(200, observer);
    expect_progress(&mut app, 1, 6, Some((10, 20)));

    first.add_items(10);
    tick(300, observer);
    wakes.try_recv().unwrap();
    let next = ScanTarget::Folder {
        path: b"new".to_vec(),
    };
    assert_eq!(app.submit(Command::Open(next)), Submit::Accepted);
    release_first.send(Err(HostError::Cancelled)).unwrap();
    let (second, release_second) = opened.recv().unwrap();
    let observer = samples.recv().unwrap();
    assert!(app.try_event().is_none());
    assert_eq!(app.view().progress, None);
    second.add_items(1);
    let observer = tick(399, observer);
    assert!(app.try_event().is_none());
    tick(400, observer);
    expect_progress(&mut app, 2, 1, None);
    release_second.send(Err(HostError::Cancelled)).unwrap();
}

#[test]
fn a_path_from_an_earlier_generation_is_discarded_in_the_same_session() {
    let (mut app, _, outbox) = channels();
    app.view.scan = Some(ScanInfo {
        generation: 2,
        method: Method::Walk,
        full_scan_reason: None,
        allocated: 0,
        used_bytes: None,
        files: 0,
        folders: 0,
        unreadable: 0,
        scanned_at: 0,
        local_scan_time: None,
        saved_at: None,
        can_shrink: false,
    });
    let row = RowKey {
        generation: 1,
        slot: 12,
    };
    queue(
        &outbox,
        0,
        Event::RowPath {
            row,
            parts: vec![b"old".to_vec()],
            folder: false,
            action: PathAction::Copy,
        },
    );
    assert!(app.try_event().is_none());
}
