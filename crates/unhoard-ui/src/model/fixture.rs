use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use unhoard_app::{
    Row,
    host::{
        Host, HostError, LocalDateTime, OpenedScan, ScanSignals, SkippedVolume, VolumeInfo,
        VolumeKey, VolumeKind, VolumeListing, VolumeSkipReason,
    },
    start_worker,
};
use unhoard_core::{
    record::{Flags, Link, Record},
    scan::{Method, ScanOutcome},
    snapshot::SnapshotMeta,
    tree::TreeBuilder,
};

use super::*;

#[derive(Default)]
pub(crate) struct Fixture {
    gate: Option<Arc<AtomicBool>>,
    save_gate: Option<Arc<AtomicBool>>,
    discard: bool,
    cancel_refresh: bool,
    panic_on_refresh: bool,
    many_drives: bool,
    wide_rows: Option<u64>,
    leading_rows: u64,
    walk: bool,
    selection_folders: bool,
}

impl Host for Fixture {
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
        false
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
        let mut builder = TreeBuilder::new(1, b"Sample archive from the winter workshop");
        if let Some(count) = self.wide_rows {
            for id in 2..count + 2 {
                let name = format!("Row {id:06}");
                add(&mut builder, id, 1, name.as_bytes(), id, false);
            }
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
        if self.cancel_refresh {
            return Err(HostError::Cancelled);
        }
        if self.discard {
            scan.outcome = None;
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

    fn display_path(&self, parts: &[Vec<u8>]) -> String {
        parts
            .iter()
            .map(|name| unhoard_app::display::display_name(name))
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
    let intent = elevation_intent(ElevationState::FirstStart, ElevationInput::Shown);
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

fn picture_scenes(locale: Locale) -> [(&'static str, Model); 20] {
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
    controller.sort(unhoard_app::SortColumn::Name);
    until(&mut controller, |model| {
        model.pages.shown.as_ref().unwrap().revision != revision
    });
    let sorted = controller.model.clone();
    controller.sort(unhoard_app::SortColumn::Allocated);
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
    [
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
}

fn picture_size(scene: &str, dpi: crate::metrics::Dpi) -> (u32, u32) {
    let width = if scene.ends_with("narrow") {
        450.0
    } else if scene == "tooltip" {
        550.0
    } else {
        1000.0
    };
    (dpi.pixels(width) as u32, dpi.pixels(670.0) as u32)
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
fn search_and_folders_share_the_same_check_state() {
    use crate::{
        chrome::Layout,
        gfx::Text,
        input::{Key, key_intent, row_command},
        metrics::{Dpi, Point},
    };
    use unhoard_app::CheckState;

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
    use unhoard_app::text::{TextKey, text};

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
                unhoard_app::SortColumn::Name,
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
            ) == Some(Hit::Header(unhoard_app::SortColumn::Name))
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
    controller.command(Command::Navigate(unhoard_app::RowMove::End));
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
    use unhoard_app::text::{TextKey, text};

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
    use unhoard_app::{Page, SortColumn, text::format_size};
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
    let (dpi, mut text, size) = (Dpi::new(144), Text::new().unwrap(), (1650, 2502));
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
    if std::env::var_os("UNHOARD_MEASURE").is_some() {
        assert!(p[1] <= 16.7, "frame p95 {:.3} ms exceeds 16.7 ms", p[1]);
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

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/unhoard-ui-pictures");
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
    for (language, locale) in [("en", Locale::En), ("it", Locale::It)] {
        let scenes = picture_scenes(locale);
        for dpi_value in [96, 144] {
            let dpi = Dpi::new(dpi_value);
            for (name, theme) in themes {
                for (scene, model) in &scenes {
                    let scene = *scene;
                    let size = picture_size(scene, dpi);
                    let layout = Layout::new(size, dpi, model, &mut measure);
                    let mut view = model.clone();
                    if scene == "focus-button" {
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
                    chrome::paint(&mut graphics, &layout, &view, theme, false, pointer).unwrap();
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
                                    layout.help_at(&view, Point { x: x as f32, y }, &mut measure)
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
        }
    }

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
