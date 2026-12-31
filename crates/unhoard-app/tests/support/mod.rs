use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use unhoard_app::host::{
    Host, HostError, LocalDateTime, OpenedScan, SaveHistory, ScanSignals, ScanTarget, VolumeListing,
};
use unhoard_app::text::Locale;
use unhoard_app::{
    Command, Envelope, Event, Page, Row, Submit, ViewState, WindowApp, start_worker,
};
use unhoard_core::change::Change;
use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::scan::{Method, ScanOutcome};
use unhoard_core::snapshot::SnapshotMeta;
use unhoard_core::tree::{NodeId, Tree, TreeBuilder};

pub enum Call {
    Open(
        ScanTarget,
        ScanSignals,
        Sender<Result<OpenedScan, HostError>>,
    ),
    Refresh(ScanSignals, Sender<Refresh>),
    Save(Sender<Result<(), HostError>>),
    Dropped,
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

struct FakeHost(Sender<Call>, Arc<AtomicUsize>, Box<dyn Fn() + Send>);

impl Drop for FakeHost {
    fn drop(&mut self) {
        let _ = self.0.send(Call::Dropped);
    }
}

impl Host for FakeHost {
    fn volumes(&mut self) -> VolumeListing {
        VolumeListing::default()
    }

    fn is_elevated(&self) -> bool {
        true
    }

    fn open_scan(
        &mut self,
        target: &ScanTarget,
        signals: ScanSignals,
    ) -> Result<OpenedScan, HostError> {
        let (send, receive) = mpsc::channel();
        self.0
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
        self.0.send(Call::Refresh(signals, send)).unwrap();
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
        self.0.send(Call::Save(send)).unwrap();
        receive.recv().unwrap()?;
        scan.save_due = false;
        scan.save_history.saved_at = Some(42);
        Ok(())
    }

    fn display_path(&self, parts: &[Vec<u8>]) -> String {
        (self.2)();
        parts
            .iter()
            .map(|part| unhoard_app::display::display_name(part))
            .collect::<Vec<_>>()
            .join("/")
    }

    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime> {
        if unix_seconds != SCANNED_AT {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
        None
    }
}

pub struct Harness {
    pub app: WindowApp,
    pub calls: Receiver<Call>,
    wakes: Receiver<()>,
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
        let (calls, receive) = mpsc::channel();
        let (wake, wakes) = mpsc::channel();
        let formatted = Arc::new(AtomicUsize::new(0));
        let wake_formatted = Arc::clone(&formatted);
        let app = start_worker(
            Box::new(FakeHost(calls, Arc::clone(&formatted), Box::new(path))),
            Locale::En,
            Box::new(move || {
                let _ = wake.send(());
                on_wake(&wake_formatted);
            }),
        )
        .unwrap();
        Self {
            app,
            calls: receive,
            wakes,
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
            if let Some(event) = self.app.try_event() {
                return event;
            }
            self.wakes.recv().unwrap();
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
        key: unhoard_app::host::VolumeKey::new(id),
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
