use unhoard_app::{PathAction, RowMove, SortColumn, SortOrder};
use unhoard_ui::input::{InputIntent, InputState, Key, ROW_ACTIONS, key_intent, next_sort};

#[test]
fn keyboard_and_mouse_share_the_folder_intents() {
    let folders = InputState {
        can_use_rows: true,
        ..Default::default()
    };
    assert_eq!(
        key_intent(Key::Move(RowMove::Right), folders),
        Some(InputIntent::Move(RowMove::Right))
    );
    assert_eq!(
        key_intent(Key::Move(RowMove::Left), folders),
        Some(InputIntent::Move(RowMove::Left))
    );
    assert_eq!(
        key_intent(Key::ContextMenu, folders),
        Some(InputIntent::RowMenu(None))
    );
    assert_eq!(ROW_ACTIONS, [PathAction::OpenInExplorer, PathAction::Copy]);
    let search = InputState {
        search: true,
        ..folders
    };
    for key in [
        Key::Move(RowMove::Left),
        Key::Move(RowMove::Right),
        Key::Enter,
    ] {
        assert_eq!(key_intent(key, search), None);
    }
}

#[test]
fn each_header_starts_in_its_default_direction_then_reverses() {
    for column in [
        SortColumn::Name,
        SortColumn::Allocated,
        SortColumn::Share,
        SortColumn::Files,
        SortColumn::Modified,
    ] {
        let other = if column == SortColumn::Name {
            SortColumn::Allocated
        } else {
            SortColumn::Name
        };
        let first = next_sort(
            SortOrder {
                column: other,
                descending: false,
            },
            column,
        );
        assert_eq!(
            first,
            SortOrder {
                column,
                descending: column != SortColumn::Name
            }
        );
        assert_eq!(
            next_sort(first, column),
            SortOrder {
                column,
                descending: !first.descending
            }
        );
    }
}
