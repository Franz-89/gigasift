#![cfg(windows)]
// Reuse the window's private renderer without adding a public benchmark API.
#![allow(dead_code)]

#[path = "../src"]
mod native {
    pub(crate) mod background;
    pub(crate) mod chrome;
    pub(crate) mod gfx;
    pub(crate) mod grid;
    pub(crate) mod input;
    pub(crate) mod metrics;
    pub(crate) mod model;
    pub(crate) mod theme;
    pub(crate) mod tooltip;
    #[path = "uia/tree.rs"]
    pub(crate) mod uia;
}

use native::*;

use unhoard_ui::{ElevationAction, ElevationInput, ElevationState, elevation_intent};

use std::{
    alloc::{GlobalAlloc, Layout as Allocation, System},
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

use unhoard_app::{
    Command, Event, Page, Phase, SortColumn, SortOrder, Submit, Viewport, WindowApp,
    host::{Host, HostError, LocalDateTime, OpenedScan, ScanSignals, ScanTarget, VolumeListing},
    start_worker,
    text::Locale,
};
use unhoard_core::{
    record::{Link, Record},
    scan::{Method, ScanOutcome},
    snapshot::SnapshotMeta,
    tree::{Tree, TreeBuilder},
};
use windows::Win32::{Foundation::HWND, Graphics::Gdi::GdiFlush};

const ROWS: u64 = 300_000;
const LIMIT: u16 = 64;
const DPI: u32 = 144;

static WIDE_ORDERS: AtomicUsize = AtomicUsize::new(0);
static HEAP: AtomicUsize = AtomicUsize::new(0);
static FIRST_SORT_NS: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static MEASURED_WORKER: Cell<bool> = const { Cell::new(false) };
    static TIME_SORT: Cell<bool> = const { Cell::new(false) };
    static SORT_START: Cell<Option<Instant>> = const { Cell::new(None) };
}

struct CountHeap;

#[global_allocator]
static ALLOCATOR: CountHeap = CountHeap;

impl CountHeap {
    fn before_alloc(layout: Allocation) {
        if !TIME_SORT.try_with(Cell::get).unwrap_or(false) {
            return;
        }
        // ChildOrder allocates its ascending slots before sorting and its inverse positions after.
        if layout == Allocation::array::<u32>(ROWS as usize).unwrap() {
            SORT_START.set(Some(Instant::now()));
        } else if layout == Allocation::array::<[u32; 2]>(ROWS as usize).unwrap()
            && let Some(start) = SORT_START.take()
        {
            FIRST_SORT_NS.store(start.elapsed().as_nanos() as u64, Relaxed);
            TIME_SORT.set(false);
        }
    }

    fn allocated(layout: Allocation) {
        HEAP.fetch_add(layout.size(), Relaxed);
        // ChildOrder allocates one [u32; 2] inverse position per sibling.
        if layout == Allocation::array::<[u32; 2]>(ROWS as usize).unwrap()
            && MEASURED_WORKER.try_with(Cell::get).unwrap_or(false)
        {
            WIDE_ORDERS.fetch_add(1, Relaxed);
        }
    }
}

// SAFETY: All pointers and layouts are forwarded to System. Recording uses no heap allocation.
unsafe impl GlobalAlloc for CountHeap {
    unsafe fn alloc(&self, layout: Allocation) -> *mut u8 {
        Self::before_alloc(layout);
        // SAFETY: The caller satisfies System's layout requirements.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            Self::allocated(layout);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Allocation) -> *mut u8 {
        Self::before_alloc(layout);
        // SAFETY: The caller satisfies System's layout requirements.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            Self::allocated(layout);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Allocation) {
        HEAP.fetch_sub(layout.size(), Relaxed);
        // SAFETY: The caller passes the live allocation and its matching layout.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Allocation, size: usize) -> *mut u8 {
        // SAFETY: The caller passes a live allocation, its layout and a valid new size.
        let ptr = unsafe { System.realloc(ptr, layout, size) };
        if !ptr.is_null() {
            HEAP.fetch_sub(layout.size(), Relaxed);
            Self::allocated(Allocation::from_size_align(size, layout.align()).unwrap());
        }
        ptr
    }
}

#[derive(Default)]
struct Calls {
    disk: AtomicUsize,
    dates: AtomicUsize,
}

struct Fixture {
    calls: Arc<Calls>,
    opened: Receiver<Tree>,
    timed: bool,
}

fn siblings() -> Tree {
    let mut builder = TreeBuilder::new(1, b"Demo");
    for rank in 0..ROWS {
        let name = format!("Lantern {rank:06}.txt");
        let size = (1 + rank * 131 % ROWS) * 4096;
        builder.add(&Record {
            file_id: rank + 2,
            links: &[Link {
                parent_id: 1,
                name: name.as_bytes(),
            }],
            logical: size,
            allocated: size,
            modified: 1_589_448_600,
            flags: Default::default(),
        });
    }
    builder.finish()
}

impl Host for Fixture {
    fn volumes(&mut self) -> VolumeListing {
        self.calls.disk.fetch_add(1, Relaxed);
        VolumeListing::default()
    }

    fn is_elevated(&self) -> bool {
        false
    }

    fn open_scan(&mut self, target: &ScanTarget, _: ScanSignals) -> Result<OpenedScan, HostError> {
        MEASURED_WORKER.set(true);
        self.calls.disk.fetch_add(1, Relaxed);
        let tree = self.opened.recv().unwrap();
        TIME_SORT.set(self.timed);
        Ok(OpenedScan {
            target: target.clone(),
            outcome: Some(ScanOutcome {
                tree,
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
        self.calls.disk.fetch_add(1, Relaxed);
        Err(HostError::AccessDenied)
    }

    fn save_scan(&mut self, _: &mut OpenedScan) -> Result<(), HostError> {
        self.calls.disk.fetch_add(1, Relaxed);
        Ok(())
    }

    fn display_path(&self, _: &[Vec<u8>]) -> String {
        "Demo".into()
    }

    fn local_date(&self, _: i64) -> Option<LocalDateTime> {
        self.calls.dates.fetch_add(1, Relaxed);
        Some(LocalDateTime {
            year: 2020,
            month: 5,
            day: 14,
            hour: 9,
            minute: 30,
        })
    }
}

#[derive(Default)]
struct ScrollMetrics {
    pages: usize,
    most_rows: usize,
    formatted_rows: usize,
    sorts: usize,
    disk_calls: usize,
    page: Vec<Duration>,
    frame: Vec<Duration>,
    first_sort: Option<Duration>,
    cold_page: Option<Duration>,
    changed_frame: Option<Duration>,
    heap: Option<usize>,
}

fn event(app: &mut WindowApp, wake: &Receiver<()>, mut take: impl FnMut(Event) -> bool) {
    loop {
        wake.recv_timeout(Duration::from_secs(30))
            .expect("scroll worker did not answer");
        if let Some(message) = app.try_event() {
            assert!(!matches!(
                message.event,
                Event::Failed { .. } | Event::Stopped
            ));
            if take(message.event) {
                return;
            }
        }
    }
}

fn submit(app: &mut WindowApp, command: Command) {
    assert_eq!(app.submit(command), Submit::Accepted);
}

fn receive_page<'a>(
    app: &mut WindowApp,
    wake: &Receiver<()>,
    model: &'a mut model::Model,
) -> &'a Page {
    event(app, wake, |event| matches!(event, Event::Page { .. }));
    model.view = app.view();
    model.current = model.view.current;
    let page = model.view.page.take().unwrap();
    model.pages.scroll.first = page.first;
    assert!(!model.pages.receive(page));
    model.pages.shown.as_ref().unwrap()
}

fn measure_scroll(samples: u32) -> ScrollMetrics {
    let timed = !cfg!(debug_assertions)
        && std::env::var_os("CI").is_none()
        && std::env::var_os("GITHUB_ACTIONS").is_none();
    let calls = Arc::new(Calls::default());
    let replies = Arc::new(AtomicUsize::new(0));
    let announced = Arc::clone(&replies);
    let (wake, events) = mpsc::channel();
    let (release, opened) = mpsc::channel();
    let mut app = start_worker(
        Box::new(Fixture {
            calls: Arc::clone(&calls),
            opened,
            timed,
        }),
        Locale::En,
        Box::new(move || {
            announced.fetch_add(1, Relaxed);
            let _ = wake.send(());
        }),
    )
    .unwrap();
    let mut model = model::Model::new(Locale::En);
    model.choose = false;
    model.pages.resize(LIMIT);
    let before_heap = timed.then(|| HEAP.load(Relaxed));
    let tree = siblings();
    let before_sort = WIDE_ORDERS.load(Relaxed);
    let start = timed.then(Instant::now);
    submit(
        &mut app,
        Command::Open(ScanTarget::Folder {
            path: b"Demo".to_vec(),
        }),
    );
    submit(
        &mut app,
        Command::Viewport(Viewport {
            first: 0,
            limit: LIMIT,
        }),
    );
    release.send(tree).unwrap();
    let page = receive_page(&mut app, &events, &mut model);
    assert_eq!(page.total, ROWS);
    assert_eq!(page.rows.len(), usize::from(LIMIT));
    event(&mut app, &events, |event| matches!(event, Event::Ready(_)));
    model.view = app.view();
    model.view.page = None;
    let cold_page = start.map(|start| start.elapsed());
    assert_eq!(model.view.phase, Phase::Ready);
    let indexed = WIDE_ORDERS.load(Relaxed);
    assert_eq!(indexed - before_sort, 1, "first wide order");
    let mut result = ScrollMetrics {
        first_sort: timed.then(|| Duration::from_nanos(FIRST_SORT_NS.load(Relaxed))),
        cold_page,
        heap: before_heap.map(|before| HEAP.load(Relaxed).saturating_sub(before)),
        ..Default::default()
    };
    let mut draw = timed.then(|| {
        let dpi = metrics::Dpi::new(DPI);
        let mut text = gfx::Text::new().unwrap();
        let mut size = (1650, 2500);
        while chrome::Layout::new(size, dpi, &model, &mut text).grid.limit < LIMIT {
            size.1 += 1;
        }
        let mut graphics = gfx::Graphics::new(HWND::default(), size, dpi).unwrap();
        let theme = theme::Theme::build(false, theme::Color::rgb(0x0067c0), true, None);
        move |model: &model::Model| {
            let layout = chrome::Layout::new(size, dpi, model, &mut text);
            assert_eq!(layout.grid.limit, LIMIT);
            let start = Instant::now();
            chrome::paint(
                &mut graphics,
                &layout,
                &model.clone(),
                theme,
                false,
                chrome::Pointer::default(),
            )
            .unwrap();
            // SAFETY: Flush only affects this thread's GDI batch.
            assert!(unsafe { GdiFlush() }.as_bool());
            start.elapsed()
        }
    });
    if let Some(draw) = &mut draw {
        draw(&model);
    }
    let disk = calls.disk.load(Relaxed);
    let dates = calls.dates.load(Relaxed);
    let before_scroll = replies.load(Relaxed);
    for sample in 0..samples {
        let first = ROWS - u64::from(LIMIT) - u64::from(sample) * 271;
        let start = timed.then(Instant::now);
        submit(
            &mut app,
            Command::Viewport(Viewport {
                first,
                limit: LIMIT,
            }),
        );
        let page = receive_page(&mut app, &events, &mut model);
        if let Some(start) = start {
            result.page.push(start.elapsed());
        }
        assert_eq!(page.first, first);
        assert_eq!(page.total, ROWS);
        result.most_rows = result.most_rows.max(page.rows.len());
        if let Some(draw) = &mut draw {
            result.frame.push(draw(&model));
        }
    }
    result.sorts = WIDE_ORDERS.load(Relaxed) - indexed;
    result.formatted_rows = calls.dates.load(Relaxed) - dates;
    result.disk_calls = calls.disk.load(Relaxed) - disk;

    let sort = SortOrder {
        column: SortColumn::Name,
        descending: false,
    };
    submit(&mut app, Command::SetSort(sort));
    let page = receive_page(&mut app, &events, &mut model);
    // The sort reply fences the scroll replies. Scrolling publishes only pages here.
    result.pages = replies.load(Relaxed) - before_scroll - 1;
    assert_eq!(page.sort, sort);
    assert_eq!(page.rows[0].cells.name, "Lantern 000000.txt");
    assert_eq!(
        WIDE_ORDERS.load(Relaxed) - indexed - result.sorts,
        1,
        "new wide order"
    );
    model.sort = sort;
    result.changed_frame = draw.map(|mut draw| draw(&model));
    result
}

fn percentiles(mut samples: Vec<Duration>) -> [f64; 3] {
    samples.sort_unstable();
    [50, 95, 99].map(|p| samples[(p * samples.len()).div_ceil(100) - 1].as_secs_f64() * 1000.0)
}

#[test]
fn scrolling_at_scale_builds_only_the_requested_pages() {
    let result = measure_scroll(1000);
    assert_eq!(result.pages, 1000);
    assert_eq!(result.most_rows, 64);
    assert_eq!(result.formatted_rows, 64_000);
    assert_eq!(result.sorts, 0);
    assert_eq!(result.disk_calls, 0);
    if let Some(first) = result.first_sort {
        assert!(!first.is_zero(), "first sort was not observed");
        let page = percentiles(result.page);
        let frame = percentiles(result.frame);
        println!("144 DPI, p50/p95/p99 in ms: page {page:.3?}, frame {frame:.3?}");
        println!(
            "First sort {:.3} ms, cold page {:.3} ms, reordered frame {:.3} ms, live Rust heap delta {} bytes",
            first.as_secs_f64() * 1000.0,
            result.cold_page.unwrap().as_secs_f64() * 1000.0,
            result.changed_frame.unwrap().as_secs_f64() * 1000.0,
            result.heap.unwrap()
        );
        if std::env::var_os("UNHOARD_MEASURE").is_some() {
            assert!(page[1] <= 8.0, "page p95 {:.3} ms exceeds 8 ms", page[1]);
            assert!(
                frame[1] <= 16.7,
                "frame p95 {:.3} ms exceeds 16.7 ms",
                frame[1]
            );
        }
    }
}
