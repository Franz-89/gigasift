use std::ptr::null;
use unhoard_app::{
    PathAction,
    text::{Locale, TextKey, text},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    UI::WindowsAndMessaging::*,
};

use crate::input::ROW_ACTIONS;

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: This object uniquely owns the popup.
        unsafe { DestroyMenu(self.0) };
    }
}

pub(crate) fn row_menu(window: HWND, point: POINT, locale: Locale) -> Option<PathAction> {
    // SAFETY: CreatePopupMenu returns a new menu on success.
    let handle = unsafe { CreatePopupMenu() };
    if handle.is_null() {
        return None;
    }
    let menu = Menu(handle);
    for (index, action) in ROW_ACTIONS.into_iter().enumerate() {
        let key = match action {
            PathAction::OpenInExplorer => TextKey::OpenInExplorer,
            PathAction::Copy => TextKey::CopyPath,
        };
        let label: Vec<_> = text(locale, key).encode_utf16().chain([0]).collect();
        // SAFETY: The menu is live and AppendMenuW copies the terminated label.
        if unsafe { AppendMenuW(menu.0, MF_STRING, index + 1, label.as_ptr()) } == 0 {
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
    selected
        .checked_sub(1)
        .and_then(|index| ROW_ACTIONS.get(index as usize))
        .copied()
}
