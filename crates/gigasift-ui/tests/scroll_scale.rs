#![cfg(windows)]

use gigasift_app::duplicates::{Duplicates, Finder, Sought};
use gigasift_app::host::{
    Host, HostError, LocalDateTime, OpenedScan, ScanSignals, ScanTarget, VolumeListing,
};
use gigasift_app::settings::Limits;
use gigasift_app::suggest::{Suggester, SuggestionFacts, Suggestions};
use gigasift_app::text::Locale;
use gigasift_app::{
    Command, Event, Page, SortColumn, SortOrder, Submit, Viewport, WindowApp, start_worker,
};
use gigasift_core::record::{Link, Record};
use gigasift_core::scan::{Method, Progress, ScanOutcome};
use gigasift_core::snapshot::SnapshotMeta;
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};
use gigasift_rules::{Answer, Outcome, Question};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const ROWS: u64 = 300_000;
static WIDE_ORDERS: AtomicUsize = AtomicUsize::new(0);
static HOST_CALLS: AtomicUsize = AtomicUsize::new(0);
static FORMATTED_ROWS: AtomicUsize = AtomicUsize::new(0);
static REPLIES: AtomicUsize = AtomicUsize::new(0);
static READINGS: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

struct CountOrders;

#[global_allocator]
static ALLOCATOR: CountOrders = CountOrders;

// SAFETY: All allocation operations forward their arguments to System.
unsafe impl GlobalAlloc for CountOrders {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies a valid allocation layout.
        let ptr = unsafe { System.alloc(layout) };
        // ChildOrder allocates its inverse positions with vec![[0; 2]; siblings].
        if !ptr.is_null()
            && layout == Layout::array::<[u32; 2]>(ROWS as usize).unwrap()
            && WORKER.try_with(Cell::get).unwrap_or(false)
        {
            WIDE_ORDERS.fetch_add(1, Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: The caller supplies the live allocation and its matching layout.
        unsafe { System.dealloc(ptr, layout) };
    }
}

struct Fixture(Receiver<Tree>);

/// A search that reads the tree without a pause until it is stopped.
struct Busy(Arc<Progress>);

impl Suggester for Busy {
    fn facts(
        &self,
        _: &OpenedScan,
        _: Limits,
        stop: Arc<Progress>,
    ) -> Result<Box<dyn SuggestionFacts>, HostError> {
        Ok(Box::new(Busy(stop)))
    }
}

impl SuggestionFacts for Busy {
    fn cloud_drive(&self) -> bool {
        false
    }

    fn whole_volume(&self) -> bool {
        true
    }

    fn suggest(&self, tree: &Tree, _: &[Answer]) -> Outcome {
        read_until_stopped(tree, &self.0);
        Outcome {
            suggestions: vec![],
            questions: vec![],
        }
    }

    fn answers_in_use(&self, _: &Tree, _: &[NodeId], _: Instant) -> Vec<Answer> {
        vec![]
    }

    fn answer(&self, _: &Tree, _: &Question, _: Option<Instant>, _: &Progress) -> Option<Answer> {
        None
    }
}

impl Finder for Busy {
    fn find(
        &self,
        scan: &OpenedScan,
        _: Option<NodeId>,
        _: &Limits,
        progress: &Progress,
    ) -> Result<Sought, HostError> {
        read_until_stopped(&scan.outcome.as_ref().unwrap().tree, progress);
        Ok(Sought::default())
    }
}

fn read_until_stopped(tree: &Tree, progress: &Progress) {
    while !progress.is_cancelled() {
        let files = tree.children(tree.root());
        let bytes: u64 = files.map(|file| tree.totals(file).allocated).sum();
        assert!(std::hint::black_box(bytes) > 0);
        // So that the window is told how far it is, as in a real search.
        progress.add_bytes(bytes);
        READINGS.fetch_add(1, Relaxed);
    }
}

impl Host for Fixture {
    fn finder(&self) -> Box<dyn Finder> {
        Box::new(Busy(Arc::default()))
    }

    fn suggester(&self) -> Box<dyn Suggester> {
        Box::new(Busy(Arc::default()))
    }

    fn volumes(&mut self) -> VolumeListing {
        HOST_CALLS.fetch_add(1, Relaxed);
        VolumeListing::default()
    }

    fn is_elevated(&self) -> bool {
        false
    }

    fn open_scan(&mut self, target: &ScanTarget, _: ScanSignals) -> Result<OpenedScan, HostError> {
        WORKER.set(true);
        HOST_CALLS.fetch_add(1, Relaxed);
        Ok(OpenedScan {
            target: target.clone(),
            outcome: Some(ScanOutcome {
                tree: self.0.recv().unwrap(),
                meta: SnapshotMeta {
                    volume_id: 0,
                    taken_at: 1_589_448_600,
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
        })
    }

    fn refresh_scan(
        &mut self,
        _: &ScanTarget,
        _: &mut OpenedScan,
        _: ScanSignals,
    ) -> Result<(), HostError> {
        HOST_CALLS.fetch_add(1, Relaxed);
        Err(HostError::AccessDenied)
    }

    fn save_scan(&mut self, _: &mut OpenedScan) -> Result<(), HostError> {
        HOST_CALLS.fetch_add(1, Relaxed);
        Ok(())
    }

    fn display_path(&self, _: &[Vec<u8>]) -> String {
        "Demo".into()
    }

    fn local_date(&self, _: i64) -> Option<LocalDateTime> {
        FORMATTED_ROWS.fetch_add(1, Relaxed);
        Some(LocalDateTime {
            year: 2020,
            month: 5,
            day: 14,
            hour: 9,
            minute: 30,
        })
    }
}

fn receive(app: &mut WindowApp, wake: &Receiver<()>, ready: bool) -> Option<Page> {
    loop {
        wake.recv_timeout(Duration::from_secs(30)).unwrap();
        match app.try_event().map(|message| message.event) {
            Some(Event::Page { page, .. }) if !ready => return Some(page),
            Some(Event::Ready(_)) if ready => return None,
            Some(event @ (Event::Failed { .. } | Event::Stopped)) => panic!("{event:?}"),
            _ => {}
        }
    }
}

fn viewport(app: &mut WindowApp, first: u64) {
    let request = Viewport { first, limit: 64 };
    assert_eq!(app.submit(Command::Viewport(request)), Submit::Accepted);
}

#[test]
fn scrolling_at_scale_builds_only_the_requested_pages() {
    let local = ["CI", "GITHUB_ACTIONS"]
        .iter()
        .all(|key| std::env::var_os(key).is_none());
    let clock = || (local && !cfg!(debug_assertions)).then(Instant::now);
    let mut tree = TreeBuilder::new(1, b"Demo");
    for rank in 0..ROWS {
        let name = format!("Lantern {rank:06}.txt");
        let link = Link {
            parent_id: 1,
            name: name.as_bytes(),
        };
        let size = (1 + rank * 131 % ROWS) * 4096;
        tree.add(&Record {
            file_id: rank + 2,
            links: &[link],
            logical: size,
            allocated: size,
            modified: 1_589_448_600,
            flags: Default::default(),
        });
    }
    let tree = tree.finish();
    let (wake, events) = mpsc::channel();
    let (release, opened) = mpsc::channel();
    let mut app = start_worker(
        Box::new(Fixture(opened)),
        Locale::En,
        Box::new(move || {
            REPLIES.fetch_add(1, Relaxed);
            let _ = wake.send(());
        }),
    )
    .unwrap();
    let target = ScanTarget::Folder {
        path: b"Demo".to_vec(),
    };
    let start = clock();
    assert_eq!(app.submit(Command::Open(target)), Submit::Accepted);
    viewport(&mut app, 0);
    release.send(tree).unwrap();
    let cold = receive(&mut app, &events, false).unwrap();
    let cold_time = start.map(|start| start.elapsed());
    assert_eq!((cold.first, cold.total, cold.rows.len()), (0, ROWS, 64));
    receive(&mut app, &events, true);
    assert_eq!(WIDE_ORDERS.load(Relaxed), 1);

    // Every event also wakes the receiver. The sort reply below fences the scroll replies.
    let before = REPLIES.load(Relaxed);
    let disk = HOST_CALLS.load(Relaxed);
    let dates = FORMATTED_ROWS.load(Relaxed);
    let ms = |time: Duration| time.as_secs_f64() * 1000.0;
    let scroll = |app: &mut WindowApp| {
        let mut times = [0.0; 1000];
        for (sample, elapsed) in times.iter_mut().enumerate() {
            let first = ROWS - 64 - sample as u64 * 271;
            let start = clock();
            viewport(app, first);
            let page = receive(app, &events, false).unwrap();
            *elapsed = start.map_or(0.0, |start| ms(start.elapsed()));
            assert_eq!((page.first, page.total, page.rows.len()), (first, ROWS, 64));
        }
        times.sort_unstable_by(f64::total_cmp);
        [499, 949, 989].map(|index| times[index])
    };
    let alone = scroll(&mut app);
    assert_eq!(HOST_CALLS.load(Relaxed) - disk, 0);
    assert_eq!(FORMATTED_ROWS.load(Relaxed) - dates, 64_000);
    assert_eq!(WIDE_ORDERS.load(Relaxed), 1, "extra wide order");

    let sort = SortOrder {
        column: SortColumn::Name,
        descending: false,
    };
    assert_eq!(app.submit(Command::SetSort(sort)), Submit::Accepted);
    assert_eq!(receive(&mut app, &events, false).unwrap().sort, sort);
    assert_eq!(WIDE_ORDERS.load(Relaxed), 2, "new wide order");
    assert_eq!(REPLIES.load(Relaxed) - before - 1, 1000);

    // The same again while suggestions are looked for, and then duplicates.
    let mut scroll_during = |search: Command, stop: Command| {
        let (disk, dates) = (HOST_CALLS.load(Relaxed), FORMATTED_ROWS.load(Relaxed));
        READINGS.store(0, Relaxed);
        assert_eq!(app.submit(search), Submit::Accepted);
        while READINGS.load(Relaxed) == 0 {
            std::thread::yield_now();
        }
        let times = scroll(&mut app);
        let view = app.view();
        assert!(
            matches!(view.suggestions, Suggestions::Seeking(_))
                || matches!(view.duplicates, Duplicates::Seeking(_))
        );
        assert_eq!(HOST_CALLS.load(Relaxed) - disk, 0);
        assert_eq!(FORMATTED_ROWS.load(Relaxed) - dates, 64_000);
        assert_eq!(WIDE_ORDERS.load(Relaxed), 2, "a wide order for the search");
        assert_eq!(app.submit(stop), Submit::Accepted);
        while matches!(app.view().suggestions, Suggestions::Seeking(_))
            || matches!(app.view().duplicates, Duplicates::Seeking(_))
        {
            events.recv_timeout(Duration::from_secs(30)).unwrap();
            app.try_event();
        }
        times
    };
    let suggesting = scroll_during(Command::Suggest { limit: 64 }, Command::CancelSuggest);
    let find = Command::FindDuplicates {
        within: None,
        limit: 64,
    };
    let finding = scroll_during(find, Command::CancelDuplicates);

    if let Some(cold) = cold_time {
        println!(
            "Page p50/p95/p99 {alone:.3?} ms, cold page {:.3} ms",
            ms(cold)
        );
        println!("Page p50/p95/p99 {suggesting:.3?} ms while suggestions are looked for");
        println!("Page p50/p95/p99 {finding:.3?} ms while duplicates are looked for");
        if std::env::var_os("GIGASIFT_MEASURE").is_some() {
            for [_, p95, _] in [alone, suggesting, finding] {
                assert!(p95 <= 8.0, "page p95 {p95:.3} ms exceeds 8 ms");
            }
        }
    }
}
