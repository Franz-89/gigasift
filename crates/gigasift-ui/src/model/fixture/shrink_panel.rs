//! Compressing in place: the question, the work and how it went, below the page.

use gigasift_app::shrink::{Stage, ToShrink, Way};

use super::*;
use crate::{
    chrome::{Hit, Layout},
    input::{InputIntent, Key, key_intent},
    metrics::{Dpi, Rect},
    shrink::ShrinkPress,
    side::SideAction,
    uia::AccessId,
};

const WIDE: (u32, u32) = (1000, 760);

fn controller(locale: Locale, step: Duration) -> Controller {
    let fixture = Fixture {
        programs: true,
        refresh_works: true,
        shrink_step: Some(step),
        ..Fixture::default()
    };
    let mut controller = create(locale, fixture);
    open(&mut controller);
    controller
}

fn row(controller: &Controller, name: &str) -> RowKey {
    let rows = &controller.model.pages.shown.as_ref().unwrap().rows;
    rows.iter().find(|row| row.cells.name == name).unwrap().key
}

fn ask(controller: &mut Controller, way: Way) {
    // What was compressed may be scanned again just now.
    until(controller, Model::can_shrink);
    let key = row(controller, "Studio");
    let name = controller.model.shrinkable_row(key).unwrap();
    controller.estimate(way, ToShrink::Row(key), name);
}

fn stage(model: &Model) -> Option<&Stage> {
    Some(&model.view.shrinking.as_ref()?.stage)
}

fn asked(controller: &mut Controller, way: Way) {
    ask(controller, way);
    until(controller, |model| {
        matches!(stage(model), Some(Stage::Asking(_)))
    });
}

fn start(controller: &mut Controller) {
    let id = controller.model.view.shrinking.as_ref().unwrap().id;
    controller.press_shrink(ShrinkPress::Start(id));
}

fn ended(controller: &mut Controller) {
    until(controller, |model| {
        matches!(stage(model), Some(Stage::Ended(_)))
    });
}

fn has_begun(model: &Model) -> bool {
    matches!(stage(model), Some(Stage::Working { done, .. }) if *done > 0)
}

fn focuses(layout: &Layout, model: &Model) -> Vec<Focus> {
    let order = layout.focus_order(model).into_iter();
    order
        .filter(|focus| matches!(focus, Focus::Shrink(_)))
        .collect()
}

pub(super) fn pictures(locale: Locale) -> Vec<(&'static str, Model)> {
    let mut pictures = Vec::new();
    let slow = Duration::from_millis(40);
    let mut page = controller(locale, slow);
    asked(&mut page, Way::Compress);
    page.model.focus = Focus::Shrink(1);
    for scene in ["compress-ask", "compress-ask-narrow"] {
        pictures.push((scene, page.model.clone()));
    }
    start(&mut page);
    until(&mut page, has_begun);
    for scene in ["compress-working", "compress-working-narrow"] {
        pictures.push((scene, page.model.clone()));
    }
    ended(&mut page);
    pictures.push(("compress-ended", page.model.clone()));
    page.press_shrink(ShrinkPress::Leave);
    asked(&mut page, Way::Decompress);
    pictures.push(("compress-nothing", page.model.clone()));
    page.press_shrink(ShrinkPress::Leave);
    page.show_tab(Tab::Programs);
    until(&mut page, |model| {
        model.view.programs.listing == gigasift_app::programs::Listing::Ready
    });
    choose(&mut page, "Lantern Viewer");
    page.estimate_program(Way::Compress);
    until(&mut page, |model| {
        matches!(stage(model), Some(Stage::Asking(_)))
    });
    pictures.push(("compress-program", page.model.clone()));
    pictures
}

fn choose(controller: &mut Controller, name: &str) {
    laid_out(controller, WIDE);
    let model = &controller.model;
    let mut rows = model.programs.page.rows.iter();
    let found = rows.position(|row| crate::programs::side_row(model, row).name == name);
    let id = model.programs.page.id();
    assert!(controller.choose_side(id, found.unwrap() as u64));
}

#[test]
fn the_question_is_below_the_page_with_the_focus_on_what_changes_nothing() {
    let mut controller = controller(Locale::En, Duration::ZERO);
    let before = laid_out(&mut controller, WIDE);
    assert!(before.shrink.is_none());
    asked(&mut controller, Way::Compress);
    let after = laid_out(&mut controller, WIDE);
    let model = &controller.model;
    let panel = after.shrink.as_ref().unwrap();
    assert!(after.grid.limit < before.grid.limit && after.grid.limit > 0);
    assert!(panel.bounds.bottom <= after.status.top);
    assert!(after.grid.body.bottom <= panel.bounds.top);
    assert_eq!(model.focus, Focus::Shrink(0));
    assert_eq!(focuses(&after, model), [Focus::Shrink(0), Focus::Shrink(1)]);
    let first = after.focus_hit(model, Focus::Shrink(0));
    assert!(first == Some(Hit::Shrink(ShrinkPress::Leave)));
    for key in [Key::Escape, Key::Enter, Key::Space] {
        let pressed = key_intent(key, model.input_state());
        assert_eq!(pressed, Some(InputIntent::Press(Focus::Shrink(0))));
    }
    controller.press_shrink(ShrinkPress::Leave);
    assert!(controller.model.view.shrinking.is_none());
    assert_eq!(controller.model.focus, Focus::List);
    assert!(laid_out(&mut controller, WIDE).shrink.is_none());
}

#[test]
fn where_nothing_is_gained_there_is_only_a_way_out() {
    let mut controller = controller(Locale::En, Duration::ZERO);
    asked(&mut controller, Way::Decompress);
    let layout = laid_out(&mut controller, WIDE);
    assert_eq!(focuses(&layout, &controller.model), [Focus::Shrink(0)]);
}

#[test]
fn while_it_works_the_page_is_used_and_nothing_else_changes_the_disk() {
    let mut controller = controller(Locale::En, Duration::from_millis(20));
    asked(&mut controller, Way::Compress);
    start(&mut controller);
    until(&mut controller, has_begun);
    let sheet = row(&controller, "Illustrations");
    controller.command(Command::SetCurrent(sheet));
    until(&mut controller, |model| model.current == Some(sheet));
    let model = &controller.model;
    assert_eq!(model.focus, Focus::Shrink(0));
    assert!(model.can_use_rows() && model.can_search());
    assert!(!model.can_review_row(sheet) && !model.can_seek());
    assert!(!model.can_shrink() && !model.can_uninstall());
    assert!(model.shrinkable_row(sheet).is_none());
    // F5 has to wait, and the same key that leaves a page does not stop the work.
    let generation = model.view.scan.unwrap().generation;
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    controller.model.focus = Focus::List;
    let escape = key_intent(Key::Escape, controller.model.input_state());
    assert!(!matches!(escape, Some(InputIntent::Press(_))));
    assert!(!controller.model.cancellable());

    controller.press_shrink(ShrinkPress::Leave);
    let layout = laid_out(&mut controller, WIDE);
    let stopping = matches!(
        stage(&controller.model),
        Some(Stage::Working { stopping: true, .. })
    );
    assert!(!stopping || focuses(&layout, &controller.model).is_empty());
    ended(&mut controller);
    assert_eq!(
        controller.model.view.scan.unwrap().generation,
        generation,
        "nothing was changed"
    );
}

#[test]
fn what_was_compressed_is_scanned_again_once_nothing_is_lost_by_it() {
    let generation = |controller: &Controller| controller.model.view.scan.unwrap().generation;
    let mut controller = controller(Locale::En, Duration::ZERO);
    let sheet = row(&controller, "Illustrations");
    asked(&mut controller, Way::Compress);
    let before = generation(&controller);
    start(&mut controller);
    controller.command(Command::ToggleChecked {
        row: sheet,
        make_current: false,
    });
    ended(&mut controller);
    until(&mut controller, |model| model.view.selection.count == 1);
    assert_eq!(generation(&controller), before);
    controller.command(Command::ClearSelection { generation: before });
    until(&mut controller, |model| {
        model.view.scan.unwrap().generation != before
    });
    assert!(
        controller.model.view.shrinking.is_some(),
        "until it is read"
    );
    assert!(controller.model.stale.is_none());
}

#[test]
fn the_window_closes_when_the_file_in_progress_is_done() {
    let mut controller = controller(Locale::En, Duration::from_millis(20));
    assert!(!controller.close_when_stopped());
    asked(&mut controller, Way::Compress);
    assert!(!controller.close_when_stopped(), "a question can be left");
    start(&mut controller);
    assert!(controller.close_when_stopped() && controller.model.closing);
    until(&mut controller, |model| !model.at_work());
}

#[test]
fn coming_back_to_the_window_keeps_the_question() {
    let mut controller = controller(Locale::En, Duration::ZERO);
    asked(&mut controller, Way::Compress);
    controller.activated(false, Instant::now() + Duration::from_secs(60));
    assert!(controller.model.view.shrinking.is_some());
    controller.refresh(RefreshTrigger::Manual, Instant::now());
    assert!(controller.model.view.shrinking.is_none());
}

#[test]
fn only_programs_within_the_scan_are_offered_it() {
    let mut controller = controller(Locale::It, Duration::ZERO);
    controller.show_tab(Tab::Programs);
    until(&mut controller, |model| {
        model.view.programs.listing == gigasift_app::programs::Listing::Ready
    });
    let offers = |controller: &mut Controller, size| {
        let side = laid_out(controller, size).side.unwrap();
        let bounds = side.body;
        for button in &side.buttons {
            let Rect { left, right, .. } = button.rect;
            assert!(
                left >= bounds.left && right <= bounds.right,
                "{left} {right}"
            );
        }
        let mut actions = side.buttons.iter().map(|button| button.action);
        actions.any(|action| action == SideAction::Shrink(Way::Compress))
    };
    choose(&mut controller, "Lantern Viewer");
    for size in [WIDE, (460, 400)] {
        assert!(offers(&mut controller, size));
    }
    controller.estimate_program(Way::Compress);
    until(&mut controller, |model| {
        matches!(stage(model), Some(Stage::Asking(_)))
    });
    controller.press_shrink(ShrinkPress::Leave);
    choose(&mut controller, "Weather Kites");
    assert!(!offers(&mut controller, WIDE), "its folder is not known");
}

#[test]
fn all_of_it_fits_in_the_smallest_window_or_can_be_read() {
    for locale in [Locale::En, Locale::It] {
        let mut controller = controller(locale, Duration::ZERO);
        asked(&mut controller, Way::Compress);
        let size = (460, 400);
        let layout = laid_out(&mut controller, size);
        let model = &controller.model;
        let panel = layout.shrink.as_ref().unwrap();
        let tabs = layout.tabs.unwrap();
        assert!(panel.bounds.top > tabs[0].bottom);
        assert_eq!(focuses(&layout, model).len(), 2);
        let snapshot = accessible_picture(model, &layout, Dpi::new(96), size);
        let said = &snapshot.node(AccessId::Shrink).unwrap().name;
        for text in gigasift_app::text::shrink_text(locale, model.view.shrinking.as_ref().unwrap())
        {
            assert!(said.contains(&text), "{said}");
        }
    }
}
