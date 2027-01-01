//! The page of the programs, with the invented ones of the demo.

use gigasift_app::programs::{Listing, Outcome, ProgramColumn, UninstallError};

use super::*;
use crate::{
    chrome::{Hit, Layout},
    metrics::Dpi,
    side::{SideAction, SidePage},
};

const WIDE: (u32, u32) = (1000, 760);

fn controller(locale: Locale, step: Duration) -> Controller {
    let fixture = Fixture {
        programs: true,
        suggestions: true,
        programs_step: step,
        refresh_works: true,
        removal: Some(ReviewFixture {
            result_rows: true,
            ..ReviewFixture::default()
        }),
        ..Fixture::default()
    };
    let mut controller = create(locale, fixture);
    open(&mut controller);
    controller
}

pub(super) fn listed(locale: Locale) -> Controller {
    let mut controller = controller(locale, Duration::ZERO);
    controller.show_tab(Tab::Programs);
    until(&mut controller, |model| {
        model.view.programs.listing == Listing::Ready
    });
    laid_out(&mut controller, WIDE);
    controller
}

fn names(controller: &Controller) -> Vec<String> {
    let model = &controller.model;
    let rows = model.programs.page.rows.iter();
    rows.map(|row| crate::programs::side_row(model, row).name)
        .collect()
}

fn choose(controller: &mut Controller, name: &str) {
    let found = names(controller).iter().position(|it| it == name);
    let id = controller.model.programs.page.id();
    assert!(controller.choose_side(id, found.unwrap() as u64));
}

fn current(controller: &Controller) -> &str {
    let listed = crate::programs::current(&controller.model);
    &listed.unwrap().program.name
}

fn actions(controller: &mut Controller, size: (u32, u32)) -> Vec<SideAction> {
    let side = laid_out(controller, size).side.unwrap();
    side.buttons.iter().map(|button| button.action).collect()
}

/// Asks, says yes and waits for the end.
fn uninstall(controller: &mut Controller, name: &str) -> Outcome {
    choose(controller, name);
    controller.ask_uninstall();
    controller.answer_uninstall(true);
    until(controller, |model| {
        let removal = model.view.programs.removal.as_ref();
        removal.is_some_and(|removal| removal.end.is_some())
    });
    let removal = controller.model.view.programs.removal.clone();
    removal.unwrap().end.unwrap().outcome
}

pub(super) fn pictures(locale: Locale) -> Vec<(&'static str, Model)> {
    let mut pictures = Vec::new();
    let mut page = listed(locale);
    page.model.keyboard_focus = true;
    for scene in ["programs", "programs-narrow"] {
        laid_out(&mut page, picture_size(scene, Dpi::new(96)));
        pictures.push((scene, page.model.clone()));
    }
    choose(&mut page, "Harbour Studio");
    page.filter_programs(|programs| programs.sort(ProgramColumn::Name));
    choose(&mut page, "Harbour Studio");
    laid_out(&mut page, WIDE);
    pictures.push(("programs-by-name", page.model.clone()));
    choose(&mut page, "Paper Atelier");
    page.ask_uninstall();
    pictures.push(("programs-ask", page.model.clone()));
    pictures.push(("programs-ask-narrow", page.model.clone()));
    page.answer_uninstall(false);
    uninstall(&mut page, "Paper Atelier");
    pictures.push(("programs-gone", page.model.clone()));
    page.close_removal();
    until(&mut page, |model| {
        model.view.programs.listing == Listing::Ready
    });
    choose(&mut page, "Lantern Viewer");
    page.ask_uninstall();
    page.answer_uninstall(true);
    pictures.push(("programs-waiting-narrow", page.model.clone()));
    page.command(Command::StopWaiting);
    until(&mut page, |model| !model.view.programs.is_waiting());
    page.close_removal();
    until(&mut page, |model| {
        model.view.programs.listing == Listing::Ready
    });
    lead(&mut page);
    pictures.push(("programs-suggested", page.model.clone()));
    pictures
}

/// Chooses the row that leads here from the suggestions.
fn lead(controller: &mut Controller) -> (PageId, u64) {
    use gigasift_app::suggest::SuggestionRow;
    let row = |model: &Model| {
        let page = model.suggestion_page()?;
        let mut rows = page.rows.iter();
        let slot = rows.position(|row| matches!(row, SuggestionRow::Programs { .. }))?;
        Some((PageId::Suggestions(page.id), page.first + slot as u64))
    };
    controller.show_tab(Tab::Suggestions);
    until(controller, |model| model.suggestion_page().is_some());
    laid_out(controller, TALL);
    until(controller, |model| row(model).is_some());
    let (id, rank) = row(&controller.model).unwrap();
    assert!(controller.choose_side(id, rank));
    (id, rank)
}

#[test]
fn a_suggestion_leads_to_the_programs_and_selects_nothing() {
    let mut controller = listed(Locale::En);
    let (id, rank) = lead(&mut controller);
    let selected = controller.model.view.selection.count;
    controller.check_side(id, rank);
    controller.events(Instant::now());
    assert_eq!(controller.model.view.selection.count, selected);
    assert_eq!(actions(&mut controller, TALL), [SideAction::ShowPrograms]);
    controller.open_side(id, rank, None);
    assert_eq!(controller.model.shown_tab(), Tab::Programs);
}

#[test]
fn a_folder_leads_to_its_program() {
    let mut controller = listed(Locale::En);
    controller.edit("pier".into(), Instant::now());
    let of = |controller: &Controller, name: &str| {
        let programs = controller.model.view.programs.programs.iter();
        let mut named = programs.filter(|listed| listed.program.name == name);
        named.next().unwrap().program.id.clone()
    };
    for name in ["Lantern Viewer", "Shared Kite Runtime"] {
        controller.show_tab(Tab::Folders);
        let id = of(&controller, name);
        controller.show_program(&id);
        assert_eq!(controller.model.shown_tab(), Tab::Programs);
        assert_eq!(current(&controller), name);
    }
}

#[test]
fn programs_are_read_once_there_is_a_scan() {
    let mut controller = controller(Locale::En, Duration::ZERO);
    controller.events(Instant::now());
    assert_ne!(controller.model.view.programs.listing, Listing::None);
    controller.show_tab(Tab::Programs);
    until(&mut controller, |model| {
        model.view.programs.listing == Listing::Ready
    });
    laid_out(&mut controller, WIDE);
    let names = names(&controller);
    assert_eq!(
        names[..5],
        [
            "Little used · 2 programs",
            "Paper Atelier",
            "Lantern Viewer",
            "All the others",
            "Harbour Studio"
        ]
    );
    assert!(!names.iter().any(|name| name == "Shared Kite Runtime"));
    assert_eq!(current(&controller), "Paper Atelier");

    // Another look at the page does not read them again.
    controller.show_tab(Tab::Folders);
    controller.show_tab(Tab::Programs);
    assert_eq!(controller.model.view.programs.listing, Listing::Ready);
    controller.filter_programs(|programs| programs.filter.components = true);
    assert!(self::names(&controller).contains(&"Shared Kite Runtime".to_owned()));
}

#[test]
fn the_search_field_filters_the_programs_and_leaves_the_folders() {
    let mut controller = listed(Locale::En);
    assert!(controller.edit("pier".into(), Instant::now()));
    assert_eq!(
        names(&controller),
        ["Harbour Studio", "Tide Tables", "Sailing Almanac"]
    );
    assert_eq!(controller.search_due(), None);
    controller.show_searched();
    assert_eq!(controller.model.shown_tab(), Tab::Programs);
    controller.show_tab(Tab::Folders);
    assert_eq!(controller.model.query(), "");
    controller.show_tab(Tab::Programs);
    assert_eq!(controller.model.query(), "pier");
    controller.edit("nothing like this".into(), Instant::now());
    assert_eq!(
        actions(&mut controller, WIDE),
        [SideAction::Components(true)]
    );
    controller.clear_search();
    assert_eq!(controller.model.query(), "");
    assert!(names(&controller).len() > 10);
}

#[test]
fn a_header_sorts_and_all_fits_at_the_least_width() {
    for locale in [Locale::En, Locale::It] {
        let mut controller = listed(locale);
        let sorts = |actions: Vec<SideAction>| {
            let sorts = actions.into_iter().filter_map(|action| match action {
                SideAction::Sort(column) => Some(column),
                _ => None,
            });
            sorts.collect::<Vec<_>>()
        };
        use ProgramColumn::{Installed, LastUsed, Name, Space};
        let wide = sorts(actions(&mut controller, WIDE));
        assert_eq!(wide, [Name, LastUsed, Installed, Space]);

        let least = (crate::metrics::MIN_WIDTH as u32, 700);
        for name in names(&controller) {
            choose(&mut controller, &name);
            let layout = laid_out(&mut controller, least);
            let side = layout.side.as_ref().unwrap();
            let buttons = side.buttons.iter().map(|button| button.rect);
            for rect in layout.tabs.unwrap().into_iter().chain(buttons) {
                let edge = least.0 as f32;
                assert!(
                    rect.left >= 0.0 && rect.right <= edge,
                    "{locale:?} {} {}",
                    rect.left,
                    rect.right
                );
                assert!(
                    rect.width() > 20.0,
                    "{locale:?} {} {}",
                    rect.left,
                    rect.right
                );
            }
            assert!(side.limit > 3);
        }
        assert_eq!(sorts(actions(&mut controller, least)), [Name, Space]);
    }
    let mut controller = listed(Locale::En);
    controller.filter_programs(|programs| programs.sort(ProgramColumn::Name));
    assert_eq!(names(&controller)[1], "Lantern Viewer");
    controller.filter_programs(|programs| programs.sort(ProgramColumn::Name));
    assert_eq!(names(&controller)[1], "Paper Atelier");
}

#[test]
fn nothing_is_uninstalled_without_a_yes() {
    let mut controller = listed(Locale::En);
    choose(&mut controller, "Weather Kites");
    controller.ask_uninstall();
    assert_eq!(
        actions(&mut controller, WIDE),
        [SideAction::KeepProgram, SideAction::Uninstall]
    );
    // Enter on what has the focus keeps the program.
    let layout = laid_out(&mut controller, WIDE);
    let hit = layout.focus_hit(&controller.model, controller.model.focus);
    assert!(hit == Some(Hit::Side(SideAction::KeepProgram)));
    controller.answer_uninstall(false);
    assert_eq!(controller.model.view.programs.removal, None);
    assert_eq!(current(&controller), "Weather Kites");

    // Neither is the one that was asked about before another page was opened.
    controller.ask_uninstall();
    controller.show_tab(Tab::Folders);
    controller.show_tab(Tab::Programs);
    controller.answer_uninstall(true);
    assert_eq!(controller.model.view.programs.removal, None);
}

#[test]
fn an_uninstalled_program_leaves_the_page() {
    let mut controller = listed(Locale::En);
    let Outcome::Gone { left: Some(left) } = uninstall(&mut controller, "Paper Atelier") else {
        panic!("the program should be gone");
    };
    assert_eq!(left.len(), 2);
    assert_eq!(
        actions(&mut controller, WIDE),
        [SideAction::CloseRemoval, SideAction::ReviewLeft]
    );
    until(&mut controller, |model| {
        model.view.programs.listing == Listing::Ready
    });
    controller.close_removal();
    assert!(!names(&controller).contains(&"Paper Atelier".to_owned()));

    let changed = uninstall(&mut controller, "Field Recorder");
    assert_eq!(changed, Outcome::NotStarted(UninstallError::Changed));
}

#[test]
fn what_a_program_left_is_reviewed_in_a_newer_scan() {
    let review = |controller: &mut Controller| {
        let old = controller.model.usable_generation().unwrap();
        controller.review_left(Instant::now());
        until(controller, |model| model.review.is_some());
        ready_review(controller);
        let scan = controller.model.view.scan.unwrap();
        assert_ne!(scan.generation, old);
    };
    let mut controller = listed(Locale::En);
    uninstall(&mut controller, "Paper Atelier");
    until(&mut controller, |model| {
        model.view.programs.listing == Listing::Ready
    });
    assert!(controller.model.focus == Focus::SideAction(0));
    review(&mut controller);
    let page = controller.model.view.review.clone();
    assert!(page.is_none_or(|page| page.actions == 2));
    assert_eq!(controller.model.view.selection.count, 0);

    // A no leads back to what was told.
    controller.leave_review();
    assert!(controller.model.view.programs.removal.is_some());
    until(&mut controller, |model| model.usable_generation().is_some());
    review(&mut controller);
    let id = controller.model.review.as_ref().unwrap().id.unwrap();
    controller.confirm_review(id);
    until(&mut controller, |model| {
        model.showing_result() && !model.busy()
    });
    controller.close_result(Instant::now());
    until(&mut controller, |model| model.review.is_none());
    assert_eq!(controller.model.view.programs.removal, None);
}

#[test]
fn escape_answers_without_a_change() {
    use crate::input::{InputIntent, Key, key_intent};
    let mut controller = listed(Locale::En);
    let escape = |controller: &Controller| key_intent(Key::Escape, controller.model.input_state());
    assert_eq!(escape(&controller), None);
    choose(&mut controller, "Weather Kites");
    controller.ask_uninstall();
    controller.model.focus = Focus::SideAction(1);
    let keep = Some(InputIntent::Press(Focus::SideAction(0)));
    assert_eq!(escape(&controller), keep);
}

#[test]
fn the_rest_of_the_window_works_while_an_uninstaller_is_waited_for() {
    let mut controller = listed(Locale::En);
    choose(&mut controller, "Lantern Viewer");
    controller.ask_uninstall();
    controller.answer_uninstall(true);
    assert!(controller.model.view.programs.is_waiting());
    assert_eq!(actions(&mut controller, WIDE), [SideAction::StopWaiting]);
    controller.show_tab(Tab::Folders);
    let layout: Layout = laid_out(&mut controller, WIDE);
    assert!(layout.side.is_none() && controller.model.can_use_rows());
    controller.show_tab(Tab::Programs);
    controller.command(Command::StopWaiting);
    until(&mut controller, |model| !model.view.programs.is_waiting());
    controller.close_removal();
    until(&mut controller, |model| {
        model.view.programs.listing == Listing::Ready
    });
    assert!(names(&controller).contains(&"Lantern Viewer".to_owned()));
}

#[test]
fn only_windows_settings_are_offered_where_the_uninstaller_is_not_clear() {
    let mut controller = listed(Locale::En);
    choose(&mut controller, "Harbour Studio");
    let actions = actions(&mut controller, WIDE);
    assert!(actions.contains(&SideAction::OpenSettings));
    assert!(!actions.contains(&SideAction::AskUninstall));
}
