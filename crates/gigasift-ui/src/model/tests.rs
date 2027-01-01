use super::*;
use gigasift_app::{Page, Viewport, host::VolumeSkipReason};
use gigasift_core::scan::{FullScanReason, Method};

fn page(first: u64, total: u64) -> Page {
    Page {
        sort: SortOrder::default(),
        first,
        total,
        generation: 1,
        revision: 1,
        rows: Vec::new(),
    }
}

#[test]
fn rapid_scroll_keeps_the_old_page_until_the_requested_page_arrives() {
    let mut pages = PageWindow::default();
    pages.resize(4);
    pages.receive(page(0, 100));
    pages.scroll.move_to(40);
    pages.scroll.move_to(70);
    pages.receive(page(40, 100));
    assert_eq!(pages.shown.as_ref().unwrap().first, 0);
    pages.receive(page(70, 100));
    assert_eq!(pages.shown.as_ref().unwrap().first, 70);
}

#[test]
fn a_short_page_leaves_empty_slots_and_resize_requests_the_new_capacity() {
    let mut pages = PageWindow::default();
    pages.resize(4);
    let mut short = page(0, 1);
    short.rows.push(fixture::first_row());
    pages.receive(short);
    assert!(pages.row(0).is_some());
    assert_eq!(pages.row(1), None);
    assert!(pages.resize(10));
    assert_eq!(
        pages.request(),
        Viewport {
            first: 0,
            limit: 10
        }
    );
    assert_eq!(pages.shown.as_ref().unwrap().rows.len(), 1);
}

#[test]
fn dragging_the_scrollbar_reaches_the_last_row_at_each_dpi() {
    use crate::{grid::viewport_for, metrics::Rect};
    for dpi in [96, 144, 192] {
        let mut scroll = Scroll {
            total: 300_001,
            limit: viewport_for(0, dpi, dpi).limit,
            ..Default::default()
        };
        let body = Rect::new(0.0, 0.0, 640.0, 96.0);
        scroll.grab = Some(12.0);
        assert!(scroll.drag(body, 95.0));
        assert_eq!(scroll.first + u64::from(scroll.limit) - 1, 300_000);
    }
}

#[test]
fn wheel_keeps_partial_steps_in_both_directions() {
    let mut pages = PageWindow::default();
    pages.receive(page(0, 100));
    for _ in 0..3 {
        assert!(!pages.scroll.wheel(-30, 3));
    }
    assert!(pages.scroll.wheel(-30, 3));
    assert_eq!(pages.scroll.first, 3);
    assert!(!pages.scroll.wheel(60, 3));
    assert!(pages.scroll.wheel(60, 3));
    assert_eq!(pages.scroll.first, 0);
}

#[test]
fn closing_a_branch_above_the_viewport_repages_at_the_new_end() {
    let mut pages = PageWindow::default();
    pages.resize(4);
    pages.receive(page(0, 100));
    pages.scroll.move_to(96);
    pages.receive(page(96, 100));
    assert!(pages.receive(page(96, 10)));
    assert_eq!(pages.request().first, 6);
    assert_eq!(pages.shown.as_ref().unwrap().first, 96);
    pages.receive(page(6, 10));
    assert_eq!(pages.shown.as_ref().unwrap().first, 6);
}

#[test]
fn a_full_action_waits_for_space_and_retries_in_order() {
    let mut actions = Actions::default();
    let mut attempts = Vec::new();
    actions.send(Command::ListVolumes, |command| {
        attempts.push(command.clone());
        Submit::Full(command)
    });
    actions.send(Command::Refresh, |_| panic!("sent before ActionSpace"));
    actions.space(|command| {
        attempts.push(command);
        Submit::Accepted
    });
    assert_eq!(
        attempts,
        [Command::ListVolumes, Command::ListVolumes, Command::Refresh]
    );
}

#[test]
fn rapid_typing_submits_only_the_latest_query() {
    let start = Instant::now();
    let mut search = Debounce::default();
    search.edit("a".into(), start);
    search.edit("ab".into(), start + Duration::from_millis(40));
    search.edit("abc".into(), start + Duration::from_millis(80));
    assert_eq!(search.take(start + SEARCH_PAUSE), None);
    assert_eq!(
        search
            .take(start + SEARCH_PAUSE + Duration::from_millis(80))
            .as_deref(),
        Some("abc")
    );
    assert_eq!(search.take(start + Duration::from_secs(2)), None);
}

#[test]
fn failed_refresh_keeps_the_previous_rows_and_shows_the_error() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let mut before = controller.model.pages.shown.clone().unwrap();
    for row in &mut before.rows {
        row.check = gigasift_app::CheckState::Unavailable;
    }
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    fixture::until(&mut controller, |model| model.view.phase == Phase::Error);
    assert!(controller.model.view.previous);
    assert_eq!(controller.model.view.error, Some(Problem::ReadFailed));
    assert_eq!(controller.model.pages.shown.as_ref(), Some(&before));
}

#[test]
fn skipped_volume_has_a_reason_and_cannot_start_a_scan() {
    let mut controller = fixture::controller();
    fixture::until(&mut controller, |model| model.listed);
    let model = &controller.model;
    assert_eq!(
        model.view.volumes.skipped[0].reason,
        VolumeSkipReason::Locked
    );
    assert_eq!(model.volume_at(1), None);
    assert!(matches!(
        model.volume_at(0),
        Some(ScanTarget::Volume { .. })
    ));
}

#[test]
fn clearing_search_restores_the_scrolled_view_after_geometry() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    assert!(controller.model.pages.scroll.move_to(50));
    controller.request_page();
    fixture::until(&mut controller, |model| {
        model.pages.shown.as_ref().unwrap().first == 50
    });
    let start = Instant::now();
    controller.edit("a".into(), start);
    controller.edit("archive".into(), start + Duration::from_millis(40));
    controller.search_tick(start + SEARCH_PAUSE);
    assert!(controller.search_due().is_some());
    assert!(!controller.model.search_active);
    controller.search_tick(start + SEARCH_PAUSE + Duration::from_millis(40));
    fixture::until(&mut controller, |model| {
        model.pages.shown.as_ref().unwrap().total == 2
    });

    let now = Instant::now();
    controller.edit(String::new(), now);
    controller.search_tick(now + SEARCH_PAUSE);
    controller.geometry(25, 8);
    assert_eq!(controller.model.pages.request().first, 50);
    fixture::until(&mut controller, |model| {
        !model.waiting_query && model.pages.shown.as_ref().unwrap().first == 50
    });
}

#[test]
fn return_pauses_after_open_and_coalesces_with_f5() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let now = Instant::now();
    let session = controller.model.view.session;
    controller.refresh(RefreshTrigger::Return, now);
    assert_eq!(controller.model.view.session, session);
    controller.refresh(RefreshTrigger::Internal, now + RETURN_PAUSE);
    assert_eq!(controller.model.view.session, session);
    controller.refresh(RefreshTrigger::Return, now + RETURN_PAUSE);
    assert_eq!(controller.model.view.session, session + 1);
    for _ in 0..3 {
        controller.refresh(RefreshTrigger::Return, now + RETURN_PAUSE);
        controller.refresh(RefreshTrigger::Manual, now + RETURN_PAUSE);
    }
    assert_eq!(controller.model.view.session, session + 1);
    fixture::until(&mut controller, |model| {
        model.view.session == session + 2 && model.view.phase == Phase::Error
    });
    assert!(!controller.model.refresh_pending);
}

#[test]
fn back_clears_refresh_state() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    assert!(controller.model.refreshing);
    controller.back();
    assert!(!controller.model.refreshing);
}

#[test]
fn back_hides_stale_scan_errors_but_keeps_worker_failure() {
    for mut controller in [
        fixture::controller(),
        fixture::discarding_controller(Locale::En),
    ] {
        fixture::open(&mut controller);
        controller.refresh(RefreshTrigger::Manual, Instant::now());
        fixture::until(&mut controller, |model| model.view.phase == Phase::Error);
        controller.back();
        assert!(controller.model.notices().is_empty());
        assert!(controller.model.choose);
        controller.model.closed();
        assert_eq!(
            controller.model.notices(),
            [gigasift_app::text::TextKey::Problem(Problem::WorkerStopped)]
        );
    }
}

#[test]
fn saving_takes_no_space_from_the_rows_and_blocks_another_refresh() {
    use std::sync::atomic::Ordering;
    let (mut controller, gate) = fixture::saving_controller();
    fixture::open(&mut controller);
    fixture::until(&mut controller, |model| model.view.phase == Phase::Saving);
    let notices = controller.model.notices();
    let session = controller.model.view.session;
    controller.refresh(RefreshTrigger::Return, Instant::now() + RETURN_PAUSE);
    gate.store(true, Ordering::Release);
    assert!(notices.is_empty());
    assert_eq!(controller.model.view.session, session);
}

#[test]
fn notice_takes_only_its_own_space_below_the_rows() {
    use crate::{chrome::Layout, gfx::Text, metrics::Dpi};
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let mut measure = Text::new().unwrap();
    let mut layout = |model: &Model| Layout::new((1000, 670), Dpi::new(96), model, &mut measure);
    let ready = layout(&controller.model);
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    fixture::until(&mut controller, |model| model.view.phase == Phase::Error);
    let failed = layout(&controller.model);
    assert_eq!(ready.notices.height(), 0.0);
    assert!(failed.notices.height() > 0.0);
    assert_eq!(ready.grid.body.top, failed.grid.body.top);
    assert!(ready.grid.limit > failed.grid.limit);
    assert!(failed.grid.body.bottom <= failed.notices.top);
    assert!(failed.notices.bottom <= failed.status.top);
    controller.back();
    let drives = layout(&controller.model);
    assert_eq!(drives.notices.height(), 0.0);
    assert!(drives.volume_limit >= 7);
    controller.model.closed();
    let stopped = layout(&controller.model);
    assert!(stopped.notices.height() > 0.0);
    assert!(stopped.volumes.bottom <= stopped.notices.top);
}

#[test]
fn italian_rows_use_decimal_commas() {
    let mut controller = fixture::controller_in(Locale::It);
    fixture::open(&mut controller);
    let row = controller.model.pages.row(0).unwrap();
    assert_eq!(row.cells.allocated, "48,0 GiB");
    assert_eq!(row.cells.share, "78,57%");
}

#[test]
fn search_edit_centers_a_single_line_inside_the_pill() {
    use crate::{chrome::Layout, gfx::Text, metrics::Dpi};

    let controller = fixture::controller();
    let mut measure = Text::new().unwrap();
    for dpi in [96, 144, 192].map(Dpi::new) {
        let layout = Layout::new((1200, 800), dpi, &controller.model, &mut measure);
        assert_eq!(layout.edit.height(), 18.0);
        assert_eq!(
            layout.edit.top - layout.search.top,
            layout.search.bottom - layout.edit.bottom
        );
    }
}

#[test]
fn resize_shows_worker_failure_in_the_same_layout() {
    use crate::{
        chrome::Layout,
        gfx::Text,
        metrics::{Dpi, Point},
    };

    let mut controller = fixture::stopped_controller();
    let mut measure = Text::new().unwrap();
    assert_eq!(controller.model.view.error, None);
    let layout = Layout::for_controller((1000, 670), Dpi::new(96), &mut controller, &mut measure);

    assert_eq!(controller.model.view.error, Some(Problem::WorkerStopped));
    assert!(layout.notices.height() > 0.0);
    assert_eq!(controller.model.pages.scroll.limit, layout.grid.limit);
    let action = Point {
        x: layout.action.left + 1.0,
        y: layout.action.top + 1.0,
    };
    assert!(layout.hit(&controller.model, action).is_none());
}

#[test]
fn a_refresh_and_a_first_scan_leave_the_rows_as_they_are() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    for reason in [FullScanReason::NoSnapshot, FullScanReason::HistoryLost] {
        controller
            .model
            .view
            .scan
            .as_mut()
            .unwrap()
            .full_scan_reason = Some(reason);
        assert!(controller.model.notices().is_empty());
    }
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    assert_eq!(controller.model.view.phase, Phase::Refreshing);
    assert!(controller.model.notices().is_empty());
}

#[test]
fn return_refreshes_only_a_scan_that_can_read_its_changes() {
    for (method, sessions) in [(Method::FileIndex, 1), (Method::Walk, 0)] {
        let mut controller = fixture::controller();
        fixture::open(&mut controller);
        controller.model.view.scan.as_mut().unwrap().method = method;
        let session = controller.model.view.session;
        controller.refresh(RefreshTrigger::Return, Instant::now() + RETURN_PAUSE);
        assert_eq!(controller.model.view.session, session + sessions);
    }
}

#[test]
fn rapid_keys_cross_many_pages_without_waiting_for_pages() {
    use gigasift_app::RowMove::*;
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    controller.geometry(4, 8);
    let initial = controller.model.current;
    for movement in std::iter::repeat_n(Down, 36).chain([PageDown, Up]) {
        controller.command(Command::Navigate(movement));
    }
    fixture::until(&mut controller, |model| {
        model.current != initial && model.pages.shown.as_ref().unwrap().first == 37
    });
    assert_eq!(
        controller.model.current,
        controller.model.pages.row(2).map(|row| row.key)
    );
}

#[test]
fn keyboard_and_mouse_share_the_folder_intents() {
    use crate::input::{Key, ROW_ACTIONS, key_intent, row_command, row_intent};
    use gigasift_app::RowMove::{Left, Right};

    let mut controller = fixture::controller_with_leading_rows(12);
    fixture::open(&mut controller);
    controller.model.focus = crate::input::Focus::List;
    let folder = controller.model.pages.row(12).unwrap();
    assert_eq!(folder.cells.name, "Studio");
    let parent = folder.key;
    let send = |controller: &mut Controller, movement| {
        let intent = key_intent(Key::Move(movement), controller.model.input_state()).unwrap();
        controller.command(row_command(intent).unwrap());
    };
    let revision = controller.model.pages.shown.as_ref().unwrap().revision;
    controller.command(Command::SetCurrent(parent));
    send(&mut controller, Right);
    fixture::until(&mut controller, |model| {
        model.pages.row(12).is_some_and(|row| row.open)
    });
    assert_eq!(controller.model.current, Some(parent));
    assert_eq!(
        controller.model.pages.shown.as_ref().unwrap().revision,
        revision + 1
    );
    let child = controller.model.pages.row(13).unwrap().key;
    send(&mut controller, Right);
    fixture::until(&mut controller, |model| model.current == Some(child));
    send(&mut controller, Left);
    fixture::until(&mut controller, |model| model.current == Some(parent));
    controller.command(row_command(row_intent(parent, true, false, false)).unwrap());
    fixture::until(&mut controller, |model| {
        model.pages.row(12).is_some_and(|row| !row.open)
    });
    assert_eq!(controller.model.current, Some(parent));
    assert_eq!(
        controller.model.pages.shown.as_ref().unwrap().revision,
        revision + 2
    );
    assert_eq!(
        key_intent(Key::ContextMenu, controller.model.input_state()),
        Some(crate::input::InputIntent::RowMenu(None))
    );
    assert_eq!(ROW_ACTIONS, [PathAction::OpenInExplorer, PathAction::Copy]);
}

#[test]
fn left_at_the_root_stays_on_the_top_level_row() {
    use crate::input::{InputState, Key, key_intent, row_command, row_intent};
    use gigasift_app::RowMove::*;
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let parent = controller.model.pages.row(0).unwrap().key;
    let folder_input = InputState {
        can_use_rows: true,
        ..Default::default()
    };
    let send_key = |controller: &mut Controller, movement| {
        let intent = key_intent(Key::Move(movement), folder_input).unwrap();
        controller.command(row_command(intent).unwrap());
    };
    send_key(&mut controller, Right);
    fixture::until(&mut controller, |model| model.pages.row(0).unwrap().open);
    assert_eq!(controller.model.pages.shown.as_ref().unwrap().revision, 1);
    let child = controller.model.pages.row(1).unwrap().key;
    send_key(&mut controller, Right);
    fixture::until(&mut controller, |model| model.current == Some(child));
    send_key(&mut controller, Left);
    fixture::until(&mut controller, |model| model.current == Some(parent));
    send_key(&mut controller, Left);
    send_key(&mut controller, Left);
    fixture::until(&mut controller, |model| {
        model.pages.shown.as_ref().unwrap().revision == 2
    });
    controller.command(row_command(row_intent(parent, true, false, false)).unwrap());
    fixture::until(&mut controller, |model| model.pages.row(0).unwrap().open);
    assert_eq!(controller.model.pages.shown.as_ref().unwrap().revision, 3);
    send_key(&mut controller, Left);
    fixture::until(&mut controller, |model| !model.pages.row(0).unwrap().open);
    assert_eq!(controller.model.current, Some(parent));
}

#[test]
fn home_and_end_seek_across_299997_rows() {
    use gigasift_app::RowMove::*;
    let mut controller = fixture::wide_controller(299_997);
    fixture::open(&mut controller);
    let first = controller.model.current;
    controller.command(Command::Navigate(End));
    fixture::until(&mut controller, |model| {
        model.pages.shown.as_ref().unwrap().first == 299_972
    });
    assert_eq!(
        controller.model.current,
        controller.model.pages.row(24).map(|row| row.key)
    );
    controller.command(Command::Navigate(Home));
    fixture::until(&mut controller, |model| model.current == first);
    assert_eq!(controller.model.pages.shown.as_ref().unwrap().first, 0);
}

#[test]
fn sorting_each_header_returns_to_the_top_and_keeps_the_current_row() {
    use crate::{grid::COLUMNS, input::next_sort};
    use gigasift_app::{RowMove, SortOrder};
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let current = controller.model.pages.row(3).unwrap().key;
    controller.command(Command::SetCurrent(current));
    fixture::until(&mut controller, |model| model.current == Some(current));
    let mut sort = SortOrder::default();
    for column in COLUMNS {
        for _ in 0..2 {
            controller.command(Command::Navigate(RowMove::End));
            fixture::until(&mut controller, |model| {
                model.pages.shown.as_ref().unwrap().first > 0
            });
            controller.command(Command::SetCurrent(current));
            sort = next_sort(sort, column);
            controller.command(Command::SetSort(sort));
            fixture::until(&mut controller, |model| {
                model.pages.shown.as_ref().unwrap().first == 0
            });
            assert_eq!(controller.model.current, Some(current));
        }
    }
}

#[test]
fn retained_rows_keep_their_arrow_until_the_sorted_page_arrives() {
    use gigasift_app::SortColumn;
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    fixture::until(&mut controller, |model| model.view.phase == Phase::Error);
    assert!(controller.model.previous());
    let before = controller.model.displayed_sort();
    let first = controller.model.current;
    controller.sort(SortColumn::Name);
    controller.sort(SortColumn::Name);
    controller.sort(SortColumn::Name);
    assert_eq!(controller.model.displayed_sort(), before);
    assert_eq!(controller.model.pages.row(0).unwrap().key, first.unwrap());
    fixture::until(&mut controller, |model| {
        model
            .pages
            .row(0)
            .is_some_and(|row| row.cells.name == "Illustrations")
    });
    assert!(controller.model.previous());
    assert_eq!(controller.model.current, first);
    assert_eq!(controller.model.pages.shown.as_ref().unwrap().first, 0);
    assert_eq!(
        controller.model.displayed_sort(),
        SortOrder {
            column: SortColumn::Name,
            descending: false
        }
    );
}

#[test]
fn worker_stopped_disables_headers_and_picker_even_before_the_layout_changes() {
    use crate::{
        chrome::Layout,
        gfx::Text,
        input::Focus,
        metrics::{Dpi, Point},
    };
    use gigasift_app::SortColumn;
    let mut controller = fixture::stopped_controller();
    let mut measure = Text::new().unwrap();
    let layout = Layout::new((1000, 670), Dpi::new(96), &controller.model, &mut measure);
    let header = layout.grid.columns[0].unwrap();
    let picker = layout.choose_folder.unwrap();
    assert!(
        layout
            .focus_order(&controller.model)
            .contains(&Focus::ChooseFolder)
    );
    let before = controller.model.sort;
    fixture::until(&mut controller, |model| {
        model.view.error == Some(Problem::WorkerStopped)
    });
    for (focus, rect) in [
        (Focus::Header(SortColumn::Name), header),
        (Focus::ChooseFolder, picker),
    ] {
        controller.model.focus = focus;
        assert!(
            layout
                .focus_hit(&controller.model, controller.model.focus)
                .is_none()
        );
        assert!(!layout.focus_order(&controller.model).contains(&focus));
        assert!(
            layout
                .hit(
                    &controller.model,
                    Point {
                        x: rect.left + 5.0,
                        y: rect.top + 5.0
                    }
                )
                .is_none()
        );
    }
    controller.sort(SortColumn::Name);
    assert_eq!(controller.model.sort, before);
}

#[test]
fn resizing_during_sort_keeps_the_sorted_page_at_the_top() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    controller.command(Command::Navigate(gigasift_app::RowMove::End));
    fixture::until(&mut controller, |model| {
        model.pages.shown.as_ref().unwrap().first > 0
    });
    controller.sort(gigasift_app::SortColumn::Name);
    controller.geometry(26, 8);
    fixture::until(&mut controller, |model| {
        model.displayed_sort().column == gigasift_app::SortColumn::Name
    });
    assert_eq!(controller.model.pages.shown.as_ref().unwrap().first, 0);
}

#[test]
fn a_successful_shell_request_clears_the_previous_failure() {
    let mut controller = fixture::controller();
    controller.shell_result(Err(TextKey::OpenInExplorerFailed));
    assert_eq!(
        controller.model.shell_notice,
        Some(TextKey::OpenInExplorerFailed)
    );
    controller.shell_result(Ok(()));
    assert_eq!(controller.model.shell_notice, None);
}

#[test]
fn manual_refresh_clears_the_previous_shell_notice() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    controller.model.shell_notice = Some(TextKey::CopyPathFailed);
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    assert_eq!(controller.model.shell_notice, None);
}

#[test]
fn disabled_search_is_skipped_in_both_tab_directions() {
    use crate::input::{Focus::*, tab_focus};
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let mut model = controller.model;
    let mut measure = crate::gfx::Text::new().unwrap();
    let dpi = crate::metrics::Dpi::new(96);
    let enabled =
        crate::chrome::Layout::new((1000, 670), dpi, &model, &mut measure).focus_order(&model);
    model.view.phase = Phase::Refreshing;
    let disabled =
        crate::chrome::Layout::new((1000, 670), dpi, &model, &mut measure).focus_order(&model);
    assert_eq!(tab_focus(&enabled, ChooseFolder, false), Search);
    assert_eq!(tab_focus(&disabled, ChooseFolder, false), Action);
    assert_eq!(tab_focus(&disabled, Action, true), ChooseFolder);
}

#[test]
fn closing_during_the_picker_discards_its_answer() {
    assert_eq!(picker_result(false, Ok(Some(b"X:".to_vec()))), None);
    assert_eq!(
        picker_result(false, Err(std::io::ErrorKind::InvalidInput.into())),
        None
    );
}

#[test]
fn a_cancelled_picker_changes_nothing_and_makes_no_refresh() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let before = controller.model.view.clone();
    let now = Instant::now() + RETURN_PAUSE;
    assert!(!controller.activated(true, now));
    if let Some(result) = picker_result(true, Ok(None)) {
        controller.open(result.expect("cancel is not a failure"));
    }
    assert!(controller.actions.0.is_empty());
    assert_eq!(controller.model.view, before);
    assert!(!controller.model.refreshing);
    assert!(!controller.model.refresh_pending);
    assert!(controller.activated(false, now));
    assert!(controller.model.refreshing);
}

#[test]
fn a_menu_cannot_act_after_its_row_disappears() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let parent = controller.model.pages.row(0).unwrap().key;
    controller.command(Command::SetOpen {
        row: parent,
        open: true,
    });
    fixture::until(&mut controller, |model| model.pages.row(0).unwrap().open);
    let child = controller.model.pages.row(1).unwrap().key;
    let pending = MenuRow {
        key: child,
        session: controller.model.view.session,
        visible: true,
    };
    controller.command(Command::SetOpen {
        row: parent,
        open: false,
    });
    fixture::until(&mut controller, |model| !model.pages.row(0).unwrap().open);
    assert_eq!(
        pending.command(&controller.model, gigasift_app::PathAction::Copy),
        None
    );
}

#[test]
fn the_worker_returns_path_parts_for_a_live_row() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let row = controller.model.pages.row(0).unwrap().key;
    controller.command(Command::RowPath {
        row,
        action: PathAction::OpenInExplorer,
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let (_, _, mut requests) = controller.events(Instant::now());
        if let Some(request) = requests.pop() {
            assert_eq!(request.session, controller.model.view.session);
            let crate::background::ShellTask::Path {
                parts,
                folder,
                action,
            } = request.task
            else {
                panic!("expected a path");
            };
            assert_eq!(action, PathAction::OpenInExplorer);
            assert!(folder);
            assert_eq!(
                parts,
                [
                    b"Sample archive from the winter workshop".to_vec(),
                    b"Studio".to_vec()
                ]
            );
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn sorting_waits_for_a_running_refresh() {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let before = controller.model.sort;
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    controller.model.pages.scroll.first = 5;
    controller.sort(SortColumn::Name);
    assert_eq!(controller.model.sort, before);
    assert_eq!(controller.model.pages.scroll.first, 5);
}

#[test]
fn focus_shows_in_an_active_window_after_a_key_and_always_in_the_search_field() {
    let mut model = Model::new(Locale::En);
    for (focus, keyboard, active, shown) in [
        (Focus::Back, false, true, false),
        (Focus::Back, true, true, true),
        (Focus::Back, true, false, false),
        (Focus::Search, false, true, true),
        (Focus::Search, true, false, false),
    ] {
        model.focus = focus;
        model.keyboard_focus = keyboard;
        model.active = active;
        assert_eq!(model.focus_indicator(focus), shown);
    }
}
