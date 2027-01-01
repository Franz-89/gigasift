use unhoard_app::{
    Command, PathAction, RowKey, RowMove, SortColumn, SortOrder, removal::ReviewId,
    suggest::SuggestId,
};

pub use crate::review::ReviewControl;

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum Focus {
    Back,
    ChooseFolder,
    Search,
    Action,
    Restart,
    Journal,
    Header(SortColumn),
    #[default]
    List,
    ClearSelection,
    ReviewSelection,
    Review(ReviewControl),
    FoldersTab,
    SuggestionsTab,
    /// The button of the page of the suggestions.
    SuggestAction,
}

impl Focus {
    pub(crate) fn order(self) -> u8 {
        match self {
            Self::Back => 0,
            Self::ChooseFolder => 1,
            Self::Search => 2,
            Self::Action => 3,
            Self::Restart => 4,
            Self::Header(column) => 5 + column as u8,
            Self::List => 10,
            Self::ClearSelection => 11,
            Self::ReviewSelection => 12,
            Self::Journal => 13,
            Self::Review(control) => 14 + control.order(),
            Self::FoldersTab => 40,
            Self::SuggestionsTab => 41,
            Self::SuggestAction => 42,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Tab { backwards: bool },
    Move(RowMove),
    Enter,
    Space,
    ContextMenu,
    Find,
    Escape,
    AltLeft,
    Refresh,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputState {
    pub focus: Focus,
    pub drives: bool,
    pub search: bool,
    pub can_search: bool,
    pub can_use_rows: bool,
    pub current: Option<RowKey>,
    /// The row of the list of suggestions, if that is what is shown.
    pub suggestion: Option<(SuggestId, u64)>,
    pub suggesting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputIntent {
    Tab {
        backwards: bool,
    },
    Press(Focus),
    ScrollTo(u64),
    ConfirmReview(ReviewId),
    FocusReviewRow(ReviewId, u64),
    ReviewDetails,
    SetFocus(Focus),
    FocusDrive(unhoard_app::host::VolumeKey),
    OpenDrive(unhoard_app::host::VolumeKey),
    FocusRow(RowKey),
    SetOpen {
        row: RowKey,
        open: bool,
    },
    FocusSearch,
    ClearSearch,
    Refresh,
    Move(RowMove),
    Current(RowKey),
    Check {
        row: RowKey,
        make_current: bool,
    },
    ClearSelection(u64),
    OpenBranch {
        row: Option<RowKey>,
        toggle: bool,
    },
    RowMenu(Option<RowKey>),
    Sort(SortColumn),
    SuggestRow(SuggestId, u64),
    SuggestCheck(SuggestId, u64),
    /// Turns it if not told which way.
    SuggestOpen(SuggestId, u64, Option<bool>),
}

impl InputIntent {
    pub(crate) fn accepts_repeat(self) -> bool {
        matches!(self, Self::Move(_) | Self::Tab { .. })
    }
}

pub const ROW_ACTIONS: [PathAction; 2] = [PathAction::OpenInExplorer, PathAction::Copy];

pub fn key_intent(key: Key, state: InputState) -> Option<InputIntent> {
    use Focus::*;
    use InputIntent::*;
    let list = state.focus == List;
    let branch = matches!(key, Key::Move(RowMove::Left | RowMove::Right));
    Some(match key {
        Key::Tab { backwards } => Tab { backwards },
        Key::Find if state.can_search => FocusSearch,
        Key::Escape if state.suggesting => return None,
        Key::Escape if state.can_search || state.search => ClearSearch,
        Key::Refresh => Refresh,
        Key::Move(movement) if list && state.suggesting => {
            let (id, rank) = state.suggestion?;
            match movement {
                RowMove::Left => SuggestOpen(id, rank, Some(false)),
                RowMove::Right => SuggestOpen(id, rank, Some(true)),
                _ => Move(movement),
            }
        }
        Key::Enter if list && state.suggesting => {
            let (id, rank) = state.suggestion?;
            SuggestOpen(id, rank, None)
        }
        Key::Space if list && state.suggesting => {
            let (id, rank) = state.suggestion?;
            SuggestCheck(id, rank)
        }
        Key::Move(movement)
            if list && (state.drives || state.can_use_rows) && !(state.search && branch) =>
        {
            Move(movement)
        }
        Key::ContextMenu if list && state.can_use_rows => RowMenu(None),
        Key::Enter | Key::Space
            if matches!(
                state.focus,
                Back | ChooseFolder
                    | Action
                    | Restart
                    | Header(_)
                    | Focus::ClearSelection
                    | ReviewSelection
                    | FoldersTab
                    | SuggestionsTab
                    | SuggestAction
            ) || list && state.drives =>
        {
            Press(state.focus)
        }
        Key::Enter if list && state.can_use_rows && !state.search => OpenBranch {
            row: None,
            toggle: false,
        },
        Key::Space if list && state.can_use_rows => Check {
            row: state.current?,
            make_current: false,
        },
        _ => return None,
    })
}

pub(crate) fn row_intent(row: RowKey, branch_hit: bool, double: bool, search: bool) -> InputIntent {
    if !search && (branch_hit || double) {
        InputIntent::OpenBranch {
            row: Some(row),
            toggle: branch_hit,
        }
    } else {
        InputIntent::Current(row)
    }
}

pub(crate) fn row_command(intent: InputIntent) -> Option<Command> {
    match intent {
        InputIntent::Move(movement) => Some(Command::Navigate(movement)),
        InputIntent::Current(row) => Some(Command::SetCurrent(row)),
        InputIntent::SetOpen { row, open } => Some(Command::SetOpen { row, open }),
        InputIntent::Check { row, make_current } => {
            Some(Command::ToggleChecked { row, make_current })
        }
        InputIntent::ClearSelection(generation) => Some(Command::ClearSelection { generation }),
        InputIntent::OpenBranch { row, toggle } => Some(Command::OpenBranch { row, toggle }),
        _ => None,
    }
}

pub fn next_sort(current: SortOrder, column: SortColumn) -> SortOrder {
    let descending = if current.column == column {
        !current.descending
    } else {
        column != SortColumn::Name
    };
    SortOrder { column, descending }
}

pub(crate) fn tab_focus(controls: &[Focus], from: Focus, backwards: bool) -> Focus {
    let next = match controls.iter().position(|&focus| focus == from) {
        Some(index) if backwards => index.checked_sub(1).unwrap_or(controls.len() - 1),
        Some(index) => (index + 1) % controls.len(),
        None if backwards => controls.len().saturating_sub(1),
        None => 0,
    };
    controls.get(next).copied().unwrap_or_default()
}
