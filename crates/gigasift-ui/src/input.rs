use gigasift_app::{
    Command, PathAction, RowKey, RowMove, SortColumn, SortOrder,
    map::{MapCommand, Towards},
    removal::ReviewId,
};

pub use crate::review::ReviewControl;
pub use crate::settings::{SettingsControl, Step};
pub use crate::side::{PageId, Tab};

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
    Tab(Tab),
    /// A button of a page beside the folders, from the first.
    SideAction(u8),
    /// The button that opens the settings.
    OpenSettings,
    Settings(SettingsControl),
    /// The folder so many levels above the one on the map.
    MapUp(u8),
    /// A button of the panel about compressing, from the first.
    Shrink(u8),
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
            Self::Tab(tab) => 40 + tab as u8,
            Self::Shrink(index) => 46 + index,
            Self::SideAction(index) => 50 + index,
            Self::OpenSettings => 120,
            Self::Settings(control) => 121 + control as u8,
            Self::MapUp(levels) => 130 + levels,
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
    Backspace,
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
    /// The row of the list beside the folders, if that is what is shown.
    pub side_row: Option<(PageId, u64)>,
    pub side: bool,
    /// The page asks or tells something in place of its list, and Escape presses this button.
    pub answer: Option<Focus>,
    /// What is typed in the search field filters the page that is shown.
    pub filter: bool,
    pub map: bool,
    /// What the current item of the map leads into.
    pub map_folder: Option<RowKey>,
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
    FocusDrive(gigasift_app::host::VolumeKey),
    OpenDrive(gigasift_app::host::VolumeKey),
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
    SideRow(PageId, u64),
    SideCheck(PageId, u64),
    /// Turns it if not told which way.
    SideOpen(PageId, u64, Option<bool>),
    Map(MapCommand),
    MapMove(Towards),
    SettingsRow(u64),
    /// Changes the setting of a row, or else of the current one.
    Setting(Option<u64>, Step),
}

impl InputIntent {
    pub(crate) fn accepts_repeat(self) -> bool {
        matches!(
            self,
            Self::Move(_)
                | Self::MapMove(_)
                | Self::Tab { .. }
                | Self::Setting(_, Step::Less | Step::More)
        )
    }
}

pub const ROW_ACTIONS: [PathAction; 2] = [PathAction::OpenInExplorer, PathAction::Copy];

pub fn key_intent(key: Key, state: InputState) -> Option<InputIntent> {
    use Focus::*;
    use InputIntent::*;
    let list = state.focus == List;
    let branch = matches!(key, Key::Move(RowMove::Left | RowMove::Right));
    Some(match key {
        Key::Tab { backwards } => InputIntent::Tab { backwards },
        Key::Find if state.can_search => FocusSearch,
        Key::Escape if state.answer.is_some() && state.focus != Search => Press(state.answer?),
        Key::Escape if state.side && !state.filter => return None,
        Key::Escape if state.can_search || state.search => ClearSearch,
        Key::Refresh => Refresh,
        Key::Backspace if state.map && list => Map(MapCommand::Up(1)),
        Key::Move(movement) if list && state.map => MapMove(match movement {
            RowMove::Left => Towards::Left,
            RowMove::Right => Towards::Right,
            RowMove::Up => Towards::Up,
            RowMove::Down => Towards::Down,
            _ => return None,
        }),
        Key::Enter if list && state.map => Map(MapCommand::Enter(state.map_folder?)),
        Key::Move(movement) if list && state.side => {
            let (id, rank) = state.side_row?;
            match movement {
                RowMove::Left => SideOpen(id, rank, Some(false)),
                RowMove::Right => SideOpen(id, rank, Some(true)),
                _ => Move(movement),
            }
        }
        Key::Enter if list && state.side => {
            let (id, rank) = state.side_row?;
            SideOpen(id, rank, None)
        }
        Key::Space if list && state.side && !state.map => {
            let (id, rank) = state.side_row?;
            SideCheck(id, rank)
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
                    | Focus::Tab(_)
                    | SideAction(_)
                    | OpenSettings
                    | MapUp(_)
                    | Shrink(_)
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
