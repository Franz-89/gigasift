#![cfg(windows)]

use unhoard_app::{Page, ViewState, text::Locale};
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
    let view = ViewState {
        session: 8,
        page: Some(Page {
            generation: 1,
            revision: 1,
            sort: Default::default(),
            first: 0,
            total,
            rows: Vec::new(),
        }),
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
            check_bounds: None,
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
fn disabled_controls_refuse_actions() {
    let mut snapshot = snapshot(1, 24);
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
