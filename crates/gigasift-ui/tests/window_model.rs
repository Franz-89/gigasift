use std::time::Duration;

use gigasift_app::Viewport;
use gigasift_ui::{
    RefreshDecision::*, RefreshState, RefreshTrigger::*, on_refresh_trigger, viewport_for,
};

#[test]
fn focus_and_f5_coalesce_without_reopening_a_dialog() {
    let ready = RefreshState {
        has_target: true,
        quick_volume: true,
        ..Default::default()
    };
    assert_eq!(on_refresh_trigger(ready, Manual), Start);
    let busy = RefreshState {
        busy: true,
        ..ready
    };
    for _ in 0..3 {
        assert_eq!(on_refresh_trigger(busy, Return), Ignore);
    }
    assert_eq!(on_refresh_trigger(busy, Manual), Queue);
    assert_eq!(on_refresh_trigger(ready, Internal), Ignore);
}

#[test]
fn a_large_scroll_position_keeps_its_last_row() {
    assert_eq!(
        viewport_for(299_997, 144, 144),
        Viewport {
            first: 299_997,
            limit: 4
        }
    );
    for dpi in [96, 144, 192] {
        assert_eq!(viewport_for(299_997, dpi, dpi).limit, 4);
    }
}

#[test]
fn return_refresh_respects_the_pause_and_requires_a_volume() {
    let volume = RefreshState {
        has_target: true,
        quick_volume: true,
        since_refresh: Some(Duration::from_secs(2)),
        ..Default::default()
    };
    assert_eq!(on_refresh_trigger(volume, Return), Ignore);
    let settled = RefreshState {
        since_refresh: Some(Duration::from_secs(3)),
        ..volume
    };
    assert_eq!(on_refresh_trigger(settled, Return), Start);
    let folder = RefreshState {
        quick_volume: false,
        ..settled
    };
    assert_eq!(on_refresh_trigger(folder, Return), Ignore);
    assert_eq!(on_refresh_trigger(folder, Manual), Start);
}

#[test]
fn returning_to_the_window_keeps_a_selection() {
    let empty = RefreshState {
        has_target: true,
        quick_volume: true,
        since_refresh: Some(Duration::from_secs(4)),
        ..Default::default()
    };
    let selected = RefreshState {
        has_selection: true,
        ..empty
    };
    assert_eq!(on_refresh_trigger(selected, Return), Ignore);
    assert_eq!(on_refresh_trigger(empty, Return), Start);
    assert_eq!(on_refresh_trigger(selected, Manual), Start);
    assert_eq!(on_refresh_trigger(empty, Manual), Start);
}
