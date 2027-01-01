use gigasift_app::{
    PathAction,
    removal::RemovalMode,
    shrink::Way,
    text::{Locale, ProgramNote, SettingsNote, ShrinkNote, TextKey, text},
};
use std::ptr::null;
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
    Program,
    Shrink(Way),
}

/// What the menu offers of this row.
#[derive(Clone, Copy)]
pub(crate) struct CanDo {
    pub review: bool,
    pub open_journal: bool,
    /// Left out of the menu if not.
    pub show_program: bool,
    /// Left out of the menu if not.
    pub shrink: bool,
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
    can: CanDo,
) -> Option<RowAction> {
    // SAFETY: CreatePopupMenu returns a new menu on success.
    let handle = unsafe { CreatePopupMenu() };
    if handle.is_null() {
        return None;
    }
    let menu = Menu(handle);
    let [open, copy] = ROW_ACTIONS.map(RowAction::Path);
    let note = |way| TextKey::Shrink(ShrinkNote::Ask(way));
    let recycle = RowAction::Review(RemovalMode::Recycle);
    let zip = RowAction::Review(RemovalMode::Zip);
    let ignore = TextKey::Settings(SettingsNote::AlwaysIgnore);
    let show_program = TextKey::Programs(ProgramNote::ShowInPrograms);
    // Whether each one is there, and whether it can be chosen.
    let items = [
        (TextKey::OpenInExplorer, open, true, true),
        (TextKey::CopyPath, copy, true, true),
        (TextKey::DeleteMenu, recycle, true, can.review),
        (TextKey::ZipMenu, zip, true, can.review),
        (
            note(Way::Compress),
            RowAction::Shrink(Way::Compress),
            can.shrink,
            true,
        ),
        (
            note(Way::Decompress),
            RowAction::Shrink(Way::Decompress),
            can.shrink,
            true,
        ),
        (ignore, RowAction::Ignore, true, true),
        (TextKey::Journal, RowAction::Journal, true, can.open_journal),
        (show_program, RowAction::Program, can.show_program, true),
    ];
    for (index, (key, _, there, enabled)) in items.iter().enumerate() {
        if !there {
            continue;
        }
        let label: Vec<_> = text(locale, *key).encode_utf16().chain([0]).collect();
        let flags = MF_STRING | if *enabled { 0 } else { MF_GRAYED };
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
    let chosen = usize::try_from(selected).ok()?.checked_sub(1)?;
    let (_, action, there, enabled) = items.into_iter().nth(chosen)?;
    (there && enabled).then_some(action)
}
