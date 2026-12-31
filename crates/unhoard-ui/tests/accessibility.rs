#![cfg(windows)]

use unhoard_app::{Page, Row, RowCells, RowKey, ViewState, display::display_name, text::Locale};
use unhoard_ui::{
    AccessAction, AccessBounds, AccessId, AccessKind, AccessLayout, AccessNode, AccessSnapshot,
    accessibility_intent, accessibility_snapshot,
    input::{Focus, InputIntent},
    viewport_for,
};

const LIST: AccessId = AccessId::List {
    session: 8,
    drives: false,
};

fn snapshot(total: u64, limit: u16) -> AccessSnapshot {
    let rows = (0..u32::from(limit))
        .take(total as usize)
        .map(|slot| Row {
            key: RowKey::new(1, slot),
            depth: 0,
            is_directory: true,
            expandable: true,
            open: false,
            folder_path: None,
            allocated: 1,
            share: None,
            files: 1,
            modified: None,
            cells: RowCells {
                name: display_name("a\u{202e}b".as_bytes()),
                allocated: "1 B".into(),
                share: "—".into(),
                files: "1".into(),
                modified: "—".into(),
            },
        })
        .collect();
    let view = ViewState {
        session: 8,
        page: Some(Page {
            generation: 1,
            revision: 1,
            sort: Default::default(),
            first: 0,
            total,
            rows,
        }),
        current: Some(RowKey::new(1, 0)),
        ..Default::default()
    };
    let body = AccessBounds {
        left: 18,
        top: 100,
        right: 630,
        bottom: 100 + 24 * i32::from(limit),
    };
    let mut list = AccessNode::new(LIST, AccessKind::Tree, "Folders".into(), body);
    list.tab = Some(Focus::List);
    accessibility_snapshot(
        view,
        AccessLayout {
            locale: Locale::En,
            window: AccessBounds {
                left: 0,
                top: 0,
                right: 650,
                bottom: 800,
            },
            nodes: vec![list],
            focus: Some(Focus::List),
            viewport: viewport_for(0, 24 * u32::from(limit), 96),
            row_bounds: body,
            row_height: 24,
            can_use_rows: true,
            total_drives: 0,
            native_focus: false,
            search_hit: None,
            status: String::new(),
            notices: String::new(),
        },
    )
}

#[test]
fn accessibility_exposes_only_the_viewport_and_can_scroll_to_the_end() {
    let snapshot = snapshot(300_001, 24);
    let rows: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|row| row.kind == AccessKind::Row)
        .collect();
    assert_eq!(rows.len(), 24);
    assert_eq!(rows[0].name, "a<U+202E>b");
    assert_eq!(rows[0].name.matches('\u{202e}').count(), 0);
    assert!(rows[11].detail.contains("row 12 of 300,001"));
    assert_eq!(snapshot.focused, Some(rows[0].id));
    assert_eq!(
        accessibility_intent(&snapshot, AccessAction::Scroll(LIST, 100.0)),
        Some(InputIntent::ScrollTo(299_977))
    );
}

#[test]
fn scroll_uses_logical_ranks_at_start_middle_and_end_including_one_row() {
    for (total, ranks) in [(300_001, [0, 149_989, 299_977]), (1, [0, 0, 0])] {
        let snapshot = snapshot(total, 24);
        for (percent, rank) in [0.0, 50.0, 100.0].into_iter().zip(ranks) {
            assert_eq!(
                accessibility_intent(&snapshot, AccessAction::Scroll(LIST, percent)),
                Some(InputIntent::ScrollTo(rank))
            );
        }
    }
}

#[test]
fn current_rows_accept_actions_but_old_generations_and_disabled_controls_refuse() {
    let mut snapshot = snapshot(300_001, 24);
    let key = RowKey::new(1, 0);
    let row = AccessId::Row { session: 8, key };
    let old = AccessId::Row {
        session: 8,
        key: RowKey::new(0, 0),
    };
    assert_eq!(
        accessibility_intent(&snapshot, AccessAction::Menu(row)),
        Some(InputIntent::RowMenu(Some(key)))
    );
    assert_eq!(
        accessibility_intent(&snapshot, AccessAction::Menu(old)),
        None
    );
    let button = AccessId::Control(Focus::ChooseFolder);
    let mut node = AccessNode::new(
        button,
        AccessKind::Button,
        "Choose folder".into(),
        AccessBounds::default(),
    );
    node.tab = Some(Focus::ChooseFolder);
    snapshot.nodes.push(node);
    assert_eq!(
        accessibility_intent(&snapshot, AccessAction::Invoke(button)),
        Some(InputIntent::Press(Focus::ChooseFolder))
    );
    snapshot.nodes.last_mut().unwrap().enabled = false;
    assert_eq!(
        accessibility_intent(&snapshot, AccessAction::Invoke(button)),
        None
    );
}
