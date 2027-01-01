use std::ptr::null;
use unhoard_app::{
    PathAction,
    removal::RemovalMode,
    text::{Locale, SettingsNote, TextKey, text},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    UI::WindowsAndMessaging::*,
};

use crate::input::ROW_ACTIONS;

pub(crate) enum RowAction {
    Path(PathAction),
    Review(RemovalMode),
    Ignore,
    Journal,
}

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: This object uniquely owns the popup.
        unsafe { DestroyMenu(self.0) };
    }
}

pub(crate) fn row_menu(
    window: HWND,
    point: POINT,
    locale: Locale,
    can_review: bool,
    can_open_journal: bool,
) -> Option<RowAction> {
    // SAFETY: CreatePopupMenu returns a new menu on success.
    let handle = unsafe { CreatePopupMenu() };
    if handle.is_null() {
        return None;
    }
    let menu = Menu(handle);
    for (index, key) in [
        TextKey::OpenInExplorer,
        TextKey::CopyPath,
        TextKey::DeleteMenu,
        TextKey::ZipMenu,
        TextKey::Settings(SettingsNote::AlwaysIgnore),
        TextKey::Journal,
    ]
    .into_iter()
    .enumerate()
    {
        let label: Vec<_> = text(locale, key).encode_utf16().chain([0]).collect();
        let flags = MF_STRING
            | if matches!(index, 2 | 3) && !can_review || index == 5 && !can_open_journal {
                MF_GRAYED
            } else {
                0
            };
        // SAFETY: The menu is live and AppendMenuW copies the terminated label.
        if unsafe { AppendMenuW(menu.0, flags, index + 1, label.as_ptr()) } == 0 {
            return None;
        }
    }
    // SAFETY: The caller owns the live HWND and holds no model borrow through the modal loop.
    let selected = unsafe {
        TrackPopupMenuEx(
            menu.0,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            window,
            null(),
        )
    };
    match selected {
        1 | 2 => Some(RowAction::Path(ROW_ACTIONS[(selected - 1) as usize])),
        3 if can_review => Some(RowAction::Review(RemovalMode::Recycle)),
        4 if can_review => Some(RowAction::Review(RemovalMode::Zip)),
        5 => Some(RowAction::Ignore),
        6 if can_open_journal => Some(RowAction::Journal),
        _ => None,
    }
}
