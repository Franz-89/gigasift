mod providers;
mod tree;
mod variant;

pub use tree::*;

use gigasift_app::{
    Phase,
    text::{TextKey, text},
};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, ThreadId},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND as WinHwnd, LPARAM as WinLparam, WPARAM as WinWparam},
    UI::Accessibility::*,
};
use windows_core::{BSTR, Result};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

use crate::window;

pub(crate) struct Connection {
    bridge: Arc<Bridge>,
    pub root: IRawElementProviderSimple,
}

pub(super) struct Bridge {
    hwnd: usize,
    edit: usize,
    thread: ThreadId,
    alive: AtomicBool,
}

impl Bridge {
    fn new(hwnd: HWND, edit: HWND) -> Self {
        Self {
            hwnd: hwnd as usize,
            edit: edit as usize,
            thread: thread::current().id(),
            alive: AtomicBool::new(true),
        }
    }

    fn hwnd(&self) -> HWND {
        self.hwnd as HWND
    }

    fn edit(&self) -> HWND {
        self.edit as HWND
    }

    fn check(&self) -> Result<()> {
        if self.alive.load(Ordering::Acquire) && self.thread == thread::current().id() {
            Ok(())
        } else {
            Err(providers::unavailable())
        }
    }

    fn snapshot(&self) -> Result<Arc<AccessSnapshot>> {
        self.check()?;
        // SAFETY: The bridge is live and COM dispatched the call on the HWND's STA.
        unsafe { window::access_snapshot(self.hwnd()) }.ok_or_else(providers::unavailable)
    }

    fn root(&self) -> Result<IRawElementProviderSimple> {
        self.check()?;
        // SAFETY: The bridge is live and COM dispatched the call on the HWND's STA.
        unsafe { window::access_root(self.hwnd()) }.ok_or_else(providers::unavailable)
    }

    fn queue(&self, action: AccessAction) -> Result<()> {
        let snapshot = self.snapshot()?;
        providers::validate(&snapshot, action)?;
        // SAFETY: Snapshot access verified the owning thread and window lifetime.
        unsafe { window::queue_access(self.hwnd(), action) }
            .then_some(())
            .ok_or_else(providers::unavailable)
    }
}

impl Connection {
    pub fn new(hwnd: HWND, edit: HWND) -> Self {
        let bridge = Arc::new(Bridge::new(hwnd, edit));
        Self {
            root: providers::root(Arc::clone(&bridge)),
            bridge,
        }
    }

    pub fn object(&self, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: This is the live HWND's WM_GETOBJECT and its provider is kept alive.
        unsafe {
            UiaReturnRawElementProvider(
                WinHwnd(self.bridge.hwnd()),
                WinWparam(wparam),
                WinLparam(lparam),
                &self.root,
            )
            .0
        }
    }

    pub fn detach(&self) {
        self.bridge.alive.store(false, Ordering::Release);
        // SAFETY: The HWND is still valid during WM_NCDESTROY.
        unsafe {
            UiaReturnRawElementProvider(
                WinHwnd(self.bridge.hwnd()),
                WinWparam(0),
                WinLparam(0),
                None,
            );
        }
    }

    pub fn raise(&self, events: Changes) {
        if events.structure && self.bridge.check().is_ok() {
            // SAFETY: A children-invalidated event needs no runtime ID.
            let _ = unsafe {
                UiaRaiseStructureChangedEvent(
                    &self.root,
                    StructureChangeType_ChildrenInvalidated,
                    std::ptr::null_mut(),
                    0,
                )
            };
        }
        for (target, event) in [
            (events.focus, UIA_AutomationFocusChangedEventId),
            (events.selection, UIA_SelectionItem_ElementSelectedEventId),
        ] {
            if let Some(id) = target
                && self.bridge.check().is_ok()
                && let Ok(node) = providers::simple(&self.bridge, id)
            {
                // SAFETY: The provider is held live across this UIA call.
                let _ = unsafe { UiaRaiseAutomationEvent(&node, event) };
            }
        }
        for (id, open) in events.expanded {
            if self.bridge.check().is_err() {
                break;
            }
            if let Ok(node) = providers::simple(&self.bridge, id) {
                let state = |open| {
                    variant::variant_i32(if open {
                        ExpandCollapseState_Expanded.0
                    } else {
                        ExpandCollapseState_Collapsed.0
                    })
                };
                // SAFETY: The provider and both integer variants are live for the call.
                let _ = unsafe {
                    UiaRaiseAutomationPropertyChangedEvent(
                        &node,
                        UIA_ExpandCollapseExpandCollapseStatePropertyId,
                        &state(!open),
                        &state(open),
                    )
                };
            }
        }
        for (id, before, after) in events.toggled {
            if self.bridge.check().is_err() {
                break;
            }
            if let Ok(node) = providers::simple(&self.bridge, id) {
                // SAFETY: The provider and both state variants are live for the call.
                let _ = unsafe {
                    UiaRaiseAutomationPropertyChangedEvent(
                        &node,
                        UIA_ToggleToggleStatePropertyId,
                        &variant::variant_i32(before.0),
                        &variant::variant_i32(after.0),
                    )
                };
            }
        }
        if let Some(message) = events.message
            && self.bridge.check().is_ok()
        {
            // SAFETY: The root and strings are valid through the notification.
            let _ = unsafe {
                UiaRaiseNotificationEvent(
                    &self.root,
                    NotificationKind_Other,
                    if events.progress {
                        NotificationProcessing_MostRecent
                    } else {
                        NotificationProcessing_ImportantMostRecent
                    },
                    &BSTR::from(message),
                    &BSTR::from("Gigasift"),
                )
            };
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: The window has detached and the owning STA is outside its message loop.
        // This process hosts only this window's providers.
        let _ = unsafe { UiaDisconnectAllProviders() };
    }
}

pub(crate) fn listening() -> bool {
    // SAFETY: This function only reads UI Automation's listener flag.
    unsafe { UiaClientsAreListening().as_bool() }
}

#[derive(Default)]
pub(crate) struct Changes {
    structure: bool,
    focus: Option<AccessId>,
    selection: Option<AccessId>,
    expanded: Vec<(AccessId, bool)>,
    toggled: Vec<(AccessId, ToggleState, ToggleState)>,
    pub(crate) message: Option<String>,
    pub(crate) progress: bool,
}

#[derive(Default)]
pub(crate) struct Events {
    previous: Option<Arc<AccessSnapshot>>,
    progress_at: Option<Instant>,
}

impl Events {
    pub fn start(&mut self, snapshot: Arc<AccessSnapshot>, now: Instant) {
        self.previous.get_or_insert(snapshot);
        self.progress_at.get_or_insert(now);
    }

    pub fn observe(&mut self, snapshot: Option<Arc<AccessSnapshot>>, now: Instant) -> Changes {
        let Some(snapshot) = snapshot else {
            return Changes::default();
        };
        let Some(old) = self.previous.replace(Arc::clone(&snapshot)) else {
            self.progress_at = Some(now);
            return Changes::default();
        };
        let mut changes = Changes {
            structure: old
                .nodes
                .iter()
                .map(|n| n.id)
                .ne(snapshot.nodes.iter().map(|n| n.id)),
            focus: (!snapshot.native_focus && snapshot.focused != old.focused)
                .then_some(snapshot.focused)
                .flatten(),
            ..Default::default()
        };
        changes.selection = snapshot.nodes.iter().find_map(|node| {
            (node.current
                && changes.focus != Some(node.id)
                && old.node(node.id).is_none_or(|old| !old.current))
            .then_some(node.id)
        });
        let label = |key| text(snapshot.locale, key);
        let mut messages = Vec::new();
        let result = snapshot
            .nodes
            .iter()
            .find(|node| matches!(node.id, AccessId::RemovalResult(_)));
        if let Some(result) = result {
            if old.node(result.id).is_none() {
                messages.push(format!("{}. {}", result.name, result.detail));
            }
        } else if snapshot.generation.is_some() && snapshot.generation != old.generation {
            messages.push(label(if old.generation.is_some() {
                TextKey::AccessRefreshReady
            } else {
                TextKey::Phase(Phase::Ready)
            }));
        } else if snapshot.phase != old.phase && snapshot.phase != Phase::Ready {
            messages.push(label(TextKey::Phase(snapshot.phase)));
        }
        if snapshot.notices != old.notices && !snapshot.notices.is_empty() {
            messages.push(snapshot.notices.clone());
        }
        if let Some(panel) = snapshot.node(AccessId::Shrink)
            && old.node(panel.id).is_none_or(|old| old.name != panel.name)
        {
            messages.push(panel.name.clone());
        }
        // The arrows change a setting whose row keeps the focus.
        if let Some(id @ AccessId::SettingsRow(_)) = snapshot.focused
            && old.focused == Some(id)
            && let (Some(before), Some(now)) = (old.node(id), snapshot.node(id))
            && before.name != now.name
        {
            messages.push(now.name.clone());
        }
        if snapshot.checked_count != old.checked_count && messages.is_empty() {
            messages.push(label(TextKey::SelectedItems(snapshot.checked_count)));
        }
        if let Some(search) = snapshot.search
            && Some(search) != old.search
            && !search.running
        {
            messages.push(label(TextKey::SearchStatus(search)));
        }
        if let Some(sort) = snapshot.sort
            && old.sort.is_some_and(|previous| previous != sort)
        {
            messages.push(format!(
                "{}, {}",
                label(crate::grid::column_label(sort.column)),
                label(TextKey::AccessDescending(sort.descending))
            ));
        }
        if snapshot.page_revision != old.page_revision && snapshot.generation == old.generation {
            let opened: HashMap<_, _> = old
                .nodes
                .iter()
                .filter_map(|node| node.open.map(|open| (node.id, open)))
                .collect();
            changes.expanded = snapshot
                .nodes
                .iter()
                .filter_map(|node| {
                    let open = node.open?;
                    opened
                        .get(&node.id)
                        .is_some_and(|old| *old != open)
                        .then_some((node.id, open))
                })
                .collect();
        }
        let old_checks: HashMap<_, _> = old
            .nodes
            .iter()
            .filter(|node| node.kind == AccessKind::CheckBox)
            .map(|node| (node.id, providers::toggle_state(&node.check)))
            .collect();
        changes.toggled = snapshot
            .nodes
            .iter()
            .filter(|node| node.kind == AccessKind::CheckBox)
            .filter_map(|node| {
                let before = *old_checks.get(&node.id)?;
                let after = providers::toggle_state(&node.check);
                (before != after).then_some((node.id, before, after))
            })
            .collect();
        if messages.is_empty()
            && self
                .progress_at
                .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1))
        {
            let cancel = AccessId::Control(crate::input::Focus::Review(
                crate::review::ReviewControl::Cancel,
            ));
            if let Some(node) = snapshot.node(AccessId::RemovalProgress) {
                if snapshot.node(cancel).is_some_and(|button| button.enabled)
                    && old
                        .node(node.id)
                        .is_some_and(|old| old.detail != node.detail)
                {
                    messages.push(node.detail.clone());
                }
            } else if let Some(node) = snapshot.node(AccessId::ShrinkProgress)
                && let Some(old) = old.node(node.id)
                // At each tenth of it.
                && old.position != node.position
            {
                messages.push(node.detail.clone());
            } else if let Some(search) = snapshot
                .search
                .filter(|search| search.running && Some(*search) != old.search)
            {
                messages.push(label(TextKey::SearchStatus(search)));
            } else if let Some(items) = snapshot
                .progress
                .filter(|items| Some(*items) != old.progress)
            {
                messages.push(label(TextKey::Items(items)));
            }
            changes.progress = !messages.is_empty();
        }
        if !messages.is_empty() {
            self.progress_at = Some(now);
            changes.message = Some(messages.join(" "));
        }
        changes
    }
}

#[cfg(test)]
#[path = "../../tests/accessibility/providers.rs"]
mod tests;
