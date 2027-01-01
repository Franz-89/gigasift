#![cfg(windows)]

use std::{io, process::ExitCode, ptr::null_mut};
use windows::Win32::{
    Foundation::HWND,
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    UI::Accessibility::{
        CUIAutomation, ExpandCollapseState_Expanded, IUIAutomation, IUIAutomationElement,
        IUIAutomationElement4, IUIAutomationExpandCollapsePattern,
        IUIAutomationSelectionItemPattern, TreeScope_Descendants, UIA_EditControlTypeId,
        UIA_ExpandCollapsePatternId, UIA_HeaderItemControlTypeId, UIA_ListItemControlTypeId,
        UIA_SelectionItemPatternId, UIA_TreeItemControlTypeId,
    },
};
use windows_core::Interface;
use windows_sys::Win32::{
    Foundation::{HWND as RawHwnd, LPARAM, RECT},
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{
            EnumWindows, FindWindowExW, GetClassNameW, GetWindowRect, IsWindowVisible,
        },
    },
};
use windows_sys::w;

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This balances the successful call to CoInitializeEx on this thread.
        unsafe { CoUninitialize() };
    }
}

unsafe extern "system" fn find(hwnd: RawHwnd, target: LPARAM) -> i32 {
    let mut class = [0u16; 256];
    // SAFETY: Windows supplies the HWND and the class buffer is writable.
    let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) } as usize;
    let class = String::from_utf16_lossy(&class[..len]);
    // SAFETY: Windows supplies a top-level HWND during enumeration.
    let visible = unsafe { IsWindowVisible(hwnd) } != 0;
    if visible && (class == "Gigasift.HostWindow" || class.starts_with("Gigasift.MainWindow.")) {
        // SAFETY: EnumWindows runs synchronously and target points to the caller's HWND slot.
        unsafe { *(target as *mut RawHwnd) = hwnd };
        0
    } else {
        1
    }
}

fn print(element: &IUIAutomationElement, window: RECT, hide: bool) -> windows_core::Result<bool> {
    // SAFETY: All queries read properties from a live UI Automation element on this apartment.
    let (kind, name, private, enabled, focused, offscreen, rect, status) = unsafe {
        let kind = element.CurrentControlType()?;
        (
            String::from_utf16_lossy(&element.CurrentLocalizedControlType()?),
            String::from_utf16_lossy(&element.CurrentName()?),
            kind == UIA_ListItemControlTypeId || kind == UIA_TreeItemControlTypeId,
            element.CurrentIsEnabled()?.as_bool(),
            element.CurrentHasKeyboardFocus()?.as_bool(),
            element.CurrentIsOffscreen()?.as_bool(),
            element.CurrentBoundingRectangle()?,
            if kind == UIA_HeaderItemControlTypeId {
                String::from_utf16_lossy(&element.CurrentItemStatus()?)
            } else {
                String::new()
            },
        )
    };
    let empty = name.trim().is_empty();
    let inside = (rect.left >= window.left
        && rect.top >= window.top
        && rect.right <= window.right
        && rect.bottom <= window.bottom)
        || (offscreen && rect.left == rect.right && rect.top == rect.bottom);
    let name = if hide && private {
        format!("<{} chars>", name.chars().count())
    } else {
        format!("{name:?}")
    };
    // SAFETY: These calls read the current state from supported UIA patterns.
    let (selected, expanded, level, position, size) = unsafe {
        let selected = element
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .ok()
            .map(|pattern| pattern.CurrentIsSelected().map(|state| state.as_bool()))
            .transpose()?;
        let expanded = element
            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
            .ok()
            .map(|pattern| {
                pattern
                    .CurrentExpandCollapseState()
                    .map(|state| state == ExpandCollapseState_Expanded)
            })
            .transpose()?;
        let item: IUIAutomationElement4 = element.cast()?;
        (
            selected,
            expanded,
            item.CurrentLevel()?,
            item.CurrentPositionInSet()?,
            item.CurrentSizeOfSet()?,
        )
    };
    let status = if status.is_empty() {
        String::new()
    } else {
        format!(" status={status:?}")
    };
    println!(
        "{kind} {name} enabled={enabled} focused={focused} offscreen={offscreen} selected={selected:?} expanded={expanded:?} level={level} position={position} size_of_set={size}{status} [{}, {}, {}, {}]{}{}",
        rect.left,
        rect.top,
        rect.right,
        rect.bottom,
        if empty { " unnamed" } else { "" },
        if inside { "" } else { " outside" }
    );
    Ok(!empty && inside)
}

fn check(hide: bool) -> Result<bool, Box<dyn std::error::Error>> {
    // SAFETY: The checker uses its own MTA and balances COM initialization on return.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let _apartment = Apartment;
    let mut hwnd: RawHwnd = null_mut();
    let mut bounds = RECT::default();
    // SAFETY: This is the checker's only thread. Enumeration and rectangle queries use live buffers.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        EnumWindows(Some(find), (&raw mut hwnd) as LPARAM);
        if hwnd.is_null() || GetWindowRect(hwnd, &mut bounds) == 0 {
            return Err(io::Error::other("No open Gigasift window").into());
        }
    }
    // SAFETY: COM is initialized on this thread.
    let uia: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
    Ok(check_window(&uia, hwnd, bounds, hide)?)
}

pub(crate) fn check_window(
    uia: &IUIAutomation,
    hwnd: RawHwnd,
    bounds: RECT,
    hide: bool,
) -> windows_core::Result<bool> {
    // SAFETY: The caller's COM client targets a live window and only reads its properties.
    unsafe {
        let root = uia.ElementFromHandle(HWND(hwnd))?;
        let mut valid = print(&root, bounds, hide)?;
        let edit = FindWindowExW(hwnd, null_mut(), w!("EDIT"), std::ptr::null());
        let elements = root.FindAll(TreeScope_Descendants, &uia.ControlViewCondition()?)?;
        for i in 0..elements.Length()? {
            let element = elements.GetElement(i)?;
            if String::from_utf16_lossy(&element.CurrentFrameworkId()?) == "Gigasift"
                || (!edit.is_null()
                    && element.CurrentNativeWindowHandle()?.0 == edit
                    && element.CurrentControlType()? == UIA_EditControlTypeId)
            {
                valid &= print(&element, bounds, hide)?;
            }
        }
        Ok(valid)
    }
}

fn main() -> ExitCode {
    match check(std::env::args_os().any(|arg| arg == "--names-hidden")) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
