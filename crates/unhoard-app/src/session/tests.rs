use super::*;
use crate::host::{HostError, LocalDateTime, OpenedScan, ScanSignals};
use std::time::Duration;
use unhoard_core::scan::Method;

fn channels() -> (WindowApp, Receiver<Action>, Sender<Envelope>) {
    let (actions, inbox) = mpsc::channel();
    let (outbox, events) = mpsc::channel();
    let app = WindowApp {
        view: ViewState::default(),
        shared: Arc::new(Shared::default()),
        actions,
        events,
        worker: std::thread::current(),
        progress: None,
        request: 0,
        before_refresh: None,
    };
    (app, inbox, outbox)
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
        page: Page {
            generation: 1,
            revision: 0,
            first: request,
            total: 0,
            rows: Vec::new(),
        },
        current: None,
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
        saved_at: None,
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

type OpenCall = (Arc<Progress>, Sender<()>);

struct ScanGate(Sender<OpenCall>);

impl Host for ScanGate {
    fn open_scan(&mut self, _: &ScanTarget, signals: ScanSignals) -> Result<OpenedScan, HostError> {
        let (release, gate) = mpsc::channel();
        self.0.send((signals.progress, release)).unwrap();
        let _ = gate.recv();
        Err(HostError::Cancelled)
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
        unreachable!()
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
    release_first.send(()).unwrap();
    let (second, release_second) = opened.recv().unwrap();
    let observer = samples.recv().unwrap();
    assert!(app.try_event().is_none());
    assert_eq!(app.view().progress, None);
    second.add_items(1);
    let observer = tick(399, observer);
    assert!(app.try_event().is_none());
    tick(400, observer);
    expect_progress(&mut app, 2, 1, None);
    release_second.send(()).unwrap();
}
