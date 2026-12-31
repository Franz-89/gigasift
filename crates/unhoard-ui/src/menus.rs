use std::ptr::null;
use unhoard_app::{
    PathAction,
    removal::RemovalMode,
    text::{Locale, TextKey, text},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    UI::WindowsAndMessaging::*,
};

use crate::input::ROW_ACTIONS;

pub(crate) enum RowAction {
    Path(PathAction),
    Review(RemovalMode),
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
    ]
    .into_iter()
    .enumerate()
    {
        let label: Vec<_> = text(locale, key).encode_utf16().chain([0]).collect();
        let flags = MF_STRING
            | if index >= 2 && !can_review {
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
        _ => None,
    }
}
