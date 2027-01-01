//! The folders worth compressing, on the page of the suggestions.

use gigasift_app::shrink::Stage;
use gigasift_app::suggest::{SHRINKS, ShrinkSums, SuggestionRow};

use super::*;
use crate::{shrink::ShrinkPress, side::SideAction};

const TALL: (u32, u32) = (1000, 1400);

fn sought(locale: Locale, step: Duration) -> Controller {
    let fixture = Fixture {
        programs: true,
        suggestions: true,
        refresh_works: true,
        shrink_step: Some(step),
        ..Fixture::default()
    };
    let mut controller = create(locale, fixture);
    open(&mut controller);
    controller.show_tab(Tab::Suggestions);
    until(&mut controller, |model| model.suggestion_page().is_some());
    laid_out(&mut controller, TALL);
    controller
}

fn sums(model: &Model) -> Option<ShrinkSums> {
    let rows = &model.suggestion_page()?.rows;
    rows.iter().find_map(|row| match row {
        SuggestionRow::Shrinks(sums) => Some(*sums),
        _ => None,
    })
}

fn rank(model: &Model, test: impl Fn(&SuggestionRow) -> bool) -> Option<(PageId, u64)> {
    let page = model.suggestion_page()?;
    let slot = page.rows.iter().position(test)?;
    Some((PageId::Suggestions(page.id), page.first + slot as u64))
}

fn choose(controller: &mut Controller, test: impl Fn(&SuggestionRow) -> bool + Copy) {
    until(controller, |model| rank(model, test).is_some());
    let (id, rank) = rank(&controller.model, test).unwrap();
    assert!(controller.choose_side(id, rank));
    laid_out(controller, TALL);
}

fn is_group(row: &SuggestionRow) -> bool {
    matches!(row, SuggestionRow::Shrinks(_))
}

fn is_studio(row: &SuggestionRow) -> bool {
    matches!(row, SuggestionRow::Shrink(folder) if folder.name == "Harbour Studio")
}

fn is_viewer(row: &SuggestionRow) -> bool {
    matches!(row, SuggestionRow::Shrink(folder) if folder.name == "Lantern Viewer")
}

/// All were estimated, and are shown.
fn opened(locale: Locale) -> Controller {
    let mut controller = sought(locale, Duration::ZERO);
    until(&mut controller, |model| {
        sums(model).is_some_and(|sums| sums.estimating.is_none())
    });
    choose(&mut controller, is_group);
    let (id, rank) = rank(&controller.model, is_group).unwrap();
    controller.open_side(id, rank, Some(true));
    until(&mut controller, |model| {
        sums(model).is_some_and(|sums| sums.open)
    });
    laid_out(&mut controller, TALL);
    controller
}

fn actions(controller: &mut Controller, size: (u32, u32)) -> Vec<SideAction> {
    let side = laid_out(controller, size).side.unwrap();
    side.buttons.iter().map(|button| button.action).collect()
}

/// What is asked about, and on how many folders.
fn asked(controller: &mut Controller) -> (String, usize) {
    until(controller, |model| {
        let shrinking = model.view.shrinking.as_ref();
        shrinking.is_some_and(|shrinking| matches!(shrinking.stage, Stage::Asking(_)))
    });
    let shrinking = controller.model.view.shrinking.clone().unwrap();
    let Stage::Asking(offer) = &shrinking.stage else {
        unreachable!();
    };
    let title = gigasift_app::text::shrink_title(controller.model.locale, &shrinking);
    (title, offer.folders.len())
}

pub(super) fn pictures(locale: Locale) -> Vec<(&'static str, Model)> {
    let mut pictures = Vec::new();
    let mut page = sought(locale, Duration::from_secs(5));
    choose(&mut page, is_group);
    let mut take = |page: &mut Controller, scene| {
        laid_out(page, TALL);
        let (id, rank) = match page.model.suggestions.detail {
            Some(SuggestionRow::Shrink(_)) => rank(&page.model, is_viewer).unwrap(),
            _ => rank(&page.model, is_group).unwrap(),
        };
        // Brings the row into view in a window of this size.
        let size = picture_size(scene, crate::metrics::Dpi::new(96));
        laid_out(page, size);
        page.choose_side(id, rank);
        laid_out(page, size);
        pictures.push((scene, page.model.clone()));
    };
    take(&mut page, "advice-estimating");
    let mut page = opened(locale);
    take(&mut page, "advice");
    laid_out(&mut page, TALL);
    choose(&mut page, is_viewer);
    for scene in ["advice-little-used", "advice-little-used-narrow"] {
        take(&mut page, scene);
    }
    pictures
}

#[test]
fn they_are_listed_with_what_they_would_save_and_cannot_be_selected() {
    let mut controller = opened(Locale::En);
    let sums = sums(&controller.model).unwrap();
    assert_eq!((sums.folders, sums.not_estimated), (2, 0));
    let id = controller.model.suggestion_page().unwrap().id;
    let all = SideAction::ShrinkAdvised(id, None);
    for size in [TALL, (1000, 760)] {
        assert_eq!(actions(&mut controller, size), [all]);
    }
    let before = controller.model.view.selection.count;
    for test in [is_group, is_studio] {
        choose(&mut controller, test);
        let (page, rank) = rank(&controller.model, test).unwrap();
        controller.check_side(page, rank);
        controller.events(Instant::now());
        assert_eq!(controller.model.view.selection.count, before);
    }
    let Some(SuggestionRow::Shrink(folder)) = &controller.model.suggestions.detail else {
        panic!("expected a folder");
    };
    assert!(!folder.little_used);
    let item = folder.number;
    let one = [
        SideAction::Ignore {
            id,
            index: SHRINKS,
            item,
        },
        SideAction::ShrinkAdvised(id, Some(item)),
    ];
    assert_eq!(actions(&mut controller, TALL), one);

    // From one of them back to the group, as from any other item.
    let (page, rank) = rank(&controller.model, is_studio).unwrap();
    controller.open_side(page, rank, Some(false));
    let detail = controller.model.suggestions.detail.as_ref();
    assert!(detail.is_some_and(is_group), "{detail:?}");
}

#[test]
fn one_or_all_lead_straight_to_the_question() {
    let mut controller = opened(Locale::En);
    let id = controller.model.suggestion_page().unwrap().id;
    controller.estimate_advised(id, None);
    assert_eq!(asked(&mut controller), ("Compress 2 programs?".into(), 2));
    controller.press_shrink(ShrinkPress::Leave);
    choose(&mut controller, is_viewer);
    let Some(SuggestionRow::Shrink(folder)) = controller.model.suggestions.detail.clone() else {
        panic!("expected a folder");
    };
    assert!(folder.little_used);
    controller.estimate_advised(id, Some(folder.number));
    let (title, folders) = asked(&mut controller);
    assert_eq!((title.as_str(), folders), ("Compress Lantern Viewer?", 1));
}

#[test]
fn the_current_row_is_kept_when_others_come_above_it() {
    let mut controller = sought(Locale::En, Duration::from_millis(150));
    choose(&mut controller, is_group);
    assert!(actions(&mut controller, TALL).contains(&SideAction::Stop));
    let (page, at) = rank(&controller.model, is_group).unwrap();
    controller.open_side(page, at, Some(true));
    // The largest is found last or first: whichever is current stays so.
    until(&mut controller, |model| {
        sums(model).is_some_and(|sums| sums.folders == 1)
    });
    choose(&mut controller, |row| {
        matches!(row, SuggestionRow::Shrink(_))
    });
    let Some(SuggestionRow::Shrink(was)) = controller.model.suggestions.detail.clone() else {
        panic!("expected a folder");
    };
    until(&mut controller, |model| {
        sums(model).is_some_and(|sums| sums.estimating.is_none())
    });
    let Some(SuggestionRow::Shrink(is)) = &controller.model.suggestions.detail else {
        panic!("another row took its place");
    };
    assert_eq!(was.number, is.number);
}

#[test]
fn the_estimates_can_be_stopped_and_say_what_is_left() {
    let mut controller = sought(Locale::En, Duration::from_secs(5));
    choose(&mut controller, is_group);
    controller.stop_seeking();
    until(&mut controller, |model| {
        sums(model).is_none_or(|sums| sums.estimating.is_none())
    });
    assert!(controller.model.suggestion_page().is_some());
    assert_eq!(sums(&controller.model).unwrap().not_estimated, 2);
}
