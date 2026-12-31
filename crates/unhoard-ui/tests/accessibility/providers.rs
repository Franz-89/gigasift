use super::*;
use crate::{input::Focus, model::fixture};
use unhoard_app::{ScanProgress, ViewState, Viewport, text::Locale};

fn rows() -> [AccessId; 2] {
    let mut controller = fixture::controller();
    fixture::open(&mut controller);
    let page = controller.model.pages.shown.unwrap();
    std::array::from_fn(|index| AccessId::Row(page.rows[index].key))
}

fn snapshot(row: AccessId, items: u64) -> Arc<AccessSnapshot> {
    let mut snapshot = accessibility_snapshot(
        ViewState {
            progress: Some(ScanProgress { items, bytes: None }),
            ..Default::default()
        },
        AccessLayout {
            locale: Locale::En,
            window: AccessBounds::default(),
            nodes: Vec::new(),
            focus: Some(Focus::List),
            viewport: Viewport { first: 0, limit: 1 },
            row_bounds: AccessBounds::default(),
            row_height: 24,
            check_bounds: None,
            can_use_rows: false,
            total_drives: 0,
            native_focus: false,
            search_hit: None,
            status: String::new(),
            notices: String::new(),
        },
    );
    snapshot.focused = Some(row);
    Arc::new(snapshot)
}

#[test]
fn no_events_without_a_listener_and_one_per_current_row_change() {
    let [first, second] = rows();
    let now = Instant::now();
    let mut events = Events::default();
    events.start(snapshot(first, 0), now);
    let silent = events.observe(None, now);
    assert!(
        silent.focus.is_none()
            && silent.selection.is_none()
            && silent.message.is_none()
            && !silent.structure
    );
    assert_eq!(
        events.observe(Some(snapshot(second, 0)), now).focus,
        Some(second)
    );
    assert_eq!(events.observe(Some(snapshot(second, 1)), now).focus, None);
}

#[test]
fn a_thousand_progress_steps_produce_at_most_one_announcement_per_second() {
    let [row, _] = rows();
    let now = Instant::now();
    let mut events = Events::default();
    events.start(snapshot(row, 0), now);
    let count = (1..=1000)
        .filter(|&item| {
            events
                .observe(
                    Some(snapshot(row, item)),
                    now + Duration::from_millis(item * 2),
                )
                .message
                .is_some()
        })
        .count();
    assert_eq!(count, 2);
}
