use super::*;
use crate::input::Focus;
use unhoard_app::{RowKey, ScanProgress, ViewState, Viewport, text::Locale};
use windows_core::Interface;

fn snapshot(row: u32, items: u64) -> Arc<AccessSnapshot> {
    let button = AccessId::Control(Focus::ChooseFolder);
    let mut node = AccessNode::new(
        button,
        AccessKind::Button,
        "Choose folder".into(),
        AccessBounds::default(),
    );
    node.enabled = false;
    node.tab = Some(Focus::ChooseFolder);
    let mut snapshot = accessibility_snapshot(
        ViewState {
            progress: Some(ScanProgress { items, bytes: None }),
            ..Default::default()
        },
        AccessLayout {
            locale: Locale::En,
            window: AccessBounds::default(),
            nodes: vec![node],
            focus: None,
            viewport: Viewport { first: 0, limit: 1 },
            row_bounds: AccessBounds::default(),
            row_height: 24,
            can_use_rows: false,
            total_drives: 0,
            native_focus: false,
            search_hit: None,
            status: String::new(),
            notices: String::new(),
        },
    );
    snapshot.focused = Some(AccessId::Row {
        session: 1,
        key: RowKey::new(1, row),
    });
    Arc::new(snapshot)
}

#[test]
fn no_events_without_a_listener_and_one_per_current_row_change() {
    let now = Instant::now();
    let mut events = Events::default();
    events.start(snapshot(0, 0), now);
    let silent = events.observe(None, now);
    assert!(
        silent.focus.is_none()
            && silent.selection.is_none()
            && silent.message.is_none()
            && !silent.structure
    );
    assert_eq!(
        events.observe(Some(snapshot(1, 0)), now).focus,
        snapshot(1, 0).focused
    );
    assert_eq!(events.observe(Some(snapshot(1, 1)), now).focus, None);
}

#[test]
fn a_thousand_progress_steps_produce_at_most_one_announcement_per_second() {
    let now = Instant::now();
    let mut events = Events::default();
    events.start(snapshot(0, 0), now);
    let count = (1..=1000)
        .filter(|&item| {
            events
                .observe(
                    Some(snapshot(0, item)),
                    now + Duration::from_millis(item * 2),
                )
                .message
                .is_some()
        })
        .count();
    assert_eq!(count, 2);
}

#[test]
fn disabled_and_disconnected_providers_return_the_uia_errors() {
    let mut bridge = Bridge::new(std::ptr::null_mut(), std::ptr::null_mut());
    bridge.test_snapshot = Some(snapshot(0, 0));
    let bridge = Arc::new(bridge);
    let root = providers::root(Arc::clone(&bridge));
    let button = providers::simple(&bridge, AccessId::Control(Focus::ChooseFolder)).unwrap();
    let invoke: IInvokeProvider = button.cast().unwrap();
    let root_fragment: IRawElementProviderFragment = root.cast().unwrap();
    // SAFETY: These COM calls run on the provider's thread against the synthetic snapshot.
    unsafe {
        root_fragment.BoundingRectangle().unwrap();
        assert_eq!(
            invoke.Invoke().unwrap_err().code().0,
            UIA_E_ELEMENTNOTENABLED as i32
        );
        bridge.alive.store(false, Ordering::Release);
        assert_eq!(
            invoke.Invoke().unwrap_err().code().0,
            UIA_E_ELEMENTNOTAVAILABLE as i32
        );
        assert_eq!(
            root_fragment.BoundingRectangle().err().unwrap().code().0,
            UIA_E_ELEMENTNOTAVAILABLE as i32
        );
        assert_eq!(
            button.ProviderOptions().unwrap_err().code().0,
            UIA_E_ELEMENTNOTAVAILABLE as i32
        );
    }
}

#[test]
fn the_com_scroll_pattern_requests_viewports_at_start_middle_and_end() {
    use crate::input::InputIntent;
    use unhoard_app::{Page, Row, RowCells};

    let list_id = AccessId::List {
        session: 8,
        drives: false,
    };
    let row_id = AccessId::Row {
        session: 8,
        key: RowKey::new(1, 0),
    };
    for (total, ranks) in [(300_001, [0, 149_989, 299_977]), (1, [0, 0, 0])] {
        let bounds = AccessBounds {
            left: 18,
            top: 95,
            right: 620,
            bottom: 671,
        };
        let mut list = AccessNode::new(list_id, AccessKind::Tree, "Folders".into(), bounds);
        list.tab = Some(Focus::List);
        let row = Row {
            key: RowKey::new(1, 0),
            depth: 2,
            is_directory: true,
            expandable: true,
            open: false,
            folder_path: None,
            allocated: 1,
            share: None,
            files: 1,
            modified: None,
            cells: RowCells {
                name: "Sample".into(),
                allocated: "1 B".into(),
                share: "?".into(),
                files: "1".into(),
                modified: "?".into(),
            },
        };
        let snapshot = Arc::new(accessibility_snapshot(
            ViewState {
                session: 8,
                current: Some(row.key),
                page: Some(Page {
                    generation: 1,
                    revision: 1,
                    sort: Default::default(),
                    first: 0,
                    total,
                    rows: vec![row],
                }),
                ..Default::default()
            },
            AccessLayout {
                locale: Locale::En,
                window: bounds,
                nodes: vec![list],
                focus: Some(Focus::List),
                viewport: Viewport {
                    first: 0,
                    limit: 24,
                },
                row_bounds: bounds,
                row_height: 24,
                can_use_rows: true,
                total_drives: 0,
                native_focus: false,
                search_hit: None,
                status: String::new(),
                notices: String::new(),
            },
        ));
        let mut bridge = Bridge::new(std::ptr::null_mut(), std::ptr::null_mut());
        bridge.test_snapshot = Some(Arc::clone(&snapshot));
        let bridge = Arc::new(bridge);
        let list = providers::simple(&bridge, list_id).unwrap();
        let row = providers::simple(&bridge, row_id).unwrap();
        // SAFETY: These providers read a synthetic page and enqueue into a test mailbox.
        unsafe {
            let scroll: IScrollProvider = list
                .GetPatternProvider(UIA_ScrollPatternId)
                .unwrap()
                .cast()
                .unwrap();
            let expand: IExpandCollapseProvider = row
                .GetPatternProvider(UIA_ExpandCollapsePatternId)
                .unwrap()
                .cast()
                .unwrap();
            assert_eq!(
                expand.ExpandCollapseState().unwrap(),
                ExpandCollapseState_Collapsed
            );
            expand.Expand().unwrap();
            assert_eq!(
                bridge.test_action.lock().unwrap().take(),
                Some(AccessAction::Open(row_id, true))
            );
            for (percent, rank) in [0.0, 50.0, 100.0].into_iter().zip(ranks) {
                scroll
                    .SetScrollPercent(UIA_ScrollPatternNoScroll, percent)
                    .unwrap();
                let action = bridge.test_action.lock().unwrap().take().unwrap();
                assert_eq!(
                    accessibility_intent(&snapshot, action),
                    Some(InputIntent::ScrollTo(rank))
                );
            }
        }
    }
}
