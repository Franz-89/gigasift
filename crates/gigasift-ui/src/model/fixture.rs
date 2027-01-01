use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gigasift_app::{
    Row,
    change_journal::{ChangeJournal, Enlargement, JournalError, VolumeJournal},
    host::{
        Host, HostError, LocalDateTime, OpenedScan, ScanSignals, SkippedVolume, VolumeInfo,
        VolumeKey, VolumeKind, VolumeListing, VolumeSkipReason,
    },
    removal::{
        FinalItem, FollowUp, FollowUpDetails, RemovalConsent, RemovalError, RemovalMode,
        RemovalResult, ResultItem, ReviewDetails, ReviewKind, ReviewRefusal, ReviewRow,
    },
    start_worker,
};
use gigasift_core::{
    record::{Flags, Link, Record},
    scan::{Method, Progress, ScanOutcome},
    snapshot::SnapshotMeta,
    tree::TreeBuilder,
};

use super::*;
use gigasift_actions::{Irrevocable, PlaceKind, Request};

#[path = "../../examples/support/review.rs"]
mod review_fixture;

const LONG_FOLDER: &str =
    "Winter workshop illustrations and original source materials for the travelling exhibition";

#[derive(Default)]
struct ReviewFixture {
    confirmations: Arc<AtomicUsize>,
    gate: Option<Arc<AtomicBool>>,
    action_gate: Option<Arc<AtomicBool>>,
    fail_after_confirmation: bool,
    panic_after_confirmation: bool,
    result_rows: bool,
    /// The last permanent actions that were confirmed.
    followed: Arc<Mutex<Vec<FollowUp>>>,
}

use crate::side::{PageId, Tab};

mod advice_page;
#[path = "../../examples/support/duplicates.rs"]
mod duplicates;
#[path = "../../examples/support/map.rs"]
mod map;
#[path = "../../examples/support/programs.rs"]
mod programs;
mod programs_page;
#[path = "../../examples/support/shrink.rs"]
mod shrink;
mod shrink_panel;
#[path = "../../examples/support/suggestions.rs"]
mod suggestions;

#[derive(Default)]
pub(crate) struct Fixture {
    gate: Option<Arc<AtomicBool>>,
    save_gate: Option<Arc<AtomicBool>>,
    refresh_gate: Option<Arc<AtomicBool>>,
    discard: bool,
    cancel_refresh: bool,
    panic_on_refresh: bool,
    many_drives: bool,
    wide_rows: Option<u64>,
    leading_rows: u64,
    walk: bool,
    selection_folders: bool,
    removal: Option<ReviewFixture>,
    refresh_works: bool,
    suggestions: bool,
    /// For each question of a search for suggestions.
    suggestion_step: Duration,
    duplicates: bool,
    /// For each part of a search for duplicates.
    duplicates_step: Duration,
    /// What a program leaves is in the scan.
    programs: bool,
    /// For each thing that is done with the programs.
    programs_step: Duration,
    /// Files can be compressed where they are, with this long for each part of it.
    shrink_step: Option<Duration>,
    /// How far the change journal of a drive can grow, for a window with administrator rights.
    journal: Option<u64>,
    map: bool,
    /// So many folders, with as many files as a map shows in each.
    crowd: u64,
}

impl Host for Fixture {
    fn finder(&self) -> Box<dyn gigasift_app::duplicates::Finder> {
        Box::new(duplicates::Demo {
            step: self.duplicates_step,
        })
    }

    fn programs(&self) -> Box<dyn gigasift_app::programs::Programs> {
        Box::new(programs::Demo::new(self.programs_step))
    }

    fn shrinker(&self, _: &OpenedScan) -> Option<Box<dyn gigasift_app::shrink::Shrinker>> {
        let demo = shrink::Demo {
            step: self.shrink_step?,
            edits: shrink::Edits::default(),
            program_folders: vec![r"V:\Programs".into()],
        };
        Some(Box::new(demo))
    }

    fn previewer(&self) -> Box<dyn gigasift_app::duplicates::Previewer> {
        Box::new(duplicates::Pictures)
    }

    fn suggester(&self) -> Box<dyn gigasift_app::suggest::Suggester> {
        Box::new(suggestions::Demo {
            step: self.suggestion_step,
        })
    }

    fn volumes(&mut self) -> VolumeListing {
        let mut volumes = vec![VolumeInfo {
            key: VolumeKey::new(1),
            root: "V:".into(),
            label: "Sample archive".into(),
            file_system: "NTFS".into(),
            kind: VolumeKind::Fixed,
            total: 240 << 30,
            free: 94 << 30,
        }];
        if self.many_drives {
            for (index, label) in [
                "Projects",
                "Field notes",
                "Photographs",
                "Drafts",
                "Backups",
            ]
            .into_iter()
            .enumerate()
            {
                volumes.push(VolumeInfo {
                    key: VolumeKey::new(index as u64 + 2),
                    root: format!("{}:", char::from(b'P' + index as u8)),
                    label: label.into(),
                    file_system: "NTFS".into(),
                    kind: VolumeKind::Fixed,
                    total: 240 << 30,
                    free: (36 + 37 * index as u64) << 30,
                });
            }
        }
        VolumeListing {
            volumes,
            skipped: vec![SkippedVolume {
                root: "W:".into(),
                reason: VolumeSkipReason::Locked,
            }],
        }
    }

    fn is_elevated(&self) -> bool {
        self.journal.is_some()
    }

    fn change_journals(&mut self) -> Vec<VolumeJournal> {
        let of = |key, root: &str, journal| VolumeJournal {
            volume: VolumeKey::new(key),
            root: root.into(),
            free: 24 << 30,
            journal,
        };
        vec![
            of(
                1,
                "V:",
                Ok(ChangeJournal {
                    id: 1,
                    limit: self.journal.unwrap_or(0),
                }),
            ),
            of(2, "W:", Err(JournalError::Absent)),
        ]
    }

    fn enlarge_journal(&mut self, asked: &Enlargement) -> Result<ChangeJournal, JournalError> {
        asked.check(
            ChangeJournal {
                id: 1,
                limit: self.journal.unwrap_or(0),
            },
            24 << 30,
        )?;
        self.journal = Some(asked.to());
        Ok(ChangeJournal {
            id: 1,
            limit: asked.to(),
        })
    }

    fn open_scan(
        &mut self,
        target: &ScanTarget,
        signals: ScanSignals,
    ) -> Result<OpenedScan, HostError> {
        if let Some(gate) = &self.gate {
            signals.progress.add_items(12_456);
            signals.progress.set_bytes_total(50_000);
            signals.progress.add_bytes(23_000);
            while !gate.load(Ordering::Acquire) && !signals.progress.is_cancelled() {
                thread::sleep(Duration::from_millis(1));
            }
        }
        let root = if self.programs {
            "V:"
        } else {
            "Sample archive from the winter workshop"
        };
        let mut builder = TreeBuilder::new(1, root.as_bytes());
        if self.programs {
            programs::add_items(&mut builder);
        }
        if self.suggestions {
            suggestions::add_items(&mut builder);
        }
        if self.duplicates {
            duplicates::add_items(&mut builder);
        }
        if self.map {
            map::add_items(&mut builder);
        }
        for folder in 0..self.crowd {
            let id = 800_000 + folder * 100;
            let name = format!("Folder {folder:02}");
            add(&mut builder, id, 1, name.as_bytes(), 0, true);
            for file in 1..=40 {
                let name = format!(
                    "Recording {file:02}.{}",
                    ["mp4", "jpg", "zip"][file as usize % 3]
                );
                let bytes = (2 << 30) + file * (30 << 20);
                add(&mut builder, id + file, id, name.as_bytes(), bytes, false);
            }
        }
        if let Some(count) = self.wide_rows {
            for id in 2..count + 2 {
                let name = if self.removal.is_some() && id == count + 1 {
                    "a\u{202e}b".into()
                } else {
                    format!("Row {id:06}")
                };
                add(&mut builder, id, 1, name.as_bytes(), id, false);
            }
        } else if self.removal.is_some() {
            add(&mut builder, 2, 1, LONG_FOLDER.as_bytes(), 0, true);
            add(&mut builder, 3, 2, b"Plate proofs", 8 << 20, false);
            add(
                &mut builder,
                4,
                1,
                b"Protected working files",
                4 << 20,
                false,
            );
            add(
                &mut builder,
                5,
                1,
                b"Single contact sheet.jpg",
                2 << 20,
                false,
            );
            builder.add(&Record {
                file_id: 6,
                links: &[Link {
                    parent_id: 1,
                    name: b"Working copy in the cloud",
                }],
                logical: 1 << 20,
                allocated: 1 << 20,
                modified: 3,
                flags: Flags::CLOUD,
            });
            add(&mut builder, 7, 1, b"Shared prints", 0, true);
            add(&mut builder, 8, 1, b"Reference prints", 0, true);
            builder.add(&Record {
                file_id: 9,
                links: &[
                    Link {
                        parent_id: 7,
                        name: b"Print.png",
                    },
                    Link {
                        parent_id: 8,
                        name: b"Reference.png",
                    },
                ],
                logical: 4 << 20,
                allocated: 4 << 20,
                modified: 3,
                flags: Flags::default(),
            });
        } else {
            add(&mut builder, 2, 1, b"Studio", 0, true);
            add(&mut builder, 3, 2, b"archive master", 48 << 30, false);
            add(&mut builder, 4, 2, b"archive notes", 1 << 20, false);
            add(&mut builder, 5, 1, b"Illustrations", 0, true);
            add(&mut builder, 6, 5, b"Drawings", 4 << 30, false);
            if self.selection_folders {
                add(&mut builder, 100, 1, b"Templates", 0, true);
                add(&mut builder, 101, 100, b"Patterns", 1 << 30, false);
                add(&mut builder, 102, 5, b"Sketches", 1 << 20, false);
            }
            add(
                &mut builder,
                7,
                1,
                b"Reference and source materials for the winter workshop",
                3 << 30,
                false,
            );
            add(
                &mut builder,
                8,
                1,
                "Safe\u{202e}name".as_bytes(),
                2 << 30,
                false,
            );
            for id in 9..100 {
                let name = format!("Sheet {:02}", id - 8);
                add(
                    &mut builder,
                    id,
                    1,
                    name.as_bytes(),
                    (100 - id) << 20,
                    false,
                );
            }
            for id in 100..100 + self.leading_rows {
                let name = format!("Large file {id}");
                add(&mut builder, id, 1, name.as_bytes(), 64 << 30, false);
            }
        }
        Ok(OpenedScan {
            target: target.clone(),
            outcome: Some(ScanOutcome {
                tree: builder.finish(),
                meta: SnapshotMeta {
                    volume_id: 1,
                    taken_at: 4,
                    cursor: vec![],
                },
                method: if self.walk {
                    Method::Walk
                } else {
                    Method::FileIndex
                },
                unreadable: 2,
                unreadable_folders: Vec::new(),
            }),
            full_scan_reason: None,
            used_bytes: Some(146 << 30),
            save_due: self.save_gate.is_some(),
            save_history: Default::default(),
        })
    }

    fn refresh_scan(
        &mut self,
        _: &ScanTarget,
        scan: &mut OpenedScan,
        _: ScanSignals,
    ) -> Result<(), HostError> {
        assert!(!self.panic_on_refresh, "fixture worker stopped");
        if let Some(gate) = &self.refresh_gate {
            while !gate.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
        }
        if self.cancel_refresh {
            return Err(HostError::Cancelled);
        }
        if self.discard {
            scan.outcome = None;
        }
        if self.refresh_works {
            return Ok(());
        }
        Err(HostError::ReadFailed("fixture".into()))
    }

    fn save_scan(&mut self, _: &mut OpenedScan) -> Result<(), HostError> {
        if let Some(gate) = &self.save_gate {
            while !gate.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }

    fn action_history(&self) -> Result<gigasift_actions::History, HostError> {
        Ok(review_fixture::history())
    }

    fn follow_up(
        &mut self,
        _: &OpenedScan,
        follow_up: FollowUp,
        report: &mut RemovalResult,
        _: Arc<Progress>,
        review: &mut dyn FnMut(&FollowUpDetails) -> Option<Irrevocable>,
    ) -> Result<bool, RemovalError> {
        if review(&follow_up_details(follow_up)).is_none() {
            return Ok(false);
        }
        let fixture = self.removal.as_ref().unwrap();
        fixture.followed.lock().unwrap().push(follow_up);
        report.freed += 8192;
        match follow_up {
            FollowUp::FreeFromBin => report.can_free = 0,
            FollowUp::DeleteSetAside => report.can_delete = 0,
        }
        Ok(true)
    }

    fn remove(
        &mut self,
        scan: &mut OpenedScan,
        requests: &[Request],
        _: &[gigasift_dupes::Group],
        mode: RemovalMode,
        progress: Arc<Progress>,
        review: &mut dyn FnMut(&ReviewDetails<'_, '_>) -> Option<RemovalConsent>,
    ) -> Result<Option<RemovalResult>, RemovalError> {
        let fixture = self.removal.as_ref().ok_or(RemovalError::Unavailable)?;
        while fixture
            .gate
            .as_ref()
            .is_some_and(|gate| !gate.load(Ordering::Acquire))
        {
            if progress.is_cancelled() {
                return Err(RemovalError::Cancelled);
            }
            thread::sleep(Duration::from_millis(1));
        }
        let wide;
        let wide_place;
        let (choices, places) = if let Some(count) = self.wide_rows {
            let tree = &scan.outcome.as_ref().unwrap().tree;
            wide = tree
                .children(tree.root())
                .map(|node| Request {
                    node,
                    ..requests[0]
                })
                .collect::<Vec<_>>();
            wide_place = [(
                if fixture.result_rows { 2 } else { count + 1 },
                PlaceKind::Locked,
            )];
            (wide.as_slice(), wide_place.as_slice())
        } else {
            (
                requests,
                &[(4, PlaceKind::Locked), (2, PlaceKind::Synced)][..],
            )
        };
        let mut report = None;
        if review_fixture::offer(scan, choices, places, mode, &progress, &mut |details| {
            let consent = review(details)?;
            if fixture.result_rows {
                let plan =
                    gigasift_app::removal::describe_plan(&details.prepared.plan, details.all_names);
                let (completed, undone) = (plan.items.len() as u64, plan.refused.len() as u64);
                let mut rows: Vec<_> = plan
                    .items
                    .into_iter()
                    .map(|item| ResultItem::status(item.path, &gigasift_actions::Status::InBin))
                    .collect();
                rows.sort_by(|a, b| a.path.cmp(&b.path));
                rows.extend(plan.refused.into_iter().map(|(path, reason)| {
                    ResultItem::refused(
                        path.unwrap_or_default(),
                        &gigasift_app::removal::ReviewRefusal::Plan(reason),
                    )
                }));
                report = Some(RemovalResult {
                    in_bin: plan.net_space,
                    completed,
                    undone,
                    rows,
                    executed: true,
                    can_free: 1,
                    can_delete: 1,
                    ..RemovalResult::default()
                });
            }
            Some(consent)
        })? {
            fixture.confirmations.fetch_add(1, Ordering::Release);
            assert!(!fixture.panic_after_confirmation, "simulated action panic");
            if fixture.fail_after_confirmation {
                return Err(RemovalError::Unavailable);
            }
            if let Some(gate) = &fixture.action_gate {
                progress.add_items(1);
                while !gate.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                }
                return Ok(Some(RemovalResult {
                    completed: 1,
                    cancelled: progress.is_cancelled(),
                    executed: true,
                    ..RemovalResult::default()
                }));
            }
            return Ok(Some(report.unwrap_or_default()));
        }
        Ok(None)
    }

    fn display_path(&self, parts: &[Vec<u8>]) -> String {
        parts
            .iter()
            .map(|name| gigasift_app::display::display_name(name))
            .collect::<Vec<_>>()
            .join("/")
    }

    fn local_date(&self, _: i64) -> Option<LocalDateTime> {
        Some(LocalDateTime {
            year: 2026,
            month: 12,
            day: 29,
            hour: 19,
            minute: 35,
        })
    }
}

fn add(
    builder: &mut TreeBuilder,
    file_id: u64,
    parent_id: u64,
    name: &[u8],
    size: u64,
    folder: bool,
) {
    builder.add(&Record {
        file_id,
        links: &[Link { parent_id, name }],
        logical: size,
        allocated: size,
        modified: 3,
        flags: if folder {
            Flags::DIRECTORY
        } else {
            Flags::default()
        },
    });
}

fn create(locale: Locale, fixture: Fixture) -> Controller {
    let host = Box::new(fixture);
    Controller::new(start_worker(host, locale, Box::new(|| {})).unwrap(), locale)
}

pub(crate) fn controller() -> Controller {
    controller_in(Locale::En)
}

pub(super) fn controller_in(locale: Locale) -> Controller {
    create(locale, Fixture::default())
}

pub(super) fn wide_controller(count: u64) -> Controller {
    create(
        Locale::En,
        Fixture {
            wide_rows: Some(count),
            ..Default::default()
        },
    )
}

pub(super) fn controller_with_leading_rows(count: u64) -> Controller {
    create(
        Locale::En,
        Fixture {
            leading_rows: count,
            ..Default::default()
        },
    )
}

pub(super) fn discarding_controller(locale: Locale) -> Controller {
    create(
        locale,
        Fixture {
            discard: true,
            ..Fixture::default()
        },
    )
}

pub(super) fn stopped_controller() -> Controller {
    use std::sync::mpsc::{RecvTimeoutError, channel};

    let (wake, events) = channel();
    let host = Box::new(Fixture {
        panic_on_refresh: true,
        ..Fixture::default()
    });
    let locale = Locale::En;
    let app = start_worker(
        host,
        locale,
        Box::new(move || {
            let _ = wake.send(());
        }),
    )
    .unwrap();
    let mut controller = Controller::new(app, locale);
    open(&mut controller);
    assert_eq!(controller.app.submit(Command::Refresh), Submit::Accepted);
    // The wake sender drops on worker exit. Leave Stopped for the window to drain later.
    loop {
        match events.recv_timeout(Duration::from_secs(8)) {
            Ok(()) => (),
            Err(RecvTimeoutError::Disconnected) => return controller,
            Err(error) => panic!("fixture worker did not stop: {error}"),
        }
    }
}

pub(super) fn saving_controller() -> (Controller, Arc<AtomicBool>) {
    let gate = Arc::new(AtomicBool::new(false));
    let controller = create(
        Locale::En,
        Fixture {
            save_gate: Some(Arc::clone(&gate)),
            ..Fixture::default()
        },
    );
    (controller, gate)
}

pub(crate) fn until(controller: &mut Controller, ready: impl Fn(&Model) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        controller.events(Instant::now());
        if ready(&controller.model) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "worker did not produce the fixture state"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

pub(crate) fn open(controller: &mut Controller) {
    until(controller, |model| model.listed);
    controller.geometry(25, 8);
    controller.open(controller.model.volume_at(0).unwrap());
    until(controller, |model| {
        model.folders() && model.pages.shown.is_some()
    });
}

pub(super) fn first_row() -> Row {
    let mut controller = controller();
    open(&mut controller);
    controller.model.pages.shown.unwrap().rows.remove(0)
}

fn expand_studio(controller: &mut Controller) {
    let row = controller.model.pages.row(0).unwrap().key;
    controller.command(Command::SetOpen { row, open: true });
    controller.command(Command::SetCurrent(row));
    until(controller, |model| {
        model.current == Some(row) && model.pages.row(0).is_some_and(|row| row.open)
    });
}

#[test]
fn a_refused_elevation_keeps_the_two_selections_on_the_current_scan() {
    use crate::{ElevationAction, ElevationInput, ElevationState, elevation_intent};

    let mut controller = controller_in(Locale::En);
    open(&mut controller);
    expand_studio(&mut controller);
    let page = controller.model.pages.shown.as_ref().unwrap();
    let rows = page
        .rows
        .iter()
        .filter(|row| row.depth == 1)
        .take(2)
        .map(|row| row.key)
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    for row in rows {
        controller.command(Command::ToggleChecked {
            row,
            make_current: false,
        });
    }
    until(&mut controller, |model| model.view.selection.count == 2);
    let generation = controller.model.view.scan.unwrap().generation;
    let requested = elevation_intent(ElevationState::Ready, ElevationInput::Retry);
    assert_eq!(requested.action, ElevationAction::Launch);
    let declined = elevation_intent(requested.state, ElevationInput::Finished(false));
    controller.model.elevation = declined.state;
    assert_eq!(declined.action, ElevationAction::None);
    assert_eq!(controller.model.view.scan.unwrap().generation, generation);
    assert_eq!(controller.model.view.selection.count, 2);
}

#[test]
fn folder_scan_continues_during_a_prompt_and_can_start_after_refusal() {
    use crate::{ElevationAction, ElevationInput, ElevationState, elevation_intent};

    let gate = Arc::new(AtomicBool::new(false));
    let mut controller = create(
        Locale::En,
        Fixture {
            gate: Some(Arc::clone(&gate)),
            walk: true,
            ..Fixture::default()
        },
    );
    let model = &mut controller.model;
    let intent = elevation_intent(
        ElevationState::FirstStart,
        ElevationInput::Shown { ask: true },
    );
    assert_eq!(intent.action, ElevationAction::Launch);
    model.elevation = intent.state;
    until(&mut controller, |model| model.listed);
    controller.geometry(25, 8);
    let target = controller.model.volume_at(0).unwrap();
    controller.open(target.clone());
    until(&mut controller, |model| model.view.progress.is_some());
    gate.store(true, Ordering::Release);
    until(&mut controller, |model| {
        model.folders() && model.pages.shown.is_some()
    });
    assert_eq!(controller.model.view.scan.unwrap().method, Method::Walk);
    assert_eq!(controller.model.elevation, ElevationState::Pending);
    let intent = elevation_intent(controller.model.elevation, ElevationInput::Finished(false));
    assert_eq!(intent.action, ElevationAction::None);
    controller.model.elevation = intent.state;
    controller.back();
    open(&mut controller);
    assert_eq!(controller.model.view.scan.unwrap().method, Method::Walk);
    assert_eq!(controller.model.elevation, ElevationState::Ready);
}

fn selection_picture(locale: Locale) -> Model {
    let mut controller = create(
        locale,
        Fixture {
            selection_folders: true,
            ..Fixture::default()
        },
    );
    open(&mut controller);
    expand_studio(&mut controller);
    let key = |model: &Model, name: &str| {
        model
            .pages
            .shown
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|row| row.cells.name == name)
            .unwrap()
            .key
    };
    let parent = key(&controller.model, "Illustrations");
    controller.command(Command::SetOpen {
        row: parent,
        open: true,
    });
    until(&mut controller, |model| {
        model
            .pages
            .shown
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.key == parent && row.open)
    });
    for name in ["Studio", "Drawings", "Templates"] {
        let row = key(&controller.model, name);
        controller.command(Command::ToggleChecked {
            row,
            make_current: false,
        });
    }
    until(&mut controller, |model| model.view.selection.count == 3);
    controller.model
}

fn review_fixture_controller(
    locale: Locale,
    wide: bool,
    gate: Option<Arc<AtomicBool>>,
) -> (Controller, Arc<AtomicUsize>) {
    let confirmations = Arc::new(AtomicUsize::new(0));
    let mut controller = create(
        locale,
        Fixture {
            wide_rows: wide.then_some(257),
            removal: Some(ReviewFixture {
                confirmations: Arc::clone(&confirmations),
                gate,
                ..ReviewFixture::default()
            }),
            ..Fixture::default()
        },
    );
    open(&mut controller);
    if wide {
        let row = controller.model.pages.row(0).unwrap().key;
        controller.command(Command::ToggleChecked {
            row,
            make_current: false,
        });
        until(&mut controller, |model| model.view.selection.count == 1);
    } else {
        for name in [
            LONG_FOLDER,
            "Protected working files",
            "Single contact sheet.jpg",
        ] {
            check_named(&mut controller, name);
        }
        until(&mut controller, |model| model.view.selection.count == 3);
    }
    (controller, confirmations)
}

fn review_controller(wide: bool) -> (Controller, Arc<AtomicUsize>) {
    review_fixture_controller(Locale::En, wide, None)
}

fn check_named(controller: &mut Controller, name: &str) {
    let row = controller
        .model
        .pages
        .shown
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .find(|row| row.cells.name == name)
        .unwrap()
        .key;
    controller.command(Command::ToggleChecked {
        row,
        make_current: false,
    });
}

/// The list of a permanent action, with something that it leaves out.
fn follow_up_details(follow_up: FollowUp) -> FollowUpDetails {
    let path = |name: &str| {
        vec![
            b"V:\\".to_vec(),
            b"Winter workshop".to_vec(),
            name.as_bytes().to_vec(),
        ]
    };
    let aside = follow_up == FollowUp::DeleteSetAside;
    let item = |name, space, is_directory, zipped| {
        ReviewRow::Final(FinalItem {
            follow_up,
            path: path(name),
            space,
            is_directory,
            zipped,
            warnings: Vec::new(),
            refused_by_bin: aside.then_some(gigasift_actions::NoBin::TooLarge),
        })
    };
    let left_out = ReviewRow::Refused {
        path: Some(path("Loose sketches.txt")),
        reason: if aside {
            ReviewRefusal::Lost(gigasift_actions::Loss::Changed)
        } else {
            ReviewRefusal::NoReceipt
        },
    };
    FollowUpDetails {
        follow_up,
        rows: vec![
            item("Project sketches", 24 << 20, aside, !aside),
            item("Draft poster.png", 8 << 20, false, false),
            left_out,
        ],
        actions: 2,
        space: 32 << 20,
        all_names: true,
    }
}

fn ready_review(controller: &mut Controller) {
    show_review_rows(controller, 24);
}

fn show_review_rows(controller: &mut Controller, limit: u16) {
    until(controller, |model| {
        model
            .review
            .as_ref()
            .is_some_and(|review| review.prepared())
    });
    controller.review_geometry(limit);
    until(controller, |model| {
        model
            .review
            .as_ref()
            .is_some_and(|review| !review.rows().is_empty())
    });
}

fn clear_review_selection(controller: &mut Controller) {
    let generation = controller.model.selection_generation().unwrap();
    controller.command(Command::ClearSelection { generation });
    until(controller, |model| model.view.selection.count == 0);
}

fn select_only_review_refusal(controller: &mut Controller) {
    clear_review_selection(controller);
    check_named(controller, "Single contact sheet.jpg");
    until(controller, |model| model.view.selection.count == 1);
}

fn review_pictures(locale: Locale) -> Vec<(&'static str, Model)> {
    use crate::{chrome::Layout, gfx::Text, metrics::Dpi};

    let dpi = Dpi::new(96);
    let mut measure = Text::new().unwrap();
    let mut picture = |controller: &mut Controller, scene| {
        until(controller, |model| {
            model
                .review
                .as_ref()
                .is_some_and(|review| review.prepared())
        });
        let layout = Layout::new(
            picture_size(scene, dpi),
            dpi,
            &controller.model,
            &mut measure,
        );
        show_review_rows(controller, layout.review.unwrap().limit);
        (scene, controller.model.clone())
    };
    let gate = Arc::new(AtomicBool::new(false));
    let (mut controller, _) = review_fixture_controller(locale, false, Some(Arc::clone(&gate)));
    check_named(&mut controller, "Working copy in the cloud");
    until(&mut controller, |model| model.view.selection.count == 4);
    controller.start_review(RemovalMode::Recycle, None);
    let preparing = ("review-preparing", controller.model.clone());
    gate.store(true, Ordering::Release);
    let recycle = picture(&mut controller, "review-recycle");
    controller.start_review(RemovalMode::Zip, None);
    let zip = picture(&mut controller, "review-zip");
    let compact = picture(&mut controller, "review-compact-narrow");
    let detail = picture(&mut controller, "review-detail-narrow");
    controller.leave_review();
    select_only_review_refusal(&mut controller);
    controller.start_review(RemovalMode::Zip, None);
    let empty = picture(&mut controller, "review-empty");
    controller.leave_review();
    clear_review_selection(&mut controller);
    check_named(&mut controller, "Shared prints");
    check_named(&mut controller, "Reference prints");
    until(&mut controller, |model| model.view.selection.count == 2);
    controller.start_review(RemovalMode::Recycle, None);
    let shared = picture(&mut controller, "review-shared");
    controller.start_review(RemovalMode::Zip, None);
    let shared_zip = picture(&mut controller, "review-shared-zip");
    let running = |scene, model: &Model, stop| {
        let mut model = model.clone();
        let review = model.review.as_mut().unwrap();
        review.work = Some(crate::review::ReviewWork {
            items: review.actions().saturating_sub(1).min(1),
            stop,
        });
        model.focus = Focus::Review(crate::review::ReviewControl::Cancel);
        model.view.selection = Default::default();
        (scene, model)
    };
    use crate::review::StopRequest::{Cancel, Close};
    vec![
        running("removal-running-bin", &shared.1, None),
        running("removal-running-zip", &zip.1, None),
        running("removal-stopping", &shared.1, Some(Cancel)),
        running("removal-closing", &shared.1, Some(Close)),
        recycle,
        zip,
        compact,
        detail,
        empty,
        preparing,
        shared,
        shared_zip,
    ]
}

fn follow_up_pictures(locale: Locale, base: &Model) -> Vec<(&'static str, Model)> {
    use crate::{chrome::Layout, gfx::Text, metrics::Dpi, review::Review, review::ReviewWork};
    use gigasift_app::Viewport;

    let dpi = Dpi::new(96);
    let mut measure = Text::new().unwrap();
    let id = base.review.as_ref().unwrap().id.unwrap();
    let mut pictures = Vec::new();
    for (scene, follow_up) in [
        ("final-free", FollowUp::FreeFromBin),
        ("final-delete", FollowUp::DeleteSetAside),
        ("final-delete-narrow", FollowUp::DeleteSetAside),
    ] {
        let mut model = base.clone();
        model.focus = Focus::Review(ReviewControl::Back);
        let details = follow_up_details(follow_up);
        let page = |limit| details.page(id, Viewport { first: 0, limit });
        let mut review = Review::new(ReviewKind::FollowUp(follow_up), model.focus, None);
        review.id = Some(id);
        review.receive(locale, page(0));
        review.behind = model.review.take().map(Box::new);
        model.review = Some(review);
        let layout = Layout::new(picture_size(scene, dpi), dpi, &model, &mut measure);
        let limit = layout.review.unwrap().limit;
        assert!(limit > 0);
        let review = model.review.as_mut().unwrap();
        review.resize(limit);
        review.receive(locale, page(limit));
        assert!(review.confirmable().is_some());
        pictures.push((scene, model));
    }
    let mut running = pictures[1].1.clone();
    running.review.as_mut().unwrap().work = Some(ReviewWork {
        items: 1,
        stop: None,
    });
    running.focus = Focus::Review(ReviewControl::Cancel);
    pictures.push(("final-running", running));
    let mut focused = pictures[1].1.clone();
    focused.focus = Focus::Review(ReviewControl::Confirm);
    pictures.push(("final-focus-confirm", focused));
    pictures
}

fn result_pictures(locale: Locale, base: &Model) -> Vec<(&'static str, Model)> {
    use crate::{chrome::Layout, gfx::Text, metrics::Dpi};
    use gigasift_actions::{Failure, NoBin, Skip, Status};
    use gigasift_app::{Viewport, removal::ResultMessage};

    let path = |name: &str| {
        vec![
            b"V:\\".to_vec(),
            b"Winter workshop".to_vec(),
            name.as_bytes().to_vec(),
        ]
    };
    let bin = |name| ResultItem::status(path(name), &Status::InBin);
    let all = RemovalResult {
        in_bin: 8192,
        completed: 2,
        rows: vec![bin("Contact sheets"), bin("Draft notes.txt")],
        ..RemovalResult::default()
    };
    let mut leftover = ResultItem::status(
        path("Catalog plates"),
        &Status::Skipped(Skip::Unreadable(Failure::InUse)),
    );
    leftover.temporary = Some(path("Catalog plates.zip.part"));
    let partial = RemovalResult {
        in_bin: 8192,
        completed: 1,
        undone: 3,
        journal_failed: true,
        journal: Some(ResultMessage::new(|locale| match locale {
            Locale::It => "Il registro non ha salvato l’esito di Contact sheets.".into(),
            Locale::En => "The journal did not save the result for Contact sheets.".into(),
        })),
        rows: vec![
            ResultItem::status(path("Project sketches"), &Status::SetAside(NoBin::Full)),
            ResultItem::status(path("Working notes.txt"), &Status::Skipped(Skip::Changed)),
            leftover,
            bin("Contact sheets"),
        ],
        ..RemovalResult::default()
    };
    let cancelled = RemovalResult {
        in_bin: 8192,
        completed: 1,
        undone: 2,
        cancelled: true,
        rows: vec![
            ResultItem::status(path("Workshop drafts"), &Status::Skipped(Skip::Cancelled)),
            ResultItem::status(path("Contact sheet.jpg"), &Status::NotReached),
            bin("Contact sheets"),
        ],
        ..RemovalResult::default()
    };
    let mut archive = ResultItem::status(
        path("Delivery prints"),
        &Status::Skipped(Skip::NoBin(NoBin::Full)),
    );
    archive.archive = Some("V:\\Winter workshop\\Delivery prints.zip".into());
    let mut zipped = bin("Workshop drafts");
    zipped.archive = Some("V:\\Winter workshop\\Workshop drafts.zip".into());
    let zip = RemovalResult {
        in_bin: 8192,
        completed: 1,
        undone: 1,
        written: 2048,
        rows: vec![archive, zipped],
        ..RemovalResult::default()
    };
    let offers = RemovalResult {
        can_free: 1,
        can_delete: 1,
        ..partial.clone()
    };
    let dpi = Dpi::new(96);
    let mut measure = Text::new().unwrap();
    [
        ("result-offers", &offers, Phase::Ready),
        ("result-offers-narrow", &offers, Phase::Ready),
        ("result-done", &all, Phase::Ready),
        ("result-partly-done", &partial, Phase::Ready),
        ("result-cancelled", &cancelled, Phase::Ready),
        ("result-zip", &zip, Phase::Ready),
        ("result-refresh-failed", &partial, Phase::Error),
        ("result-refreshing", &all, Phase::Refreshing),
        ("result-narrow", &zip, Phase::Error),
    ]
    .map(|(scene, report, phase)| {
        let mut model = base.clone();
        model.focus = Focus::Review(ReviewControl::Close);
        model.keyboard_focus = true;
        model.view.phase = phase;
        model.view.result_refreshing = phase == Phase::Refreshing;
        model.view.selection = Default::default();
        let review = model.review.as_mut().unwrap();
        let id = review.id.unwrap();
        let viewport = |limit| Viewport { first: 0, limit };
        review.receive_result(locale, report.page(id, locale, viewport(0)));
        let layout = Layout::new(picture_size(scene, dpi), dpi, &model, &mut measure);
        let limit = layout.review.unwrap().limit;
        assert!(limit > 0);
        let review = model.review.as_mut().unwrap();
        review.resize(limit);
        review.receive_result(locale, report.page(id, locale, viewport(limit)));
        (scene, model)
    })
    .into()
}

fn picture_scenes(locale: Locale) -> Vec<(&'static str, Model)> {
    let gate = Arc::new(AtomicBool::new(false));
    let mut controller = create(
        locale,
        Fixture {
            gate: Some(Arc::clone(&gate)),
            ..Fixture::default()
        },
    );
    until(&mut controller, |model| model.listed);
    controller.geometry(26, 7);
    let volumes = controller.model.clone();
    let mut restart = volumes.clone();
    restart.elevation = crate::ElevationState::Ready;
    controller.open(controller.model.volume_at(0).unwrap());
    until(&mut controller, |model| model.view.progress.is_some());
    let scanning = controller.model.clone();
    gate.store(true, Ordering::Release);
    until(&mut controller, |model| {
        model.folders() && model.pages.shown.is_some()
    });
    expand_studio(&mut controller);
    let folders = controller.model.clone();
    let revision = folders.pages.shown.as_ref().unwrap().revision;
    controller.sort(gigasift_app::SortColumn::Name);
    until(&mut controller, |model| {
        model.pages.shown.as_ref().unwrap().revision != revision
    });
    let sorted = controller.model.clone();
    controller.sort(gigasift_app::SortColumn::Allocated);
    let now = Instant::now();
    controller.edit("archive".into(), now);
    controller.search_tick(now + SEARCH_PAUSE);
    until(&mut controller, |model| {
        model.view.search.is_some_and(|search| !search.running)
            && model
                .pages
                .shown
                .as_ref()
                .is_some_and(|page| page.total == 2)
    });
    let search = controller.model.clone();
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    until(&mut controller, |model| model.view.phase == Phase::Error);
    let failed = controller.model.clone();

    let mut discard = discarding_controller(locale);
    open(&mut discard);
    discard.refresh(RefreshTrigger::Manual, Instant::now());
    until(&mut discard, |model| model.view.no_scan_to_show);
    let empty = discard.model;
    let mut many = create(
        locale,
        Fixture {
            many_drives: true,
            ..Fixture::default()
        },
    );
    until(&mut many, |model| model.listed);
    assert_eq!(many.model.volumes.total, 7);
    let mut notice = controller_in(locale);
    open(&mut notice);
    expand_studio(&mut notice);
    notice.refresh(RefreshTrigger::Manual, Instant::now());
    until(&mut notice, |model| model.view.phase == Phase::Error);
    let selection = selection_picture(locale);
    let reviews = review_pictures(locale);
    let base = &reviews
        .iter()
        .find(|(scene, _)| *scene == "review-recycle")
        .unwrap()
        .1;
    let results = result_pictures(locale, base);
    let journals = ["journal", "journal-narrow"].map(|scene| {
        let mut controller = create(locale, Fixture::default());
        until(&mut controller, |model| model.listed);
        controller.open_journal();
        let dpi = crate::metrics::Dpi::new(96);
        let mut measure = crate::gfx::Text::new().unwrap();
        until(&mut controller, |model| {
            let review = model.review.as_ref();
            review.is_some_and(|review| review.prepared())
        });
        let size = picture_size(scene, dpi);
        let layout = crate::chrome::Layout::new(size, dpi, &controller.model, &mut measure);
        show_review_rows(&mut controller, layout.review.unwrap().limit);
        (scene, controller.model)
    });
    let finals = follow_up_pictures(locale, &results[0].1);
    let mut scenes = [
        ("volumes", volumes.clone()),
        ("drives-restart", restart.clone()),
        ("drives-restart-narrow", restart.clone()),
        ("drives-choose-folder", volumes.clone()),
        ("focus-button", folders.clone()),
        ("sorted-name-ascending", sorted),
        ("tooltip", folders.clone()),
        ("hover-button", volumes.clone()),
        ("hover-drive", many.model.clone()),
        ("seven-drives", many.model),
        ("scanning", scanning),
        ("folders", folders.clone()),
        ("selection", selection.clone()),
        ("selection-narrow", selection),
        ("search", search.clone()),
        ("search-narrow", search),
        ("failed-refresh", failed),
        ("notice-full", notice.model),
        ("no-scan", empty),
        ("narrow", folders),
    ]
    .into_iter()
    .collect::<Vec<_>>();
    // One after the other: in a chain they would all lie on the stack at once.
    scenes.extend(reviews);
    scenes.extend(results);
    scenes.extend(finals);
    scenes.extend(journals);
    scenes.extend(suggestion_pictures(locale));
    scenes.extend(duplicate_pictures(locale));
    scenes.extend(programs_page::pictures(locale));
    scenes.extend(shrink_panel::pictures(locale));
    scenes.extend(advice_page::pictures(locale));
    scenes.extend(settings_pictures(locale));
    scenes
}

fn picture_size(scene: &str, dpi: crate::metrics::Dpi) -> (u32, u32) {
    let width = if scene.ends_with("narrow") {
        450.0
    } else if scene == "tooltip" {
        550.0
    } else {
        1000.0
    };
    let height = match scene {
        "review-compact-narrow" => 360.0,
        "result-narrow" => 450.0,
        _ => 670.0,
    };
    (dpi.pixels(width) as u32, dpi.pixels(height) as u32)
}

fn action_snapshot(model: &Model) -> Arc<crate::uia::AccessSnapshot> {
    let dpi = crate::metrics::Dpi::new(96);
    let size = (600, 450);
    let mut measure = crate::gfx::Text::new().unwrap();
    let layout = crate::chrome::Layout::new(size, dpi, model, &mut measure);
    Arc::new(accessible_picture(model, &layout, dpi, size))
}

fn accessible_picture(
    model: &Model,
    layout: &crate::chrome::Layout,
    dpi: crate::metrics::Dpi,
    size: (u32, u32),
) -> crate::uia::AccessSnapshot {
    use crate::uia::{AccessBounds, accessibility_snapshot};
    let (left, top) = (-390, 240);
    let bounds = AccessBounds {
        left,
        top,
        right: left + size.0 as i32,
        bottom: top + size.1 as i32,
    };
    let mut view = model.view.clone();
    view.page.clone_from(&model.pages.shown);
    view.current = model.current;
    accessibility_snapshot(
        view,
        layout.accessibility(model, dpi, (left, top), bounds, true, false),
    )
}

#[test]
fn review_starts_on_back_and_shows_every_disposition() {
    use crate::input::{InputIntent, Key};
    use crate::review::{ReviewControl, review_intent};
    use gigasift_app::removal::RemovalMode;

    let (mut controller, confirmations) = review_controller(false);
    controller.start_review(RemovalMode::Zip, None);
    assert_eq!(controller.model.focus, Focus::Review(ReviewControl::Back));
    ready_review(&mut controller);
    let review = controller.model.review.as_ref().unwrap();
    assert_eq!(review.scroll.total, 4);
    assert_eq!(review.actions(), 1);
    assert!(review.rows()[0].action.contains("verify"));
    assert!(review.rows()[1].action.contains("Included"));
    assert!(
        review.rows()[2..]
            .iter()
            .all(|row| row.action == "Stays where it is")
    );
    assert!(
        review.rows()[2..]
            .iter()
            .any(|row| row.detail.contains("protected"))
    );
    assert!(
        review.rows()[2..]
            .iter()
            .any(|row| row.detail.contains("only a folder"))
    );

    for key in [Key::Enter, Key::Escape] {
        assert_eq!(
            review_intent(key, controller.model.review_input().unwrap()),
            Some(InputIntent::Press(Focus::Review(ReviewControl::Back)))
        );
        controller.leave_review();
        assert_eq!(controller.model.view.selection.count, 3);
        assert_eq!(confirmations.load(Ordering::Acquire), 0);
        controller.start_review(RemovalMode::Zip, None);
        ready_review(&mut controller);
    }

    controller.leave_review();
    select_only_review_refusal(&mut controller);
    controller.start_review(RemovalMode::Zip, None);
    ready_review(&mut controller);
    let review = controller.model.review.as_ref().unwrap();
    assert_eq!(review.actions(), 0);
    assert!(review.confirmable().is_none());
    assert_eq!(confirmations.load(Ordering::Acquire), 0);
}

#[test]
fn unavailable_review_keeps_the_search_scroll_and_context_selection() {
    let mut controller = controller();
    open(&mut controller);
    let now = Instant::now();
    controller.edit("Sheet".into(), now);
    controller.search_tick(now + SEARCH_PAUSE);
    until(&mut controller, |model| {
        // The search can be over before its first page is here, with no rows to scroll yet.
        model.view.search.is_some_and(|search| !search.running) && model.pages.scroll.total > 20
    });
    controller.model.pages.scroll.move_to(20);
    controller.request_page();
    until(&mut controller, |model| {
        model
            .pages
            .shown
            .as_ref()
            .is_some_and(|page| page.first == 20)
    });
    let row = controller.model.pages.row(0).unwrap().key;
    assert_eq!(controller.model.view.selection.count, 0);
    controller.start_review(RemovalMode::Recycle, Some(row));
    assert!(
        controller
            .model
            .review
            .as_ref()
            .unwrap()
            .confirmable()
            .is_none()
    );
    until(&mut controller, |model| model.review.is_none());
    assert_eq!(
        controller.model.review_notice,
        Some(RemovalError::Unavailable)
    );
    assert_eq!(controller.model.pages.scroll.first, 20);
    assert_eq!(controller.model.search_text, "Sheet");
    assert!(controller.model.search_active);
    assert_eq!(controller.model.view.selection.count, 1);
    assert_eq!(
        controller.model.pages.row(0).unwrap().check,
        CheckState::Checked
    );
}

#[test]
fn leaving_preparation_allows_another_review_and_one_fake_confirmation() {
    let gate = Arc::new(AtomicBool::new(false));
    let (mut controller, confirmations) =
        review_fixture_controller(Locale::En, false, Some(Arc::clone(&gate)));
    controller.start_review(RemovalMode::Recycle, None);
    let pending = controller.model.review.as_ref().unwrap();
    assert!(!pending.prepared());
    let old = pending.id.unwrap();
    controller.leave_review();
    assert_eq!(controller.model.view.selection.count, 3);
    gate.store(true, Ordering::Release);
    controller.start_review(RemovalMode::Recycle, None);
    ready_review(&mut controller);
    let id = controller
        .model
        .review
        .as_ref()
        .unwrap()
        .confirmable()
        .unwrap();
    controller.confirm_review(old);
    assert_eq!(
        controller.model.review.as_ref().unwrap().confirmable(),
        Some(id)
    );
    controller.confirm_review(id);
    controller.confirm_review(id);
    until(&mut controller, |model| {
        model.showing_result() && model.view.selection.count == 0
    });
    assert_eq!(confirmations.load(Ordering::Acquire), 1);
}

#[test]
fn refresh_closes_the_review_and_runs_nothing() {
    let (mut controller, confirmations) = review_controller(false);
    controller.start_review(RemovalMode::Recycle, None);
    ready_review(&mut controller);
    let id = controller
        .model
        .review
        .as_ref()
        .unwrap()
        .confirmable()
        .unwrap();
    controller.command(Command::Refresh);
    assert!(controller.model.review.is_none());
    controller.confirm_review(id);
    until(&mut controller, |model| model.view.phase == Phase::Error);
    assert!(controller.model.review.is_none());
    assert_eq!(controller.model.view.selection.count, 0);
    assert_eq!(confirmations.load(Ordering::Acquire), 0);
}

#[test]
fn action_progress_announces_cancel_once() {
    use crate::input::{InputIntent, Key};
    use crate::review::{ReviewControl, review_intent};

    let (mut controller, _) = review_controller(true);
    controller.start_review(RemovalMode::Recycle, None);
    ready_review(&mut controller);
    let review = controller.model.review.as_mut().unwrap();
    review.work = Some(Default::default());
    controller.model.focus = Focus::Review(ReviewControl::Cancel);
    let intent =
        |controller: &Controller, key| review_intent(key, controller.model.review_input().unwrap());
    for key in [Key::Enter, Key::Space, Key::Escape] {
        assert_eq!(
            intent(&controller, key),
            Some(InputIntent::Press(Focus::Review(ReviewControl::Cancel)))
        );
    }
    let mut access = crate::uia::Events::default();
    let now = Instant::now();
    let snapshot = |controller: &Controller| action_snapshot(&controller.model);
    let first = snapshot(&controller);
    assert_eq!(
        first.focused,
        Some(crate::uia::AccessId::Control(Focus::Review(
            ReviewControl::Cancel
        )))
    );
    assert_eq!(
        first
            .node(crate::uia::AccessId::RemovalProgress)
            .unwrap()
            .kind,
        crate::uia::AccessKind::Progress
    );
    access.start(first, now);
    let mut progress = 0;
    for (index, ms) in [100, 200, 300, 1000, 1100].into_iter().enumerate() {
        controller
            .model
            .review
            .as_mut()
            .unwrap()
            .work
            .as_mut()
            .unwrap()
            .items = index as u64 + 1;
        if access
            .observe(Some(snapshot(&controller)), now + Duration::from_millis(ms))
            .progress
        {
            progress += 1;
        }
    }
    assert_eq!(progress, 1);
    controller.cancel();
    let stopping = access.observe(
        Some(snapshot(&controller)),
        now + Duration::from_millis(1100),
    );
    assert!(stopping.message.as_deref().unwrap().contains("Stopping"));
    let repeated = [Key::Enter, Key::Space, Key::Escape]
        .into_iter()
        .filter_map(|key| intent(&controller, key))
        .count();
    assert_eq!(repeated, 0);
    assert!(
        access
            .observe(Some(snapshot(&controller)), now + Duration::from_secs(2))
            .message
            .is_none()
    );
}

#[test]
fn closing_cancels_the_action_and_waits_for_the_workers_result() {
    let gate = Arc::new(AtomicBool::new(false));
    let mut controller = create(
        Locale::En,
        Fixture {
            removal: Some(ReviewFixture {
                action_gate: Some(Arc::clone(&gate)),
                ..ReviewFixture::default()
            }),
            ..Fixture::default()
        },
    );
    open(&mut controller);
    check_named(&mut controller, LONG_FOLDER);
    until(&mut controller, |model| model.view.selection.count == 1);
    controller.start_review(RemovalMode::Recycle, None);
    ready_review(&mut controller);
    let id = controller
        .model
        .review
        .as_ref()
        .unwrap()
        .confirmable()
        .unwrap();
    controller.confirm_review(id);
    until(&mut controller, |model| {
        model
            .review
            .as_ref()
            .and_then(|review| review.work)
            .is_some_and(|work| work.items == 1)
    });
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    controller.back();
    controller.open(controller.model.view.target.clone().unwrap());
    controller.start_review(RemovalMode::Zip, None);
    assert_eq!(controller.model.review.as_ref().unwrap().id, Some(id));
    let waits = controller.close_when_stopped();
    let still_running = controller.model.removing();
    gate.store(true, Ordering::Release);
    assert!(waits && still_running && controller.model.closing);
    until(&mut controller, |model| !model.removing());
    assert_eq!(controller.model.view.selection.count, 0);
    let result = controller.model.review.as_ref().unwrap();
    assert_eq!(result.title(Locale::En), "Operation cancelled");
}

#[test]
fn an_action_that_fails_after_confirmation_leaves_no_checks() {
    action_that_fails_after_confirmation_leaves_no_checks(false, RemovalError::Unavailable);
}

#[test]
fn an_action_that_panics_after_confirmation_leaves_no_checks() {
    action_that_fails_after_confirmation_leaves_no_checks(true, RemovalError::Failed);
}

fn action_that_fails_after_confirmation_leaves_no_checks(panic: bool, error: RemovalError) {
    let mut controller = create(
        Locale::En,
        Fixture {
            removal: Some(ReviewFixture {
                fail_after_confirmation: !panic,
                panic_after_confirmation: panic,
                ..ReviewFixture::default()
            }),
            ..Fixture::default()
        },
    );
    open(&mut controller);
    check_named(&mut controller, LONG_FOLDER);
    until(&mut controller, |model| model.view.selection.count == 1);
    controller.start_review(RemovalMode::Recycle, None);
    ready_review(&mut controller);
    let id = controller
        .model
        .review
        .as_ref()
        .unwrap()
        .confirmable()
        .unwrap();
    controller.confirm_review(id);
    until(&mut controller, Model::showing_result);
    assert_eq!(controller.model.view.selection.count, 0);
    let result = controller.model.review.as_ref().unwrap();
    assert_eq!(result.title(Locale::En), "Operation failed");
    assert!(
        result
            .notice(Locale::En)
            .contains(&text(Locale::En, TextKey::ReviewError(error)))
    );
}

#[test]
fn review_accessibility_reads_the_last_row_and_safe_full_path() {
    use crate::{
        chrome::Layout,
        gfx::Text,
        metrics::Dpi,
        review::ReviewControl,
        uia::{AccessAction, AccessId, accessibility_intent},
    };
    use gigasift_app::{RowMove, removal::RemovalMode};

    let (mut controller, _) = review_controller(true);
    controller.start_review(RemovalMode::Recycle, None);
    ready_review(&mut controller);
    assert_eq!(controller.model.review.as_ref().unwrap().rows().len(), 24);
    controller.model.focus = Focus::Review(ReviewControl::List);
    controller.move_review(RowMove::End);
    assert!(
        controller
            .model
            .review
            .as_ref()
            .unwrap()
            .confirmable()
            .is_none()
    );
    ready_review(&mut controller);
    let dpi = Dpi::new(96);
    let size = (1000, 2400);
    let mut measure = Text::new().unwrap();
    let snapshot = |model: &Model, measure: &mut Text| {
        let layout = Layout::new(size, dpi, model, measure);
        accessible_picture(model, &layout, dpi, size)
    };
    let before = snapshot(&controller.model, &mut measure);
    let row = before.node(before.focused.unwrap()).unwrap();
    assert_eq!((row.position, before.total), (257, 257));
    for label in [&row.name, &row.detail] {
        assert!(label.contains("a<U+202E>b"), "{label}");
        assert_eq!(label.matches('\u{202e}').count(), 0);
    }
    let confirm = before
        .nodes
        .iter()
        .find_map(|node| match node.id {
            AccessId::ReviewConfirm(_) => Some(node.id),
            _ => None,
        })
        .unwrap();
    assert!(accessibility_intent(&before, AccessAction::Invoke(confirm)).is_some());
    controller.start_review(RemovalMode::Zip, None);
    for ready in [false, true] {
        if ready {
            ready_review(&mut controller);
        }
        let after = snapshot(&controller.model, &mut measure);
        assert!(accessibility_intent(&after, AccessAction::Invoke(confirm)).is_none());
    }
}

#[test]
fn the_journal_opens_by_button_and_gives_the_focus_back() {
    use crate::{
        input::{InputIntent, Key},
        review::review_intent,
        uia::{AccessAction, AccessId, accessibility_intent},
    };

    let mut controller = create(Locale::En, Fixture::default());
    until(&mut controller, |model| model.listed);
    let button = Focus::Journal;
    let snapshot = action_snapshot(&controller.model);
    let node = AccessId::Control(button);
    assert_eq!(snapshot.node(node).unwrap().name, "Operations journal");
    assert_eq!(
        accessibility_intent(&snapshot, AccessAction::Invoke(node)),
        Some(InputIntent::Press(button))
    );
    controller.model.focus = button;
    controller.open_journal();
    assert_eq!(controller.model.focus, Focus::Review(ReviewControl::Close));
    ready_review(&mut controller);
    let review = controller.model.review.as_ref().unwrap();
    assert_eq!((review.scroll.total, review.rows().len()), (5, 5));
    assert_eq!(review.rows()[0].name, "Contact<U+202E>sheets");
    assert!(review.rows()[0].action.contains("Outcome not recorded"));
    assert!(review.confirmable().is_none());
    let snapshot = action_snapshot(&controller.model);
    assert!(
        snapshot
            .notices
            .contains("1 line of the journal is damaged")
    );

    // Nothing behind it changes while it is open.
    controller.open(controller.model.volume_at(0).unwrap());
    assert!(controller.model.choose);
    for key in [Key::Escape, Key::Enter, Key::AltLeft] {
        assert_eq!(
            review_intent(key, controller.model.review_input().unwrap()),
            Some(InputIntent::Press(Focus::Review(ReviewControl::Close)))
        );
    }
    controller.close_result(Instant::now());
    assert!(controller.model.review.is_none());
    assert_eq!(controller.model.focus, button);
    open(&mut controller);
    assert!(controller.model.can_open_journal());
}

#[test]
fn permanent_prompts_focus_the_safe_button() {
    use crate::{
        input::{InputIntent, Key},
        review::review_intent,
        uia::{AccessAction, AccessId, accessibility_intent},
    };

    let followed = Arc::new(Mutex::new(Vec::new()));
    let mut controller = create(
        Locale::En,
        Fixture {
            wide_rows: Some(3),
            refresh_works: true,
            removal: Some(ReviewFixture {
                result_rows: true,
                followed: Arc::clone(&followed),
                ..ReviewFixture::default()
            }),
            ..Fixture::default()
        },
    );
    open(&mut controller);
    let row = controller.model.pages.row(0).unwrap().key;
    controller.command(Command::ToggleChecked {
        row,
        make_current: false,
    });
    until(&mut controller, |model| model.view.selection.count == 1);
    controller.start_review(RemovalMode::Recycle, None);
    ready_review(&mut controller);
    let result = controller.model.review.as_ref().unwrap().id.unwrap();
    controller.confirm_review(result);
    let mut expired = Vec::new();
    for follow_up in [FollowUp::DeleteSetAside, FollowUp::FreeFromBin] {
        until(&mut controller, |model| {
            model.showing_result() && model.can_follow_up(follow_up)
        });
        let button = Focus::Review(ReviewControl::FollowUp(follow_up));
        // The key that opened the last list, still held, opens nothing from the result.
        assert_eq!(controller.model.focus, Focus::Review(ReviewControl::Close));
        controller.model.focus = button;
        let intent = review_intent(Key::Enter, controller.model.review_input().unwrap());
        assert_eq!(intent, Some(InputIntent::Press(button)));
        assert!(!intent.unwrap().accepts_repeat());
        controller.start_follow_up(follow_up);
        ready_review(&mut controller);

        let id = controller.model.review.as_ref().unwrap().confirmable();
        let id = id.unwrap();
        assert_ne!(id, result);
        assert_eq!(controller.model.focus, Focus::Review(ReviewControl::Back));
        for key in [Key::Enter, Key::Space, Key::Escape, Key::AltLeft] {
            assert_eq!(
                review_intent(key, controller.model.review_input().unwrap()),
                Some(InputIntent::Press(Focus::Review(ReviewControl::Back)))
            );
        }
        controller.model.focus = Focus::Review(ReviewControl::Confirm);
        let confirm = review_intent(Key::Enter, controller.model.review_input().unwrap());
        assert_eq!(confirm, Some(InputIntent::ConfirmReview(id)));
        assert!(!confirm.unwrap().accepts_repeat());
        let snapshot = action_snapshot(&controller.model);
        for &old in &expired {
            let action = AccessAction::Invoke(AccessId::ReviewConfirm(old));
            assert_eq!(accessibility_intent(&snapshot, action), None);
        }

        // Refreshing waits for the result to be closed, and going back finds it again.
        controller.refresh(crate::model::RefreshTrigger::Manual, Instant::now());
        controller.leave_review();
        assert!(controller.model.showing_result());
        assert_eq!(controller.model.focus, button);
        controller.confirm_review(id);
        expired.push(id);

        controller.start_follow_up(follow_up);
        ready_review(&mut controller);
        controller.confirm_review(id);
        assert!(!controller.model.removing());
        let id = controller.model.review.as_ref().unwrap().id.unwrap();
        controller.confirm_review(id);
        assert!(controller.model.removing());
        expired.push(id);
        until(&mut controller, Model::showing_result);
        let count = followed.lock().unwrap().len();
        assert_eq!(followed.lock().unwrap()[count - 1], follow_up);
        assert_eq!(count, expired.len() / 2);
        assert!(!controller.model.can_follow_up(follow_up));
        assert_eq!(controller.model.review.as_ref().unwrap().id, Some(result));
        ready_review(&mut controller);
    }
    controller.close_result(Instant::now());
    assert!(controller.model.review.is_none());
}

#[test]
fn result_stays_readable_during_refresh_and_announces_once() {
    use crate::{
        chrome::Layout,
        gfx::Text,
        input::{InputIntent, Key},
        metrics::Dpi,
        review::review_intent,
        uia::{AccessAction, AccessId, accessibility_intent},
    };

    let gate = Arc::new(AtomicBool::new(false));
    let mut controller = create(
        Locale::En,
        Fixture {
            wide_rows: Some(257),
            refresh_gate: Some(Arc::clone(&gate)),
            removal: Some(ReviewFixture {
                result_rows: true,
                ..ReviewFixture::default()
            }),
            ..Fixture::default()
        },
    );
    open(&mut controller);
    let row = controller.model.pages.row(0).unwrap().key;
    controller.command(Command::ToggleChecked {
        row,
        make_current: false,
    });
    until(&mut controller, |model| model.view.selection.count == 1);
    let return_focus = controller.model.focus;
    controller.start_review(RemovalMode::Recycle, None);
    ready_review(&mut controller);
    let id = controller
        .model
        .review
        .as_ref()
        .unwrap()
        .confirmable()
        .unwrap();
    let now = Instant::now();
    let mut events = crate::uia::Events::default();
    events.start(action_snapshot(&controller.model), now);
    controller.confirm_review(id);
    until(&mut controller, Model::showing_result);
    assert!(controller.model.view.result_refreshing);
    assert_eq!(controller.model.focus, Focus::Review(ReviewControl::Close));
    let initial = action_snapshot(&controller.model);
    assert_eq!(initial.focused, Some(AccessId::ResultClose(id)));
    let announcement = events.observe(Some(initial), now).message.unwrap();
    assert_eq!(announcement.matches("Operation partly complete").count(), 1);
    assert!(announcement.contains("Refreshing the list"));
    for key in [Key::Enter, Key::Escape, Key::AltLeft] {
        let intent = review_intent(key, controller.model.review_input().unwrap()).unwrap();
        assert_eq!(
            intent,
            InputIntent::Press(Focus::Review(ReviewControl::Close))
        );
        assert!(!intent.accepts_repeat());
    }

    controller.model.focus = Focus::Review(ReviewControl::List);
    controller.move_review(RowMove::End);
    ready_review(&mut controller);
    let dpi = Dpi::new(96);
    let size = (1000, 2430);
    let layout = Layout::new(size, dpi, &controller.model, &mut Text::new().unwrap());
    let snapshot = Arc::new(accessible_picture(&controller.model, &layout, dpi, size));
    let row = snapshot.node(AccessId::ResultRow(id, 256)).unwrap();
    assert_eq!((row.position, snapshot.total), (257, 257));
    assert!(row.name.contains("a<U+202E>b") && !row.name.contains('\u{202e}'));
    let help = layout
        .review
        .unwrap()
        .help(controller.model.review.as_ref().unwrap(), 256)
        .unwrap();
    assert!(help.message.contains("a<U+202E>b"));
    assert!(events.observe(Some(snapshot), now).message.is_none());
    gate.store(true, Ordering::Release);
    until(&mut controller, |model| model.view.phase == Phase::Error);
    let snapshot = action_snapshot(&controller.model);
    assert_eq!(
        accessibility_intent(&snapshot, AccessAction::Invoke(AccessId::ResultClose(id))),
        Some(InputIntent::Press(Focus::Review(ReviewControl::Close)))
    );
    assert!(
        events
            .observe(Some(snapshot), now)
            .message
            .unwrap()
            .contains("out of date")
    );
    controller.close_result(now);
    assert_eq!(controller.model.focus, return_focus);
    assert!(controller.model.outdated());
    assert_eq!(controller.model.view.selection.count, 0);
    assert!(!controller.model.can_use_rows());
}

#[test]
fn search_and_folders_share_the_same_check_state() {
    use crate::{
        chrome::Layout,
        gfx::Text,
        input::{Key, key_intent, row_command},
        metrics::{Dpi, Point},
    };
    use gigasift_app::CheckState;

    let mut controller = controller();
    open(&mut controller);
    controller.command(Command::Search {
        query: "Studio".into(),
    });
    until(&mut controller, |model| {
        model.search_active && !model.waiting_query && model.current.is_some()
    });
    let row = controller.model.current.unwrap();
    let space = Command::ToggleChecked {
        row,
        make_current: false,
    };
    let click = Command::ToggleChecked {
        row,
        make_current: true,
    };
    let layout = Layout::new(
        (850, 580),
        Dpi::new(96),
        &controller.model,
        &mut Text::new().unwrap(),
    );
    let checkbox = layout.grid.checkbox(0);
    let point = Point {
        x: checkbox.left - 4.0,
        y: checkbox.top - 2.0,
    };
    assert_eq!(
        key_intent(Key::Space, controller.model.input_state()).and_then(row_command),
        Some(space.clone())
    );
    assert_eq!(
        layout
            .grid
            .row_intent(&controller.model, point, false)
            .and_then(row_command),
        Some(click.clone())
    );
    assert_eq!(layout.grid.row_intent(&controller.model, point, true), None);

    controller.command(space);
    until(&mut controller, |model| model.view.selection.count == 1);
    assert_eq!(
        controller.model.pages.row(0).unwrap().check,
        CheckState::Checked
    );
    controller.command(click.clone());
    until(&mut controller, |model| model.view.selection.count == 0);
    controller.command(click);
    until(&mut controller, |model| model.view.selection.count == 1);
    controller.clear_search();
    until(&mut controller, |model| !model.waiting_query);
    let folder = controller.model.pages.row(0).unwrap();
    assert_eq!(
        (folder.key, &folder.check, folder.open),
        (row, &CheckState::Checked, false)
    );
    assert_eq!(controller.model.view.selection.count, 1);
}

#[test]
fn the_accessibility_tree_follows_tab_order_on_all_picture_screens() {
    use crate::{chrome::Layout, gfx::Text, metrics::Dpi};

    let mut measure = Text::new().unwrap();
    for locale in [Locale::It, Locale::En] {
        for (scene, model) in picture_scenes(locale) {
            for dpi in [Dpi::new(96), Dpi::new(144)] {
                let size = picture_size(scene, dpi);
                let layout = Layout::new(size, dpi, &model, &mut measure);
                let snapshot = accessible_picture(&model, &layout, dpi, size);
                let controls: Vec<_> = snapshot
                    .nodes
                    .iter()
                    .filter(|node| node.enabled)
                    .filter_map(|node| node.tab)
                    .collect();
                assert_eq!(
                    controls,
                    layout.focus_order(&model),
                    "{scene} {locale:?} {dpi:?}"
                );
            }
        }
    }
}

#[test]
fn every_picture_control_has_a_localized_name() {
    use crate::{chrome::Layout, gfx::Text, input::Focus, metrics::Dpi, uia::AccessId};
    use gigasift_app::text::{TextKey, text};

    let mut measure = Text::new().unwrap();
    for locale in [Locale::It, Locale::En] {
        for (scene, model) in picture_scenes(locale) {
            let dpi = Dpi::new(96);
            let size = picture_size(scene, dpi);
            let layout = Layout::new(size, dpi, &model, &mut measure);
            let snapshot = accessible_picture(&model, &layout, dpi, size);
            assert!(snapshot.nodes.len() > 2, "{scene}");
            for node in &snapshot.nodes {
                assert!(
                    !node.name.trim().is_empty(),
                    "{scene} {locale:?} {:?}",
                    node.id
                );
            }
            for (id, key) in [
                (AccessId::Root, TextKey::AppName),
                (AccessId::Control(Focus::Search), TextKey::Search),
                (
                    AccessId::Control(Focus::ChooseFolder),
                    TextKey::ChooseFolder,
                ),
                (AccessId::Control(Focus::Restart), TextKey::RestartAsAdmin),
            ] {
                if let Some(node) = snapshot.node(id) {
                    assert_eq!(node.name, text(locale, key), "{scene} {locale:?}");
                }
            }
        }
    }
}

#[test]
fn accessible_bounds_and_mouse_hits_use_screen_pixels_at_both_dpis() {
    use crate::{
        chrome::{Hit, Layout},
        gfx::Text,
        input::Focus,
        metrics::{Dpi, Point},
        uia::{AccessId, AccessKind},
    };

    let mut controller = controller();
    open(&mut controller);
    let mut measure = Text::new().unwrap();
    for (dpi, height) in [(Dpi::new(96), 24), (Dpi::new(144), 36)] {
        let size = picture_size("folders", dpi);
        let model = &controller.model;
        let layout = Layout::new(size, dpi, model, &mut measure);
        let snapshot = accessible_picture(model, &layout, dpi, size);
        let row = snapshot
            .nodes
            .iter()
            .find(|node| node.kind == AccessKind::Row)
            .unwrap();
        assert_eq!(row.bounds.top, 240 + dpi.pixels(layout.grid.body.top));
        assert_eq!(row.bounds.left, -390 + dpi.pixels(layout.grid.body.left));
        assert_eq!(row.bounds.bottom - row.bounds.top, height);
        let center = |node: &crate::uia::AccessNode| (node.bounds.left + 5, node.bounds.top + 5);
        let hit = |x, y| snapshot.hit(f64::from(x), f64::from(y));
        let (x, y) = center(row);
        assert_eq!(hit(x, y), Some(row.id));
        assert_eq!(
            layout.grid.slot_at(Point {
                x: dpi.dips(x + 390),
                y: dpi.dips(y - 240)
            }),
            Some(0)
        );
        let header = snapshot
            .node(AccessId::Control(Focus::Header(
                gigasift_app::SortColumn::Name,
            )))
            .unwrap();
        let (x, y) = center(header);
        assert!(snapshot.node(row.parent).unwrap().bounds.top >= header.bounds.bottom);
        assert_eq!(hit(x, y), Some(header.id));
        assert!(
            layout.hit(
                model,
                Point {
                    x: dpi.dips(x + 390),
                    y: dpi.dips(y - 240)
                }
            ) == Some(Hit::Header(gigasift_app::SortColumn::Name))
        );
    }
}

#[test]
fn accessible_rows_use_spelled_names_and_keep_identity_across_a_cancelled_refresh() {
    use crate::{chrome::Layout, gfx::Text, input::InputIntent, metrics::Dpi, uia::*};

    let mut controller = create(
        Locale::En,
        Fixture {
            cancel_refresh: true,
            ..Default::default()
        },
    );
    open(&mut controller);
    let key = controller
        .model
        .pages
        .shown
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .find(|row| row.cells.name == "Safe<U+202E>name")
        .unwrap()
        .key;
    let dpi = Dpi::new(96);
    let size = picture_size("folders", dpi);
    let mut measure = Text::new().unwrap();
    let project = |model: &Model, measure: &mut Text| {
        let layout = Layout::new(size, dpi, model, measure);
        accessible_picture(model, &layout, dpi, size)
    };
    let before = project(&controller.model, &mut measure);
    let name = |snapshot: &AccessSnapshot| {
        snapshot
            .nodes
            .iter()
            .find(|node| node.name.starts_with("Safe"))
            .unwrap()
            .id
    };
    let id = name(&before);
    let session = controller.model.view.session;
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    until(&mut controller, |model| {
        model.view.session > session && !model.refreshing
    });
    let after = project(&controller.model, &mut measure);
    assert_eq!(name(&after), id);
    assert_eq!(
        accessibility_intent(&after, AccessAction::Menu(id)),
        Some(InputIntent::RowMenu(Some(key)))
    );
    let row = after.node(id).unwrap();
    assert!(row.name.starts_with("Safe<U+202E>name, "));
    assert!(!row.name.contains('\u{202e}'));
    controller.back();
    open(&mut controller);
    let reopened = project(&controller.model, &mut measure);
    assert_ne!(name(&reopened), id);
    assert_eq!(
        accessibility_intent(&reopened, AccessAction::Menu(id)),
        None
    );
}

#[test]
fn accessibility_exposes_only_the_viewport_and_can_scroll_to_the_end() {
    use crate::{chrome::Layout, gfx::Text, input::InputIntent, metrics::Dpi, uia::*};

    let mut controller = wide_controller(300_001);
    open(&mut controller);
    let dpi = Dpi::new(96);
    let mut measure = Text::new().unwrap();
    let size = (640..=880)
        .map(|height| (1100, height))
        .find(|&size| {
            Layout::new(size, dpi, &controller.model, &mut measure)
                .grid
                .limit
                == 24
        })
        .unwrap();
    let layout = Layout::for_controller(size, dpi, &mut controller, &mut measure);
    until(&mut controller, |model| {
        model.pages.shown.as_ref().unwrap().rows.len() == 24
    });
    let snapshot = accessible_picture(&controller.model, &layout, dpi, size);
    assert_eq!(snapshot.total, 300_001);
    let rows: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|node| node.kind == AccessKind::Row)
        .collect();
    assert_eq!(rows.len(), 24);
    assert_eq!(rows[11].position, 12);
    assert_eq!(snapshot.focused, Some(rows[0].id));
    assert_eq!(
        accessibility_intent(&snapshot, AccessAction::Scroll(rows[0].parent, 100.0)),
        Some(InputIntent::ScrollTo(299_977)),
    );
    controller.command(Command::Navigate(gigasift_app::RowMove::End));
    until(&mut controller, |model| {
        model.pages.shown.as_ref().unwrap().first == 299_977
    });
    let snapshot = accessible_picture(&controller.model, &layout, dpi, size);
    let last = snapshot
        .nodes
        .iter()
        .rfind(|node| node.kind == AccessKind::Row)
        .unwrap();
    assert_eq!(last.position, 300_001);
}

#[test]
fn found_rows_include_the_displayed_folder_and_only_spoken_cells() {
    use crate::{chrome::Layout, gfx::Text, metrics::Dpi, uia::*};
    use gigasift_app::text::{TextKey, text};

    let mut measure = Text::new().unwrap();
    let dpi = Dpi::new(96);
    let size = picture_size("search", dpi);
    for locale in [Locale::En, Locale::It] {
        let (_, model) = picture_scenes(locale)
            .into_iter()
            .find(|(scene, _)| *scene == "search")
            .unwrap();
        let layout = Layout::new(size, dpi, &model, &mut measure);
        let snapshot = accessible_picture(&model, &layout, dpi, size);
        let page = model.pages.shown.as_ref().unwrap();
        assert_eq!(page.total, 2);
        let rows: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|node| node.kind == AccessKind::Row)
            .collect();
        assert_eq!(rows.len(), 2);
        for (row, node) in page.rows.iter().zip(rows) {
            assert_eq!(
                node.name,
                format!(
                    "{}, {} {}, {} {}, {} {}, {} {}, {}",
                    row.cells.name,
                    text(locale, TextKey::Allocated),
                    row.cells.allocated,
                    text(locale, TextKey::Share),
                    row.cells.share,
                    text(locale, TextKey::Files),
                    row.cells.files,
                    text(locale, TextKey::Modified),
                    row.cells.modified,
                    row.folder_path.as_ref().unwrap(),
                )
            );
        }
    }
}

#[test]
fn accessible_drive_ranks_and_identity_survive_scrolling() {
    use crate::{chrome::Layout, gfx::Text, metrics::Dpi, uia::*};

    let mut controller = create(
        Locale::En,
        Fixture {
            many_drives: true,
            ..Default::default()
        },
    );
    until(&mut controller, |model| model.listed);
    let model = &mut controller.model;
    model.view.volumes.skipped.push(SkippedVolume {
        root: "X:".into(),
        reason: VolumeSkipReason::Locked,
    });
    model.volumes.total = 8;
    let dpi = Dpi::new(96);
    let size = picture_size("volumes", dpi);
    let layout = Layout::new(size, dpi, model, &mut Text::new().unwrap());
    assert!(layout.volume_limit >= 2);
    model.volumes.first = 7 - u64::from(layout.volume_limit);
    let before = accessible_picture(model, &layout, dpi, size);
    model.volumes.first += 1;
    let after = accessible_picture(model, &layout, dpi, size);
    let find = |snapshot: &AccessSnapshot, prefix: &str| {
        let node = snapshot
            .nodes
            .iter()
            .find(|node| node.name.starts_with(prefix))
            .unwrap();
        (node.id, node.position)
    };
    assert_eq!(find(&before, "W:").0, find(&after, "W:").0);
    assert_ne!(find(&before, "W:").0, find(&after, "X:").0);
    assert_eq!(find(&after, "W:").1, 7);
    assert_eq!(find(&after, "X:").1, 8);
    assert_eq!(after.total, 8);
}

#[test]
#[ignore = "measures off-screen frames in release"]
fn scrolling_frame_time() {
    use crate::chrome::{self, Layout};
    use crate::gfx::{Graphics, Text};
    use crate::metrics::Dpi;
    use crate::theme::{Color, Theme};
    use gigasift_app::{Page, SortColumn, text::format_size};
    use windows::Win32::{Foundation::HWND, Graphics::Gdi::GdiFlush};

    if cfg!(debug_assertions)
        || std::env::var_os("CI").is_some()
        || std::env::var_os("GITHUB_ACTIONS").is_some()
    {
        return;
    }
    let mut controller = wide_controller(300_000);
    open(&mut controller);
    fn shown(model: &Model) -> &Page {
        model.pages.shown.as_ref().unwrap()
    }
    let (dpi, mut text, size) = (Dpi::new(144), Text::new().unwrap(), (1650, 2565));
    let layout = Layout::for_controller(size, dpi, &mut controller, &mut text);
    assert_eq!(layout.grid.limit, 64);
    until(&mut controller, |model| shown(model).rows.len() == 64);
    let mut gfx = Graphics::new(HWND::default(), size, dpi).unwrap();
    let theme = Theme::build(false, Color::rgb(0x0067c0), true, None);
    let mut frame = |controller: &mut Controller| {
        // Give the visible rows the variety of an archive with both files and folders.
        for row in &mut controller.model.pages.shown.as_mut().unwrap().rows {
            let rank = u64::from(row.key.parts().1);
            row.allocated = (1 + rank * 131 % 300_000) * 4096;
            row.is_directory = rank % 4 != 0;
            row.expandable = row.is_directory;
            row.files = if row.is_directory {
                2 + rank * 13 % 997
            } else {
                1
            };
            row.cells.allocated = format_size(Locale::En, row.allocated);
            row.cells.files = row.files.to_string();
            let (minutes, days) = (rank % 1440, rank / 1440);
            let (month, day, hour, minute) =
                (1 + days / 28, 1 + days % 28, minutes / 60, minutes % 60);
            row.cells.modified = format!("2020-{month:02}-{day:02} {hour:02}:{minute:02}");
        }
        let start = Instant::now();
        let layout = Layout::for_controller(size, dpi, controller, &mut text);
        let model = controller.model.clone();
        chrome::paint(&mut gfx, &layout, &model, theme, false, Default::default()).unwrap();
        // SAFETY: Flush only affects this thread's GDI batch.
        assert!(unsafe { GdiFlush() }.as_bool());
        start.elapsed().as_secs_f64() * 1000.0
    };
    frame(&mut controller);
    let mut times = Vec::new();
    for sample in 0..1000 {
        let first = 300_000 - 64 - sample * 271;
        assert!(controller.model.pages.scroll.move_to(first));
        controller.request_page();
        until(&mut controller, |model| shown(model).first == first);
        times.push(frame(&mut controller));
    }
    controller.sort(SortColumn::Name);
    until(&mut controller, |model| {
        shown(model).sort.column == SortColumn::Name
    });
    let reordered = frame(&mut controller);
    times.sort_unstable_by(f64::total_cmp);
    let p = [499, 949, 989].map(|index| times[index]);
    println!("Frame p50/p95/p99 {p:.3?} ms, reordered frame {reordered:.3} ms at 144 DPI");
    if std::env::var_os("GIGASIFT_MEASURE").is_some() {
        assert!(p[1] <= 16.7, "frame p95 {:.3} ms exceeds 16.7 ms", p[1]);
    }

    // The other pages, with the text of the current row laid out at each frame.
    let mut suggestions = suggestions_controller(Locale::En, Duration::ZERO);
    found(&mut suggestions, (900, 500));
    let mut duplicates = duplicates_controller(Locale::En, Duration::ZERO);
    let (id, _) = found_duplicates(&mut duplicates);
    for rank in [5, 4, 1] {
        open_group(&mut duplicates, id, rank);
    }
    let programs = programs_page::listed(Locale::En);
    let size = (1650, 1000);
    for (name, mut controller) in [
        ("Suggestions", suggestions),
        ("Duplicates", duplicates),
        ("Programs", programs),
    ] {
        let mut gfx = Graphics::new(HWND::default(), size, dpi).unwrap();
        let mut times = Vec::new();
        for sample in 0..1000 {
            controller.move_side(if sample % 24 < 12 {
                gigasift_app::RowMove::Down
            } else {
                gigasift_app::RowMove::Up
            });
            let there = |model: &Model| {
                let first = match model.shown_tab() {
                    Tab::Suggestions => model.suggestion_page().unwrap().first,
                    // All of them are always there.
                    Tab::Programs => return true,
                    _ => model.duplicates_page().unwrap().first,
                };
                first == model.side_scroll().unwrap().first
            };
            while !there(&controller.model) {
                // The layout asks again, as it does in the window after each answer.
                controller.events(Instant::now());
                Layout::for_controller(size, dpi, &mut controller, &mut text);
                thread::yield_now();
            }
            let start = Instant::now();
            let layout = Layout::for_controller(size, dpi, &mut controller, &mut text);
            assert!(layout.side.is_some());
            let pointer = Default::default();
            chrome::paint(&mut gfx, &layout, &controller.model, theme, false, pointer).unwrap();
            // SAFETY: Flush only affects this thread's GDI batch.
            assert!(unsafe { GdiFlush() }.as_bool());
            times.push(start.elapsed().as_secs_f64() * 1000.0);
            controller.events(Instant::now());
        }
        times.sort_unstable_by(f64::total_cmp);
        let p = [499, 949, 989].map(|index| times[index]);
        println!("{name} frame p50/p95/p99 {p:.3?} ms at 144 DPI");
        if std::env::var_os("GIGASIFT_MEASURE").is_some() {
            assert!(p[1] <= 16.7, "frame p95 {:.3} ms exceeds 16.7 ms", p[1]);
        }
    }
    map_frame_time();
}

/// As many tiles as a map has at most, on a large window.
fn map_frame_time() {
    use crate::chrome::{self, Layout};
    use crate::gfx::{Graphics, Text};
    use crate::theme::{Color, Theme};
    use gigasift_app::map::Towards;
    use windows::Win32::{Foundation::HWND, Graphics::Gdi::GdiFlush};

    let (dpi, size) = (crate::metrics::Dpi::new(144), (2560, 1400));
    let mut text = Text::new().unwrap();
    let mut controller = create(
        Locale::En,
        Fixture {
            crowd: 20,
            ..Fixture::default()
        },
    );
    open(&mut controller);
    controller.show_tab(Tab::Map);
    Layout::for_controller(size, dpi, &mut controller, &mut text);
    until(&mut controller, |model| model.map().is_some());
    let tiles = controller.model.map().unwrap().tiles.len();
    assert!(tiles >= 700, "{tiles}");
    let mut gfx = Graphics::new(HWND::default(), size, dpi).unwrap();
    let theme = Theme::build(false, Color::rgb(0x0067c0), true, None);
    let (mut times, mut answers) = (Vec::new(), Vec::new());
    for sample in 0..500 {
        let start = Instant::now();
        let layout = Layout::for_controller(size, dpi, &mut controller, &mut text);
        let pointer = Default::default();
        chrome::paint(&mut gfx, &layout, &controller.model, theme, false, pointer).unwrap();
        // SAFETY: Flush only affects this thread's GDI batch.
        assert!(unsafe { GdiFlush() }.as_bool());
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        let current = controller.model.current;
        let towards = if sample % 2 == 0 {
            Towards::Down
        } else {
            Towards::Up
        };
        let start = Instant::now();
        controller.move_map(towards);
        until(&mut controller, |model| model.current != current);
        answers.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    for (name, times) in [("frame", &mut times), ("answer to an arrow", &mut answers)] {
        times.sort_unstable_by(f64::total_cmp);
        let p = [249, 474, 494].map(|index| times[index]);
        println!("Map {name} p50/p95/p99 {p:.3?} ms, {tiles} tiles at 144 DPI");
        if std::env::var_os("GIGASIFT_MEASURE").is_some() {
            assert!(
                p[1] <= 16.7,
                "map {name} p95 {:.3} ms exceeds 16.7 ms",
                p[1]
            );
        }
    }
}

#[test]
#[ignore = "writes off-screen pictures"]
fn pictures() {
    use crate::{
        chrome::{self, Layout, Pointer},
        gfx::{Graphics, Text},
        input::Focus,
        metrics::{Dpi, Point, Rect},
        theme::{Color, Theme},
        tooltip,
    };
    use std::{fs, io::BufWriter, path::Path};
    use windows::Win32::Foundation::HWND;

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gigasift-ui-pictures");
    fs::create_dir_all(&dir).unwrap();
    let accent = Color::rgb(0x0067c0);
    let themes = [
        ("light", Theme::build(false, accent, true, None)),
        ("dark", Theme::build(true, Color::rgb(0x72b5ff), true, None)),
        (
            "high-contrast",
            Theme::build(
                true,
                accent,
                false,
                Some([0x000000, 0xffffff, 0xffff00].map(Color::rgb)),
            ),
        ),
    ];
    let mut measure = Text::new().unwrap();
    let languages = [("en", Locale::En), ("it", Locale::It)];
    let parts = languages.map(|language| [96, 144].map(|dpi| (language, dpi)));
    let (dir, themes) = (&dir, &themes);
    thread::scope(|scope| {
        for ((language, locale), dpi_value) in parts.into_iter().flatten() {
            scope.spawn(move || {
                let scenes = picture_scenes(locale);
                let mut measure = Text::new().unwrap();
                let dpi = Dpi::new(dpi_value);
                for &(name, theme) in themes {
                    for (scene, model) in &scenes {
                        let scene = *scene;
                        let size = picture_size(scene, dpi);
                        let layout = Layout::new(size, dpi, model, &mut measure);
                        let mut view = model.clone();
                        if scene == "review-detail-narrow" {
                            view.focus = Focus::Review(ReviewControl::List);
                        } else if scene == "review-compact-narrow" {
                            let review = layout.review.as_ref().unwrap();
                            assert!(
                                review.limit > 0,
                                "{locale:?} {dpi:?}, list begins at {}",
                                review.body.top
                            );
                        } else if scene == "focus-button" {
                            view.focus = Focus::Back;
                            view.keyboard_focus = true;
                        } else if scene == "drives-choose-folder" {
                            view.focus = Focus::ChooseFolder;
                            view.keyboard_focus = true;
                        } else if scene.starts_with("search") && view.can_search() {
                            view.focus = Focus::Search;
                            view.keyboard_focus = true;
                        }
                        view.volumes.limit = layout.volume_limit;
                        view.pages.resize(layout.grid.limit);
                        if scene == "notice-full" {
                            assert!(layout.notices.height() > 0.0);
                            assert!(
                                model.pages.shown.as_ref().unwrap().rows.len()
                                    >= usize::from(layout.grid.limit)
                            );
                        }
                        let center = |rect: Rect| Point {
                            x: (rect.left + rect.right) / 2.0,
                            y: (rect.top + rect.bottom) / 2.0,
                        };
                        let pointer = Pointer {
                            point: match scene {
                                "hover-drive" => Some(center(layout.volume_card(2))),
                                "hover-button" => Some(center(layout.action)),
                                _ => None,
                            },
                            pressed: None,
                        };
                        let mut graphics = Graphics::new(HWND::default(), size, dpi).unwrap();
                        chrome::paint(&mut graphics, &layout, &view, theme, false, pointer)
                            .unwrap();
                        if scene == "review-detail-narrow" {
                            let help = layout
                                .review
                                .as_ref()
                                .unwrap()
                                .help(view.review.as_ref().unwrap(), 0)
                                .unwrap();
                            assert!(help.message.contains(LONG_FOLDER));
                            tooltip::paint(
                                &mut graphics,
                                &help,
                                Rect::new(
                                    12.0,
                                    0.0,
                                    dpi.dips(size.0 as i32) - 12.0,
                                    dpi.dips(size.1 as i32),
                                ),
                                theme,
                            )
                            .unwrap();
                        }
                        if scene == "tooltip" {
                            let row = layout.grid.row(4);
                            let point = Point {
                                x: row.left + 10.0,
                                y: (row.top + row.bottom) / 2.0,
                            };
                            let help = layout
                                .help_at(&view, point, &mut measure)
                                .or_else(|| {
                                    let rect = layout.status;
                                    let y = rect.top + 16.0;
                                    (rect.left as i32..rect.right as i32).find_map(|x| {
                                        layout.help_at(
                                            &view,
                                            Point { x: x as f32, y },
                                            &mut measure,
                                        )
                                    })
                                })
                                .expect("fixture tooltip target");
                            let mut delay = tooltip::Tooltip::default();
                            assert!(delay.hover(Some(help)));
                            assert!(delay.visible().is_none());
                            assert!(delay.fire());
                            tooltip::paint(
                                &mut graphics,
                                &delay.visible().unwrap(),
                                Rect::new(12.0, 48.0, dpi.dips(size.0 as i32) - 12.0, 666.0),
                                theme,
                            )
                            .unwrap();
                        }
                        let file = dir.join(format!("{scene}-{language}-{name}-{dpi_value}.bmp"));
                        let mut out = BufWriter::new(fs::File::create(file).unwrap());
                        graphics.write_bmp(&mut out).unwrap();
                        std::io::Write::flush(&mut out).unwrap();
                    }
                }
            });
        }
    });

    let mut controller = controller();
    open(&mut controller);
    let dpi = Dpi::new(144);
    let mut size = (1650, 2500);
    while Layout::new(size, dpi, &controller.model, &mut measure)
        .grid
        .limit
        < 64
    {
        size.1 += 1;
    }
    for size in [size, (1650, 2631)] {
        let layout = Layout::new(size, dpi, &controller.model, &mut measure);
        let rows = layout.grid.limit;
        controller.geometry(rows, layout.volume_limit);
        until(&mut controller, |model| {
            model
                .pages
                .shown
                .as_ref()
                .is_some_and(|page| page.rows.len() == usize::from(rows))
        });
        let mut graphics = Graphics::new(HWND::default(), size, dpi).unwrap();
        let draw = |graphics: &mut Graphics| {
            chrome::paint(
                graphics,
                &layout,
                &controller.model,
                themes[0].1,
                false,
                Pointer::default(),
            )
            .unwrap();
        };
        draw(&mut graphics);
        let mut times = Vec::new();
        for _ in 0..40 {
            let start = Instant::now();
            draw(&mut graphics);
            times.push(start.elapsed());
        }
        times.sort_unstable();
        println!(
            "{rows} rows, 144 DPI, {}×{}, light theme, memory only: median {:.3} ms, p95 {:.3} ms (40 frames)",
            size.0,
            size.1,
            times[19].as_secs_f64() * 1000.0,
            times[37].as_secs_f64() * 1000.0
        );
    }
}

fn suggestions_controller(locale: Locale, step: Duration) -> Controller {
    let mut controller = create(
        locale,
        Fixture {
            suggestions: true,
            suggestion_step: step,
            refresh_works: true,
            ..Fixture::default()
        },
    );
    open(&mut controller);
    controller
}

/// Lays the window out as its size asks, until the page on it is the one it asks for.
fn laid_out(controller: &mut Controller, size: (u32, u32)) -> crate::chrome::Layout {
    let dpi = crate::metrics::Dpi::new(96);
    let mut measure = crate::gfx::Text::new().unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let layout = crate::chrome::Layout::for_controller(size, dpi, controller, &mut measure);
        let model = &controller.model;
        let shown = match model.shown_tab() {
            Tab::Folders | Tab::Map => None,
            Tab::Suggestions => model
                .suggestion_page()
                .map(|page| (page.first, page.total, page.rows.len())),
            Tab::Duplicates => model
                .duplicates_page()
                .map(|page| (page.first, page.total, page.rows.len())),
            // All of them are always there.
            Tab::Programs => None,
        };
        let ready = shown.is_none_or(|(first, total, rows)| {
            let scroll = model.side_scroll().unwrap();
            let needed = (total - scroll.first).min(scroll.limit.into());
            first == scroll.first && rows as u64 >= needed
        });
        if ready {
            return layout;
        }
        assert!(Instant::now() < deadline, "the page did not arrive");
        controller.events(Instant::now());
        thread::sleep(Duration::from_millis(1));
    }
}

fn found(controller: &mut Controller, size: (u32, u32)) -> crate::chrome::Layout {
    controller.show_tab(Tab::Suggestions);
    // The safe items are selected just after the page is there.
    until(controller, |model| {
        model.suggestion_page().is_some() && model.view.selection.count > 0
    });
    laid_out(controller, size)
}

/// The rank of the first row of this rule.
fn rank_of(controller: &Controller, rule: gigasift_rules::RuleId, waits: bool) -> u64 {
    let page = controller.model.suggestion_page().unwrap();
    let slot = page.rows.iter().position(|row| {
        matches!(row, gigasift_app::suggest::SuggestionRow::Suggestion(suggested)
            if suggested.rule == rule && (suggested.waits_for > 0) == waits)
    });
    page.first + slot.expect("row on the page") as u64
}

fn suggestion_pictures(locale: Locale) -> Vec<(&'static str, Model)> {
    use gigasift_rules::RuleId;
    let tall = (1000, 2000);
    let mut pictures = Vec::new();
    for scene in ["suggestions", "suggestions-narrow", "suggestions-zip"] {
        let mut controller = suggestions_controller(locale, Duration::ZERO);
        found(&mut controller, tall);
        let id = PageId::Suggestions(controller.model.suggestion_page().unwrap().id);
        if scene == "suggestions-zip" {
            let rank = rank_of(&controller, RuleId::StillFolders, true);
            controller.choose_side(id, rank);
        } else {
            let rank = rank_of(&controller, RuleId::TempFiles, false);
            controller.open_side(id, rank, Some(true));
            until(&mut controller, |model| {
                model.suggestion_page().is_some_and(|page| page.total > 13)
            });
        }
        controller.model.keyboard_focus = true;
        let size = picture_size(scene, crate::metrics::Dpi::new(96));
        laid_out(&mut controller, size);
        pictures.push((scene, controller.model.clone()));
    }
    let mut seeking = suggestions_controller(locale, Duration::from_secs(5));
    seeking.show_tab(Tab::Suggestions);
    until(&mut seeking, |model| {
        use gigasift_app::suggest::{SeekStep, Suggestions};
        matches!(
            model.view.suggestions,
            Suggestions::Seeking(SeekStep::CheckingUse { .. })
        )
    });
    pictures.push(("suggestions-seeking", seeking.model.clone()));
    seeking.stop_seeking();
    pictures.push(("suggestions-stopped-narrow", seeking.model.clone()));
    pictures
}

#[test]
fn the_tab_of_suggestions_keeps_the_place_of_the_folders() {
    use crate::chrome::Hit;
    use crate::uia::AccessId;
    use gigasift_app::suggest::Suggestions;

    let size = (900, 700);
    let mut controller = suggestions_controller(Locale::En, Duration::ZERO);
    assert_eq!(controller.model.view.suggestions, Suggestions::None);
    let row = controller.model.pages.row(1).unwrap().key;
    controller.command(Command::SetCurrent(row));
    until(&mut controller, |model| model.current == Some(row));

    let layout = found(&mut controller, size);
    let model = &controller.model;
    assert!(model.notice_messages()[0].starts_with("4 safe items are now selected"));
    assert_eq!(model.view.selection.count, 4);
    let order = layout.focus_order(model);
    assert!(!order.iter().any(|focus| matches!(focus, Focus::Header(_))));
    assert!(order.contains(&Focus::Tab(Tab::Folders)) && order.contains(&Focus::List));
    assert!(layout.focus_hit(model, Focus::Tab(Tab::Folders)) == Some(Hit::Tab(Tab::Folders)));

    let snapshot = accessible_picture(model, &layout, crate::metrics::Dpi::new(96), size);
    let tab = snapshot
        .node(AccessId::Control(Focus::Tab(Tab::Suggestions)))
        .unwrap();
    assert!(tab.current && tab.parent == AccessId::Tabs);
    assert_eq!(snapshot.total, model.suggestions.scroll.total);
    let id = PageId::Suggestions(model.suggestion_page().unwrap().id);
    let first = snapshot.node(AccessId::SideRow(id, 1)).unwrap();
    assert!(first.current && first.open == Some(false));
    assert!(first.name.starts_with("Temporary files"));
    let check = snapshot.node(AccessId::SideCheck(id, 1)).unwrap();
    assert_eq!(check.check, CheckState::Checked);
    // Nothing can be checked on a heading.
    assert!(snapshot.node(AccessId::SideCheck(id, 0)).is_none());

    controller.show_tab(Tab::Folders);
    let layout = laid_out(&mut controller, size);
    assert!(layout.side.is_none());
    assert_eq!(controller.model.current, Some(row));
    controller.show_tab(Tab::Suggestions);
    assert_eq!(
        PageId::Suggestions(controller.model.suggestion_page().unwrap().id),
        id
    );
}

#[test]
fn keys_move_open_and_check_the_suggestions() {
    use crate::input::{InputIntent, Key, key_intent};
    use gigasift_app::{RowMove, suggest::SuggestionRow};

    let mut controller = suggestions_controller(Locale::En, Duration::ZERO);
    let size = (900, 900);
    found(&mut controller, size);
    let id = PageId::Suggestions(controller.model.suggestion_page().unwrap().id);
    controller.model.focus = Focus::List;
    let intent = |controller: &Controller, key| key_intent(key, controller.model.input_state());
    assert_eq!(
        intent(&controller, Key::Move(RowMove::Right)),
        Some(InputIntent::SideOpen(id, 1, Some(true)))
    );
    assert_eq!(
        intent(&controller, Key::Space),
        Some(InputIntent::SideCheck(id, 1))
    );
    assert_eq!(intent(&controller, Key::ContextMenu), None);
    assert_eq!(intent(&controller, Key::Escape), None);

    controller.open_side(id, 1, Some(true));
    until(&mut controller, |model| {
        let page = model.suggestion_page().unwrap();
        matches!(page.rows[2], SuggestionRow::Item { .. })
    });
    controller.move_side(RowMove::Down);
    controller.check_side(id, 2);
    until(&mut controller, |model| model.view.selection.count == 3);
    until(&mut controller, |model| {
        matches!(&model.suggestion_page().unwrap().rows[1],
            SuggestionRow::Suggestion(group) if group.check == CheckState::Mixed)
    });
    assert!(controller.model.notice_messages().is_empty());

    // Left goes back to the group, then closes it.
    controller.move_side(RowMove::Down);
    controller.open_side(id, 3, Some(false));
    assert_eq!(controller.model.suggestions.current, 1);
    let total = controller.model.suggestions.scroll.total;
    controller.open_side(id, 1, Some(false));
    until(&mut controller, |model| {
        model.suggestions.scroll.total < total
    });

    controller.move_side(RowMove::End);
    let last = controller.model.suggestions.scroll.total - 1;
    assert_eq!(controller.model.suggestions.current, last);
    laid_out(&mut controller, size);
    // Rows of another search are refused.
    let before = controller.model.view.selection.count;
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    until(&mut controller, |model| {
        model
            .suggestion_page()
            .is_some_and(|page| PageId::Suggestions(page.id) != id)
    });
    assert!(!controller.choose_side(id, 1));
    assert_eq!(before, 3);
    until(&mut controller, |model| model.view.selection.count == 4);
}

#[test]
fn a_suggested_zip_has_its_own_button_and_waits_for_what_goes_first() {
    use crate::chrome::Hit;
    use crate::review::ReviewControl;
    use crate::side::SideAction;
    use gigasift_rules::RuleId;

    let size = (900, 1400);
    let mut controller = suggestions_controller(Locale::En, Duration::ZERO);
    found(&mut controller, size);
    let id = PageId::Suggestions(controller.model.suggestion_page().unwrap().id);
    let mut at = |waits| {
        let rank = rank_of(&controller, RuleId::StillFolders, waits);
        controller.choose_side(id, rank);
        let layout = laid_out(&mut controller, size);
        layout.focus_hit(&controller.model, Focus::SideAction(0))
    };
    assert!(at(true).is_none());
    let Some(Hit::Side(SideAction::Zip(zip, index))) = at(false) else {
        panic!("expected the button of the zip");
    };
    controller.start_suggested_zip(zip, index);
    let review = controller.model.review.as_ref().unwrap();
    assert!(review.id.is_some() && review.only_mode);
    let layout = laid_out(&mut controller, size);
    let order = layout.focus_order(&controller.model);
    let mode = |focus: &Focus| matches!(focus, Focus::Review(ReviewControl::Mode(_)));
    assert!(!order.iter().any(mode));
    controller.leave_review();
    assert_eq!(controller.model.focus, Focus::SideAction(0));
    assert_eq!(controller.model.view.selection.count, 4);
}

#[test]
fn a_stopped_search_offers_to_start_again() {
    use crate::chrome::Hit;
    use crate::side::SideAction;
    use gigasift_app::suggest::Suggestions;

    let size = (450, 670);
    let mut controller = suggestions_controller(Locale::En, Duration::from_secs(8));
    controller.show_tab(Tab::Suggestions);
    assert!(matches!(
        controller.model.view.suggestions,
        Suggestions::Seeking(_)
    ));
    let layout = laid_out(&mut controller, size);
    let action = layout.focus_hit(&controller.model, Focus::SideAction(0));
    assert!(action == Some(Hit::Side(SideAction::Stop)));
    controller.stop_seeking();
    controller.events(Instant::now());
    // It does not start again by itself.
    assert_eq!(controller.model.view.suggestions, Suggestions::Stopped);
    let layout = laid_out(&mut controller, size);
    let action = layout.focus_hit(&controller.model, Focus::SideAction(0));
    assert!(action == Some(Hit::Side(SideAction::Suggest)));
    controller.suggest();
    assert!(matches!(
        controller.model.view.suggestions,
        Suggestions::Seeking(_)
    ));
}

#[test]
fn the_mouse_checks_opens_and_chooses_and_a_lost_button_gives_the_focus_to_the_list() {
    use crate::{input::InputIntent, metrics::Point, window::recover_focus};

    let size = (900, 900);
    let mut controller = suggestions_controller(Locale::En, Duration::ZERO);
    let layout = found(&mut controller, size);
    let list = layout.side.as_ref().unwrap();
    let page = controller.model.suggestion_page().unwrap();
    // The second row, the first that is not a heading.
    let y = list.body.top + 66.0;
    let at = |x: f32, double| {
        let x = list.body.left + x;
        list.intent(&controller.model, Point { x, y }, double)
    };
    assert_eq!(
        at(10.0, false),
        Some(InputIntent::SideCheck(PageId::Suggestions(page.id), 1))
    );
    assert_eq!(at(10.0, true), None);
    let open = Some(InputIntent::SideOpen(PageId::Suggestions(page.id), 1, None));
    assert_eq!(at(38.0, false), open);
    assert_eq!(at(200.0, true), open);
    assert_eq!(
        at(200.0, false),
        Some(InputIntent::SideRow(PageId::Suggestions(page.id), 1))
    );

    controller.model.focus = Focus::SideAction(0);
    assert!(!recover_focus(&layout, &mut controller.model));
    assert_eq!(controller.model.focus, Focus::List);
}

fn duplicates_controller(locale: Locale, step: Duration) -> Controller {
    let mut controller = create(
        locale,
        Fixture {
            duplicates: true,
            duplicates_step: step,
            refresh_works: true,
            ..Fixture::default()
        },
    );
    open(&mut controller);
    controller.show_tab(Tab::Duplicates);
    controller
}

const TALL: (u32, u32) = (1000, 2000);

/// The id of the search, with the layout of its page.
fn found_duplicates(controller: &mut Controller) -> (PageId, crate::chrome::Layout) {
    laid_out(controller, TALL);
    controller.find_duplicates(None);
    until(controller, |model| model.duplicates_page().is_some());
    let layout = laid_out(controller, TALL);
    let id = controller.model.duplicates_page().unwrap().id;
    (PageId::Duplicates(id), layout)
}

/// The check of each row, with whether it is blocked.
fn checks(model: &Model) -> Vec<(CheckState, bool)> {
    use gigasift_app::duplicates::DuplicateRow::{Copy, Group};
    let rows = model.duplicates_page().unwrap().rows.iter();
    rows.map(|row| match row {
        Group { check, blocked, .. } | Copy { check, blocked, .. } => {
            (check.clone(), blocked.is_some())
        }
    })
    .collect()
}

fn open_group(controller: &mut Controller, id: PageId, rank: u64) {
    let total = controller.model.duplicates.scroll.total;
    controller.open_side(id, rank, Some(true));
    until(controller, |model| model.duplicates.scroll.total > total);
    laid_out(controller, TALL);
}

fn duplicate_pictures(locale: Locale) -> Vec<(&'static str, Model)> {
    let mut pictures = Vec::new();
    let ask = duplicates_controller(locale, Duration::ZERO);
    pictures.push(("duplicates-ask", ask.model.clone()));
    for scene in ["duplicates", "duplicates-narrow", "duplicates-overlap"] {
        let mut controller = duplicates_controller(locale, Duration::ZERO);
        let (id, _) = found_duplicates(&mut controller);
        // The pictures of the harbour, or the folders, which hold what is in another group.
        let rank = if scene == "duplicates-overlap" { 2 } else { 4 };
        open_group(&mut controller, id, rank);
        controller.check_side(id, rank);
        until(&mut controller, |model| model.view.selection.count > 0);
        controller.choose_side(id, rank + 1);
        controller.model.keyboard_focus = true;
        let size = picture_size(scene, crate::metrics::Dpi::new(96));
        laid_out(&mut controller, size);
        if scene == "duplicates" {
            until(&mut controller, |model| model.picture().is_some());
        }
        pictures.push((scene, controller.model.clone()));
        if scene == "duplicates-narrow" {
            controller.model.asking = true;
            pictures.push(("duplicates-again-narrow", controller.model.clone()));
        }
    }
    let mut seeking = duplicates_controller(locale, Duration::from_millis(40));
    seeking.find_duplicates(None);
    until(&mut seeking, |model| {
        use gigasift_app::duplicates::Duplicates;
        matches!(model.view.duplicates, Duplicates::Seeking(step) if step.of > 0)
    });
    pictures.push(("duplicates-seeking", seeking.model.clone()));
    seeking.stop_seeking();
    until(&mut seeking, |model| {
        use gigasift_app::duplicates::Duplicates;
        model.view.duplicates == Duplicates::Stopped { kept: true }
    });
    pictures.push(("duplicates-stopped-narrow", seeking.model.clone()));
    pictures
}

#[test]
fn duplicates_are_looked_for_only_on_request_and_where_asked() {
    use crate::chrome::Hit;
    use crate::side::SideAction;
    use gigasift_app::duplicates::Duplicates;

    let mut controller = duplicates_controller(Locale::En, Duration::ZERO);
    controller.show_tab(Tab::Folders);
    laid_out(&mut controller, TALL);
    let rows = &controller.model.pages.shown.as_ref().unwrap().rows;
    let samples = rows
        .iter()
        .find(|row| row.cells.name == "Duplicate samples");
    let samples = samples.unwrap().key;
    controller.command(Command::SetCurrent(samples));
    until(&mut controller, |model| model.current == Some(samples));
    controller.show_tab(Tab::Duplicates);
    let layout = laid_out(&mut controller, TALL);
    assert_eq!(controller.model.view.duplicates, Duplicates::None);
    assert!(layout.side.as_ref().unwrap().limit == 0);
    let action = |controller: &mut Controller, index| {
        let layout = laid_out(controller, TALL);
        match layout.focus_hit(&controller.model, Focus::SideAction(index)) {
            Some(Hit::Side(action)) => Some(action),
            _ => None,
        }
    };
    assert_eq!(action(&mut controller, 0), Some(SideAction::Find(None)));
    let (folder, name) = controller.model.folder.clone().unwrap();
    assert_eq!(name, "Duplicate samples");
    let within = SideAction::Find(Some(folder));
    assert_eq!(action(&mut controller, 1), Some(within));
    assert_eq!(
        within.label(&controller.model),
        "Only in \u{201c}Duplicate samples\u{201d}"
    );

    controller.model.focus = Focus::SideAction(1);
    controller.find_duplicates(Some(folder));
    until(&mut controller, |model| model.duplicates_page().is_some());
    // The key that began the search cannot choose copies.
    assert_eq!(controller.model.focus, Focus::List);
    let page = controller.model.duplicates_page().unwrap();
    assert_eq!(page.summary.groups, 7);
    assert!(!page.summary.notes.internals_left_out);
    assert_eq!(controller.model.view.selection.count, 0);
    assert_eq!(action(&mut controller, 1), Some(SideAction::NewSearch));

    // Choosing where to search again leaves the results at hand.
    controller.model.focus = Focus::SideAction(1);
    controller.ask_where(true);
    assert_eq!(controller.model.focus, Focus::SideAction(0));
    assert_eq!(action(&mut controller, 2), Some(SideAction::ToResults));
    controller.ask_where(false);
    assert_eq!(controller.model.focus, Focus::List);
    controller.ask_where(true);
    controller.show_tab(Tab::Folders);
    controller.show_tab(Tab::Duplicates);
    assert!(!controller.model.asking);
}

#[test]
fn a_stopped_search_for_duplicates_says_what_it_kept() {
    use gigasift_app::duplicates::Duplicates;

    let mut controller = duplicates_controller(Locale::En, Duration::from_secs(5));
    controller.find_duplicates(None);
    assert!(matches!(
        controller.model.view.duplicates,
        Duplicates::Seeking(_)
    ));
    controller.stop_seeking();
    until(&mut controller, |model| {
        model.view.duplicates == Duplicates::Stopped { kept: true }
    });
    let layout = laid_out(&mut controller, TALL);
    let dpi = crate::metrics::Dpi::new(96);
    let snapshot = accessible_picture(&controller.model, &layout, dpi, TALL);
    let note = snapshot.node(crate::uia::AccessId::Text(3)).unwrap();
    assert!(note.name.contains("the next one will be faster"));
}

#[test]
fn a_group_gives_all_its_copies_but_one() {
    use crate::uia::AccessId;
    use crate::{chrome::Hit, side::SideAction};

    let mut controller = duplicates_controller(Locale::En, Duration::ZERO);
    let (id, _) = found_duplicates(&mut controller);
    // Three sound libraries.
    open_group(&mut controller, id, 1);
    let empty = (CheckState::Empty, false);
    assert!(
        checks(&controller.model)
            .iter()
            .all(|check| *check == empty)
    );
    controller.choose_side(id, 3);
    let layout = laid_out(&mut controller, TALL);
    let others = layout.focus_hit(&controller.model, Focus::SideAction(0));
    let Some(Hit::Side(SideAction::Others {
        id: found,
        group: 1,
        clear: false,
    })) = others
    else {
        panic!("no button for the group");
    };
    controller.choose_others(found, 1, false);
    until(&mut controller, |model| model.view.selection.count == 2);
    let checked = (CheckState::Checked, false);
    let now = checks(&controller.model);
    assert_eq!(
        now[1..5],
        [
            checked.clone(),
            (CheckState::Empty, true),
            checked.clone(),
            checked
        ]
    );

    // Its box says why it cannot be used, to the eye and to who listens.
    let layout = laid_out(&mut controller, TALL);
    let dpi = crate::metrics::Dpi::new(96);
    let snapshot = accessible_picture(&controller.model, &layout, dpi, TALL);
    let last = snapshot.node(AccessId::SideCheck(id, 2)).unwrap();
    assert!(!last.enabled && last.detail.starts_with("This is the last copy"));
    assert_eq!(last.check, CheckState::Empty);
    let side = layout.side.as_ref().unwrap();
    let mut measure = crate::gfx::Text::new().unwrap();
    let point = crate::metrics::Point {
        x: side.body.left + 34.0,
        y: side.body.top + 2.5 * side.body.height() / f32::from(side.limit),
    };
    let help = side
        .help_at(&controller.model, point, &mut measure)
        .unwrap();
    assert!(help.message.starts_with("This is the last copy"));
    controller.check_side(id, 2);
    controller.check_side(id, 4);
    until(&mut controller, |model| model.view.selection.count == 1);
    assert_eq!(checks(&controller.model)[2], (CheckState::Empty, false));
}

#[test]
fn the_review_of_duplicates_offers_the_recycle_bin_alone() {
    use gigasift_app::removal::RemovalMode;

    let mut controller = duplicates_controller(Locale::En, Duration::ZERO);
    let (id, _) = found_duplicates(&mut controller);
    controller.check_side(id, 0);
    until(&mut controller, |model| model.view.selection.count == 1);
    controller.start_review(RemovalMode::Recycle, None);
    assert!(controller.model.review.as_ref().unwrap().only_mode);
    controller.leave_review();
    controller.show_tab(Tab::Folders);
    controller.start_review(RemovalMode::Recycle, None);
    assert!(!controller.model.review.as_ref().unwrap().only_mode);
}

#[test]
fn the_picture_is_that_of_the_current_copy() {
    let mut controller = duplicates_controller(Locale::En, Duration::ZERO);
    let (id, layout) = found_duplicates(&mut controller);
    // The longest film is no image, and folders are not asked for.
    assert!(
        layout
            .side
            .as_ref()
            .unwrap()
            .preview(&controller.model)
            .is_some()
    );
    controller.choose_side(id, 2);
    let layout = laid_out(&mut controller, TALL);
    assert!(
        layout
            .side
            .as_ref()
            .unwrap()
            .preview(&controller.model)
            .is_none()
    );
    // A closed group shows the copy that is proposed to stay.
    controller.choose_side(id, 4);
    laid_out(&mut controller, TALL);
    until(&mut controller, |model| model.picture().is_some());
    let picture = controller.model.picture().unwrap();
    assert!(picture.width <= 180 && picture.height <= 180);
    controller.move_side(gigasift_app::RowMove::Up);
    assert!(controller.model.picture().is_none());
}

#[test]
fn a_picture_is_drawn_over_what_is_behind_it() {
    use crate::metrics::{Dpi, Rect};
    use gigasift_app::duplicates::Picture;

    let mut gfx = crate::gfx::Graphics::new(Default::default(), (6, 6), Dpi::new(96)).unwrap();
    gfx.fill(
        Rect::new(0.0, 0.0, 6.0, 6.0),
        crate::theme::Color(0xFFFF_FFFF),
    );
    let picture = Picture {
        width: 2,
        height: 1,
        // Half black, and a blue that hides what is behind.
        pixels: vec![0, 0, 0, 128, 255, 0, 0, 255],
    };
    gfx.picture(&picture, Rect::new(1.0, 1.0, 5.0, 4.0));
    let mut bmp = Vec::new();
    gfx.write_bmp(&mut bmp).unwrap();
    let pixels: Vec<&[u8]> = bmp[bmp.len() - 6 * 6 * 4..].chunks(4).collect();
    let dark = pixels.iter().filter(|pixel| pixel[..3] == [127; 3]).count();
    let blue = pixels
        .iter()
        .filter(|pixel| pixel[..3] == [255, 0, 0])
        .count();
    assert_eq!((dark, blue), (1, 1));
}

#[test]
fn the_button_of_a_group_is_right_with_its_row_out_of_sight() {
    use crate::side::SideAction;

    let mut controller = duplicates_controller(Locale::En, Duration::ZERO);
    let (id, _) = found_duplicates(&mut controller);
    open_group(&mut controller, id, 1);
    let PageId::Duplicates(found) = id else {
        unreachable!();
    };
    controller.choose_side(id, 4);
    // Room for two rows, the last two copies.
    controller.side_geometry(2);
    until(&mut controller, |model| {
        model.duplicates_page().unwrap().rows.len() == 2
    });
    assert_eq!(controller.model.duplicates_page().unwrap().first, 3);
    let clears = |model: &Model| {
        let actions = crate::duplicates::side_text(model).actions;
        match actions[0].0 {
            SideAction::Others { clear, .. } => clear,
            _ => panic!("no button for the group"),
        }
    };
    assert!(!clears(&controller.model));
    controller.choose_others(found, 1, false);
    until(&mut controller, |model| clears(model));
    // Pressed again before it changed, it does no more than it says.
    controller.choose_others(found, 1, false);
    controller.choose_others(found, 1, true);
    until(&mut controller, |model| {
        !clears(model) && model.view.selection.count == 0
    });
}

/// The settings over the folders, with the window as large as in this picture.
fn open_settings(controller: &mut Controller, size: (u32, u32)) -> crate::chrome::Layout {
    controller.open_settings();
    laid_out(controller, size)
}

fn settings_pictures(locale: Locale) -> Vec<(&'static str, Model)> {
    use gigasift_app::settings::{SettingChange, SettingsNotice};

    let mut pictures = Vec::new();
    for scene in ["settings", "settings-end", "settings-narrow"] {
        let mut controller = controller_in(locale);
        open(&mut controller);
        for path in ["C:\\Studio\\Exports", "D:\\Archive\\Winter workshop"] {
            controller.apply_setting(SettingChange::Ignore(path.into()));
        }
        controller.model.keyboard_focus = true;
        let size = picture_size(scene, crate::metrics::Dpi::new(96));
        open_settings(&mut controller, size);
        if scene == "settings-end" {
            let model = &mut controller.model;
            let page = model.settings.as_mut().unwrap();
            page.navigate(&model.view, gigasift_app::RowMove::End);
        } else if scene == "settings-narrow" {
            controller.model.view.settings_notice = Some(SettingsNotice::NotSaved);
        }
        laid_out(&mut controller, size);
        pictures.push((scene, controller.model.clone()));
    }
    for scene in [
        "settings-journals",
        "settings-enlarge",
        "settings-enlarge-narrow",
    ] {
        let size = picture_size(scene, crate::metrics::Dpi::new(96));
        let mut controller = journal_controller(locale, size);
        if scene != "settings-journals" {
            controller.change_setting(None, crate::input::Step::Act);
        }
        controller.model.keyboard_focus = true;
        laid_out(&mut controller, size);
        pictures.push((scene, controller.model.clone()));
    }
    let dpi = crate::metrics::Dpi::new(96);
    let (mut controller, _) = map_controller(locale, picture_size("map", dpi));
    pictures.push(("map", controller.model.clone()));
    for name in ["Pictures", "interviews.mp4"] {
        let row = tile(&controller.model, name);
        controller.command(Command::ToggleChecked {
            row,
            make_current: true,
        });
        until(&mut controller, |model| model.current == Some(row));
    }
    until(&mut controller, |model| model.view.selection.count == 2);
    controller.model.keyboard_focus = true;
    laid_out(&mut controller, picture_size("map-selected", dpi));
    pictures.push(("map-selected", controller.model.clone()));
    let scene = "map-narrow";
    let (mut controller, _) = map_controller(locale, picture_size(scene, dpi));
    let row = tile(&controller.model, "Films of the workshop");
    controller.command(Command::Map(MapCommand::Enter(row)));
    until(&mut controller, |model| {
        model.map().unwrap().path.len() == 3
    });
    pictures.push((scene, controller.model.clone()));
    pictures
}

/// The map of the folder that holds something of every kind.
fn map_controller(locale: Locale, size: (u32, u32)) -> (Controller, crate::chrome::Layout) {
    let mut controller = create(
        locale,
        Fixture {
            map: true,
            refresh_works: true,
            ..Fixture::default()
        },
    );
    open(&mut controller);
    controller.show_tab(Tab::Map);
    laid_out(&mut controller, size);
    until(&mut controller, |model| model.map().is_some());
    let row = tile(&controller.model, "Winter 2026");
    controller.command(Command::Map(MapCommand::Enter(row)));
    until(&mut controller, |model| {
        model.map().unwrap().path.len() == 2
    });
    let layout = laid_out(&mut controller, size);
    (controller, layout)
}

fn tile(model: &Model, name: &str) -> gigasift_app::RowKey {
    let tiles = &model.map().unwrap().tiles;
    let tile = tiles.iter().find(|tile| tile.name == name);
    tile.unwrap().key.unwrap()
}

fn press_key(controller: &mut Controller, key: crate::input::Key) {
    use crate::input::{InputIntent, key_intent, row_command};
    match key_intent(key, controller.model.input_state()).unwrap() {
        InputIntent::Map(command) => controller.command(Command::Map(command)),
        InputIntent::MapMove(towards) => controller.move_map(towards),
        intent => controller.command(row_command(intent).unwrap()),
    }
}

#[test]
fn the_map_goes_with_the_folders() {
    use crate::{chrome::Hit, input::Key, metrics::Point, uia::AccessId};
    use gigasift_app::RowMove;

    let size = (1000, 670);
    let (mut controller, layout) = map_controller(Locale::En, size);
    let name = |model: &Model| {
        let current = model.map().unwrap().current.as_ref();
        current.unwrap().0.cells.name.clone()
    };
    assert_eq!(name(&controller.model), "Films of the workshop");
    assert!(layout.side.is_none());
    let order = layout.focus_order(&controller.model);
    let up = order.iter().position(|focus| *focus == Focus::MapUp(1));
    assert_eq!(order[up.unwrap() + 1], Focus::List);

    // The arrows, and the same selection and place as in the folders.
    let first = controller.model.current;
    press_key(&mut controller, Key::Move(RowMove::Right));
    until(&mut controller, |model| model.current != first);
    press_key(&mut controller, Key::Space);
    until(&mut controller, |model| model.view.selection.count == 1);
    let current = controller.model.current.unwrap();
    let chosen = name(&controller.model);

    // A click only makes a tile current, unless Ctrl is held down.
    let map = layout.map.as_ref().unwrap();
    let interviews = tile(&controller.model, "interviews.mp4");
    let snapshot = {
        let layout = crate::chrome::Layout::new(
            size,
            crate::metrics::Dpi::new(96),
            &controller.model,
            &mut crate::gfx::Text::new().unwrap(),
        );
        accessible_picture(
            &controller.model,
            &layout,
            crate::metrics::Dpi::new(96),
            size,
        )
    };
    let node = snapshot.node(AccessId::Row(interviews)).unwrap();
    assert!(node.name.contains("Video"), "{}", node.name);
    assert_eq!((node.level, node.parent), (2, AccessId::Map));
    assert_eq!(snapshot.focused, Some(AccessId::Row(current)));
    let point = Point {
        x: (node.bounds.left + 390 + 20) as f32,
        y: (node.bounds.top - 240 + 20) as f32,
    };
    let model = &controller.model;
    assert_eq!(map.key_at(model, point), Some(interviews));
    assert_eq!(
        map.intent(model, point, false),
        Some(crate::input::InputIntent::Current(interviews))
    );
    assert_eq!(
        map.intent(model, point, true),
        Some(crate::input::InputIntent::Check {
            row: interviews,
            make_current: true
        })
    );
    // On a file, the folder around it is the one that opens.
    let films = tile(model, "Films of the workshop");
    assert_eq!(
        map.double_intent(model, point),
        Some(crate::input::InputIntent::Map(MapCommand::Enter(films)))
    );
    assert!(layout.focus_hit(model, Focus::MapUp(1)) == Some(Hit::MapUp(1)));
    assert!(layout.focus_hit(model, Focus::MapUp(2)).is_none());

    controller.show_tab(Tab::Folders);
    until(&mut controller, |model| {
        let slot = model.row_slot(current);
        slot.is_some_and(|slot| model.pages.row(slot).unwrap().check == CheckState::Checked)
    });
    assert_eq!(controller.model.current, Some(current));
    let slot = controller.model.row_slot(current).unwrap();
    let row = controller.model.pages.row(slot).unwrap();
    assert_eq!(row.cells.name, chosen);
    assert_eq!(row.check, CheckState::Checked);

    controller.show_tab(Tab::Map);
    laid_out(&mut controller, size);
    until(&mut controller, |model| model.map().is_some());
    press_key(&mut controller, Key::Backspace);
    until(&mut controller, |model| {
        model.map().unwrap().path.len() == 1
    });
    assert_eq!(name(&controller.model), "Winter 2026");
}

#[test]
fn a_map_asked_again_gets_the_new_size() {
    let (mut controller, _) = map_controller(Locale::En, (1000, 670));
    let old = controller.model.map().unwrap().width;
    laid_out(&mut controller, (700, 670));
    until(&mut controller, |model| model.map().unwrap().width < old);
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    until(&mut controller, |model| {
        !model.refreshing && model.can_use_rows()
    });
    laid_out(&mut controller, (700, 670));
    until(&mut controller, |model| {
        let generation = model.view.scan.unwrap().generation;
        model.map().is_some_and(|map| map.generation == generation)
    });
    assert_eq!(controller.model.map().unwrap().path.len(), 2);
}

/// The settings with administrator rights, at the change journal of the first drive.
fn journal_controller(locale: Locale, size: (u32, u32)) -> Controller {
    let mut controller = create(
        locale,
        Fixture {
            journal: Some(32 << 20),
            ..Fixture::default()
        },
    );
    open(&mut controller);
    open_settings(&mut controller, size);
    until(&mut controller, |model| model.view.journals.is_some());
    laid_out(&mut controller, size);
    let model = &mut controller.model;
    let page = model.settings.as_mut().unwrap();
    page.navigate(&model.view, gigasift_app::RowMove::End);
    // Over what is said of the program and the ignored items, to the first of the two journals.
    for _ in 0..4 {
        page.navigate(&model.view, gigasift_app::RowMove::Up);
    }
    controller
}

#[test]
fn a_change_journal_is_enlarged_only_after_a_question() {
    use crate::{
        chrome::Hit,
        input::{SettingsControl, Step},
        uia::AccessId,
    };

    let size = (600, 500);
    let list = Focus::Settings(SettingsControl::List);
    let close = Focus::Settings(SettingsControl::Close);
    let reset = Focus::Settings(SettingsControl::Reset);
    let mut controller = journal_controller(Locale::En, size);
    let limit = |model: &Model| {
        model.view.journals.as_ref().unwrap()[0]
            .journal
            .unwrap()
            .limit
    };
    let rank = controller.model.settings.as_ref().unwrap().rank;

    // The safe button has the focus, and leads back where the page was.
    controller.change_setting(None, Step::Act);
    assert_eq!(controller.model.focus, close);
    let layout = laid_out(&mut controller, size);
    assert_eq!(layout.focus_order(&controller.model), [list, close, reset]);
    assert!(
        layout.focus_hit(&controller.model, reset) == Some(Hit::Settings(SettingsControl::Reset))
    );
    controller.close_settings();
    assert_eq!(controller.model.focus, list);
    assert_eq!(controller.model.settings.as_ref().unwrap().rank, rank);

    // The next size but one, which the question names.
    controller.change_setting(None, Step::Act);
    controller.change_setting(Some(0), Step::Less);
    controller.change_setting(Some(0), Step::More);
    let layout = laid_out(&mut controller, size);
    let dpi = crate::metrics::Dpi::new(96);
    let snapshot = accessible_picture(&controller.model, &layout, dpi, size);
    let question = &snapshot.node(AccessId::Text(1)).unwrap().name;
    for part in ["V:", "32.0 MiB", "128.0 MiB", "24.0 GiB"] {
        assert!(question.contains(part), "{question}");
    }
    assert_eq!(limit(&controller.model), 32 << 20);

    controller.reset_settings();
    until(&mut controller, |model| {
        model.settings.as_ref().unwrap().outcome.is_some()
    });
    assert_eq!(limit(&controller.model), 128 << 20);
    let said = crate::settings::notice(&controller.model).unwrap();
    assert!(said.contains("V:") && said.contains("128.0 MiB"), "{said}");
    assert_eq!(controller.model.settings.as_ref().unwrap().rank, rank);

    // The other drive keeps none, and has no button.
    laid_out(&mut controller, size);
    controller.change_setting(Some(rank + 1), Step::Act);
    assert!(
        controller
            .model
            .settings
            .as_ref()
            .unwrap()
            .enlarging
            .is_none()
    );
    controller.close_settings();
    assert!(controller.model.settings.is_none());
}

#[test]
fn the_settings_open_over_the_page_and_give_the_focus_back() {
    use crate::chrome::Hit;
    use crate::input::{SettingsControl, Step};
    use crate::uia::AccessId;
    use gigasift_app::{RowMove, settings::Theme};

    let size = (1000, 900);
    let mut controller = controller();
    open(&mut controller);
    controller.model.focus = Focus::OpenSettings;
    let layout = laid_out(&mut controller, size);
    let button = layout.focus_hit(&controller.model, Focus::OpenSettings);
    assert!(button == Some(Hit::OpenSettings));

    let layout = open_settings(&mut controller, size);
    let model = &controller.model;
    assert_eq!(model.focus, Focus::Settings(SettingsControl::List));
    assert!(!model.can_search() && !model.can_seek());
    assert!(!model.can_use_rows() && !model.can_open_journal());
    // Nothing differs from the initial values.
    let reset = Focus::Settings(SettingsControl::Reset);
    assert!(!layout.focus_order(model).contains(&reset));

    // The theme, by keys.
    assert_eq!(model.view.settings.theme, Theme::System);
    controller.change_setting(None, Step::Less);
    assert_eq!(controller.model.view.settings.theme, Theme::System);
    controller.change_setting(None, Step::More);
    assert_eq!(controller.model.view.settings.theme, Theme::Light);
    controller.change_setting(None, Step::More);
    controller.change_setting(None, Step::More);
    assert_eq!(controller.model.view.settings.theme, Theme::Dark);

    // The question at the start, then over a heading to the duplicates.
    let down = |controller: &mut Controller| {
        let model = &mut controller.model;
        let page = model.settings.as_mut().unwrap();
        page.navigate(&model.view, RowMove::Down);
        page.rank
    };
    assert_eq!(down(&mut controller), 2);
    controller.change_setting(None, Step::Act);
    assert!(!controller.model.view.settings.ask_for_rights);
    assert_eq!(down(&mut controller), 4);

    let layout = laid_out(&mut controller, size);
    let model = &controller.model;
    assert!(layout.focus_order(model).contains(&reset));
    let dpi = crate::metrics::Dpi::new(96);
    let snapshot = accessible_picture(model, &layout, dpi, size);
    assert_eq!(snapshot.focused, Some(AccessId::SettingsRow(4)));
    let ask = snapshot.node(AccessId::SettingsStep(2, Step::Act)).unwrap();
    assert_eq!(ask.check, CheckState::Empty);
    let more = snapshot
        .node(AccessId::SettingsStep(1, Step::More))
        .unwrap();
    assert!(!more.enabled, "dark is the last theme");

    controller.reset_settings();
    assert!(controller.model.view.settings.is_initial());
    controller.close_settings();
    assert_eq!(controller.model.focus, Focus::OpenSettings);
    assert!(controller.model.can_search());
}

#[test]
fn the_mouse_changes_the_setting_it_points_at() {
    use crate::{
        chrome::Hit,
        input::Step,
        metrics::Point,
        uia::{AccessId, AccessKind},
    };

    let size = (1000, 900);
    let mut controller = controller();
    open(&mut controller);
    let layout = open_settings(&mut controller, size);
    let model = &controller.model;
    let dpi = crate::metrics::Dpi::new(96);
    let snapshot = accessible_picture(model, &layout, dpi, size);
    let mut steps = 0;
    for node in &snapshot.nodes {
        let AccessId::SettingsStep(rank, step) = node.id else {
            continue;
        };
        steps += 1;
        let point = Point {
            x: (node.bounds.left + node.bounds.right) as f32 / 2.0 + 390.0,
            y: (node.bounds.top + node.bounds.bottom) as f32 / 2.0 - 240.0,
        };
        let hit = layout.hit(model, point);
        let expected = node.enabled.then_some(Hit::Setting(rank, step));
        assert!(hit == expected, "{:?}", node.id);
        assert_eq!(node.kind == AccessKind::CheckBox, step == Step::Act);
    }
    // The theme and eleven amounts, with two buttons each, and a box.
    assert_eq!(steps, 25);
}

#[test]
fn an_ignored_item_can_be_suggested_again() {
    use crate::input::Step;
    use gigasift_app::{RowMove, settings::SettingChange};

    let size = (600, 450);
    let mut controller = controller();
    open(&mut controller);
    controller.apply_setting(SettingChange::Ignore("C:\\Studio".into()));
    open_settings(&mut controller, size);
    let model = &mut controller.model;
    let page = model.settings.as_mut().unwrap();
    page.navigate(&model.view, RowMove::End);
    assert_eq!(page.scroll.first, page.scroll.end());
    assert_eq!(page.rank, page.scroll.total - 1);
    // Over what is said of the program.
    page.navigate(&model.view, RowMove::Up);
    page.navigate(&model.view, RowMove::Up);
    controller.change_setting(None, Step::Act);
    assert!(controller.model.view.settings.ignored().is_empty());
    // What says that nothing is ignored takes its place, and does nothing.
    laid_out(&mut controller, size);
    controller.change_setting(None, Step::Act);
    assert!(controller.model.view.settings.is_initial());
}
