#![allow(non_upper_case_globals)]

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    ptr::null_mut,
    sync::Arc,
};
use windows::Win32::{
    Foundation::HWND,
    System::{Com::SAFEARRAY, Variant::VARIANT},
    UI::Accessibility::*,
};
use windows_core::{BOOL, Error, HRESULT, IUnknown, IUnknownImpl, Interface, Result, implement};
use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;

use super::{
    AccessAction, AccessBounds, AccessId, AccessKind, AccessNode, AccessSnapshot, Bridge,
    accessibility_intent, variant::*,
};
use crate::input::Focus;

pub(super) fn unavailable() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

fn invalid() -> Error {
    Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32))
}

fn disabled() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTENABLED as i32))
}

fn no_element<T>() -> Result<T> {
    // The COM out pointer is null when there is no provider.
    Err(Error::empty())
}

pub(super) fn root(bridge: Arc<Bridge>) -> IRawElementProviderSimple {
    Root { bridge }.into()
}

pub(super) fn simple(bridge: &Arc<Bridge>, id: AccessId) -> Result<IRawElementProviderSimple> {
    if id == AccessId::Root {
        bridge.root()
    } else {
        let provider: IRawElementProviderSimple2 = Node {
            bridge: Arc::clone(bridge),
            id,
        }
        .into();
        Ok(provider.into())
    }
}

fn fragment(bridge: &Arc<Bridge>, id: Option<AccessId>) -> Result<IRawElementProviderFragment> {
    match id {
        Some(id) => simple(bridge, id)?.cast(),
        None => no_element(),
    }
}

fn bounds(bounds: AccessBounds) -> UiaRect {
    UiaRect {
        left: f64::from(bounds.left),
        top: f64::from(bounds.top),
        width: f64::from(bounds.right.saturating_sub(bounds.left).max(0)),
        height: f64::from(bounds.bottom.saturating_sub(bounds.top).max(0)),
    }
}

fn search(id: AccessId) -> bool {
    id == AccessId::Control(Focus::Search)
}

impl Bridge {
    fn edit_visible(&self) -> bool {
        // SAFETY: The bridge was checked on the STA and its EDIT still belongs to the window.
        unsafe { IsWindowVisible(self.edit()) != 0 }
    }
}

fn property(
    snapshot: &AccessSnapshot,
    node: &AccessNode,
    id: UIA_PROPERTY_ID,
    native_edit: bool,
) -> VARIANT {
    let kind = match node.kind {
        AccessKind::Window => UIA_WindowControlTypeId,
        AccessKind::Button => UIA_ButtonControlTypeId,
        AccessKind::Radio => UIA_RadioButtonControlTypeId,
        AccessKind::Tab => UIA_TabItemControlTypeId,
        AccessKind::Group if node.id == AccessId::Tabs => UIA_TabControlTypeId,
        AccessKind::Group => UIA_GroupControlTypeId,
        AccessKind::Drive => UIA_ListItemControlTypeId,
        AccessKind::Edit => UIA_EditControlTypeId,
        AccessKind::Header => UIA_HeaderItemControlTypeId,
        AccessKind::List => UIA_ListControlTypeId,
        AccessKind::Tree => UIA_TreeControlTypeId,
        AccessKind::Row
            if matches!(
                node.id,
                AccessId::ReviewRow(..) | AccessId::ResultRow(..) | AccessId::SettingsRow(_)
            ) =>
        {
            UIA_ListItemControlTypeId
        }
        AccessKind::Row => UIA_TreeItemControlTypeId,
        AccessKind::CheckBox => UIA_CheckBoxControlTypeId,
        AccessKind::Progress => UIA_ProgressBarControlTypeId,
        AccessKind::Text => UIA_TextControlTypeId,
    };
    if native_edit && !matches!(id, UIA_NamePropertyId | UIA_FrameworkIdPropertyId) {
        return variant_empty();
    }
    match id {
        UIA_NamePropertyId => variant_bstr(&node.name),
        UIA_HelpTextPropertyId
            if matches!(
                node.id,
                AccessId::CheckBox(_)
                    | AccessId::SideCheck(..)
                    | AccessId::ReviewList
                    | AccessId::ReviewRow(..)
                    | AccessId::ResultRow(..)
            ) =>
        {
            variant_bstr(&node.detail)
        }
        UIA_ToggleToggleStatePropertyId if node.kind == AccessKind::CheckBox => {
            variant_i32(toggle_state(&node.check).0)
        }
        UIA_ItemStatusPropertyId
            if matches!(
                node.kind,
                AccessKind::Window | AccessKind::Header | AccessKind::Progress
            ) =>
        {
            variant_bstr(&node.detail)
        }
        UIA_ControlTypePropertyId => variant_i32(kind.0),
        UIA_FrameworkIdPropertyId => variant_bstr("Gigasift"),
        UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => variant_bool(true),
        UIA_IsEnabledPropertyId => variant_bool(node.enabled),
        UIA_IsKeyboardFocusablePropertyId => variant_bool(
            node.enabled
                && (node.tab.is_some() || matches!(node.kind, AccessKind::Drive | AccessKind::Row)),
        ),
        UIA_HasKeyboardFocusPropertyId => variant_bool(snapshot.focused == Some(node.id)),
        UIA_IsOffscreenPropertyId => variant_bool(
            node.bounds.right <= node.bounds.left || node.bounds.bottom <= node.bounds.top,
        ),
        UIA_LevelPropertyId if node.level > 0 => variant_i32(number(u64::from(node.level))),
        UIA_PositionInSetPropertyId if node.position > 0 => variant_i32(number(node.position)),
        UIA_SizeOfSetPropertyId if node.position > 0 => variant_i32(number(snapshot.total)),
        _ => variant_empty(),
    }
}

fn number(value: u64) -> i32 {
    value.min(i32::MAX as u64) as i32
}

fn next(snapshot: &AccessSnapshot, id: AccessId, dir: NavigateDirection) -> Option<AccessId> {
    let children = |parent| {
        snapshot
            .nodes
            .iter()
            .filter(move |node| node.id != AccessId::Root && node.parent == parent)
    };
    let node = snapshot.node(id)?;
    match dir {
        NavigateDirection_FirstChild => children(id).next(),
        NavigateDirection_LastChild => children(id).next_back(),
        NavigateDirection_Parent if id != AccessId::Root => return Some(node.parent),
        NavigateDirection_NextSibling if id != AccessId::Root => children(node.parent)
            .skip_while(|node| node.id != id)
            .nth(1),
        NavigateDirection_PreviousSibling if id != AccessId::Root => children(node.parent)
            .rev()
            .skip_while(|node| node.id != id)
            .nth(1),
        _ => None,
    }
    .map(|node| node.id)
}

const OPTIONS: ProviderOptions =
    ProviderOptions(ProviderOptions_ServerSideProvider.0 | ProviderOptions_UseComThreading.0);

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IRawElementProviderHwndOverride,
    Agile = false
)]
struct Root {
    bridge: Arc<Bridge>,
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        self.bridge.check()?;
        Ok(OPTIONS)
    }

    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> Result<IUnknown> {
        self.bridge.check()?;
        no_element()
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let snapshot = self.bridge.snapshot()?;
        Ok(property(&snapshot, &snapshot.nodes[0], id, false))
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        self.bridge.check()?;
        // SAFETY: The provider runs on the owning STA and the HWND is still bound.
        unsafe { UiaHostProviderFromHwnd(HWND(self.bridge.hwnd())) }
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, dir: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let snapshot = self.bridge.snapshot()?;
        fragment(&self.bridge, next(&snapshot, AccessId::Root, dir))
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        self.bridge.check()?;
        Ok(null_mut())
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        Ok(bounds(self.bridge.snapshot()?.nodes[0].bounds))
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        self.bridge.check()?;
        Ok(null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        self.bridge.queue(AccessAction::Focus(AccessId::Root))
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        self.bridge.root()?.cast()
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let snapshot = self.bridge.snapshot()?;
        let id = snapshot.hit(x, y);
        if let Some(id) = id
            && search(id)
            && self.bridge.edit_visible()
            && snapshot
                .node(id)
                .is_some_and(|node| node.bounds.contains(x, y))
        {
            return no_element();
        }
        fragment(&self.bridge, id)
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let snapshot = self.bridge.snapshot()?;
        fragment(
            &self.bridge,
            snapshot
                .focused
                .filter(|id| !snapshot.native_focus || !search(*id)),
        )
    }
}

impl IRawElementProviderHwndOverride_Impl for Root_Impl {
    fn GetOverrideProviderForHwnd(&self, hwnd: HWND) -> Result<IRawElementProviderSimple> {
        self.bridge.check()?;
        let id = AccessId::Control(Focus::Search);
        if hwnd.0 == self.bridge.edit() && self.bridge.snapshot()?.node(id).is_some() {
            simple(&self.bridge, id)
        } else {
            no_element()
        }
    }
}

#[implement(
    IRawElementProviderSimple2,
    IRawElementProviderFragment,
    IInvokeProvider,
    IExpandCollapseProvider,
    IScrollProvider,
    ISelectionProvider,
    ISelectionItemProvider,
    IToggleProvider,
    Agile = false
)]
struct Node {
    bridge: Arc<Bridge>,
    id: AccessId,
}

impl Node_Impl {
    fn read<T>(&self, f: impl FnOnce(&AccessSnapshot, &AccessNode) -> Result<T>) -> Result<T> {
        let snapshot = self.bridge.snapshot()?;
        f(&snapshot, snapshot.node(self.id).ok_or_else(unavailable)?)
    }

    fn supports_list(&self) -> Result<crate::grid::Scroll> {
        self.read(|snapshot, node| {
            matches!(node.kind, AccessKind::List | AccessKind::Tree)
                .then(|| snapshot.scroll())
                .ok_or_else(invalid)
        })
    }

    fn reject(&self) -> Result<()> {
        self.read(|_, node| Err(if node.enabled { invalid() } else { disabled() }))
    }
}

impl IRawElementProviderSimple_Impl for Node_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        self.read(|_, _| {
            Ok(if search(self.id) {
                ProviderOptions(OPTIONS.0 | ProviderOptions_OverrideProvider.0)
            } else {
                OPTIONS
            })
        })
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        let kind = self.read(|_, node| Ok((node.kind, node.open)))?;
        if matches!(self.id, AccessId::SkippedDrive(_)) {
            return no_element();
        }
        macro_rules! pattern {
            ($interface:ty) => {{
                let interface: $interface = self.to_interface();
                Ok(interface.into())
            }};
        }
        match (pattern, kind) {
            (
                UIA_InvokePatternId,
                (AccessKind::Button | AccessKind::Header | AccessKind::Drive, _),
            ) => pattern!(IInvokeProvider),
            (UIA_ExpandCollapsePatternId, (AccessKind::Row, Some(_))) => {
                pattern!(IExpandCollapseProvider)
            }
            (UIA_TogglePatternId, (AccessKind::CheckBox, _)) => pattern!(IToggleProvider),
            (UIA_ScrollPatternId, (AccessKind::List | AccessKind::Tree, _)) => {
                pattern!(IScrollProvider)
            }
            (
                UIA_SelectionPatternId,
                (AccessKind::List | AccessKind::Tree | AccessKind::Group, _),
            ) => {
                pattern!(ISelectionProvider)
            }
            (
                UIA_SelectionItemPatternId,
                (AccessKind::Drive | AccessKind::Row | AccessKind::Radio | AccessKind::Tab, _),
            ) => {
                pattern!(ISelectionItemProvider)
            }
            _ => no_element(),
        }
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        self.read(|snapshot, node| {
            Ok(property(
                snapshot,
                node,
                id,
                search(self.id) && self.bridge.edit_visible(),
            ))
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        self.read(|_, _| Ok(()))?;
        if search(self.id) {
            // SAFETY: The EDIT is live on this STA while its parent is bound.
            unsafe { UiaHostProviderFromHwnd(HWND(self.bridge.edit())) }
        } else {
            no_element()
        }
    }
}

impl IRawElementProviderSimple2_Impl for Node_Impl {
    fn ShowContextMenu(&self) -> Result<()> {
        self.bridge.queue(AccessAction::Menu(self.id))
    }
}

impl IRawElementProviderFragment_Impl for Node_Impl {
    fn Navigate(&self, dir: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let target = self.read(|snapshot, _| Ok(next(snapshot, self.id, dir)))?;
        fragment(&self.bridge, target)
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        self.read(|_, _| Ok(()))?;
        let prefix = UiaAppendRuntimeId as i32;
        let split = |value: u64| [value as i32, (value >> 32) as i32];
        let id = match self.id {
            AccessId::Row(key) | AccessId::CheckBox(key) => {
                let (generation, slot) = key.parts();
                let [low, high] = split(generation);
                let kind = if matches!(self.id, AccessId::Row(_)) {
                    0
                } else {
                    5
                };
                return runtime_id(&[prefix, kind, low, high, slot as i32]);
            }
            AccessId::ClearSelection(generation) => {
                let [low, high] = split(generation);
                return runtime_id(&[prefix, 6, low, high]);
            }
            AccessId::ReviewModes => return runtime_id(&[prefix, 7]),
            AccessId::ReviewList => return runtime_id(&[prefix, 8]),
            AccessId::RemovalProgress => return runtime_id(&[prefix, 11]),
            AccessId::RemovalResult(review) | AccessId::ResultClose(review) => {
                let [low, high] = split(review.serial());
                let kind = if matches!(self.id, AccessId::RemovalResult(_)) {
                    12
                } else {
                    13
                };
                return runtime_id(&[prefix, kind, low, high]);
            }
            AccessId::ReviewConfirm(review) => {
                let [low, high] = split(review.serial());
                return runtime_id(&[prefix, 9, low, high]);
            }
            AccessId::ReviewRow(review, rank) | AccessId::ResultRow(review, rank) => {
                let [low, high] = split(review.serial());
                let [rank_low, rank_high] = split(rank);
                let kind = if matches!(self.id, AccessId::ResultRow(..)) {
                    14
                } else {
                    10
                };
                return runtime_id(&[prefix, kind, low, high, rank_low, rank_high]);
            }
            AccessId::Tabs => return runtime_id(&[prefix, 15]),
            AccessId::Map => return runtime_id(&[prefix, 22]),
            AccessId::Shrink => return runtime_id(&[prefix, 23]),
            AccessId::ShrinkProgress => return runtime_id(&[prefix, 24]),
            AccessId::SideList => return runtime_id(&[prefix, 16]),
            AccessId::SideRow(found, rank) | AccessId::SideCheck(found, rank) => {
                let (page, serial) = found.serial();
                let [low, high] = split(serial);
                let [rank_low, rank_high] = split(rank);
                let kind = if matches!(self.id, AccessId::SideRow(..)) {
                    17
                } else {
                    18
                };
                return runtime_id(&[prefix, kind, page, low, high, rank_low, rank_high]);
            }
            AccessId::SettingsList => return runtime_id(&[prefix, 19]),
            AccessId::SettingsRow(rank) => {
                let [low, high] = split(rank);
                return runtime_id(&[prefix, 20, low, high]);
            }
            AccessId::SettingsStep(rank, step) => {
                let [low, high] = split(rank);
                return runtime_id(&[prefix, 21, step as i32, low, high]);
            }
            AccessId::Drive(key) => {
                let mut hash = DefaultHasher::new();
                key.hash(&mut hash);
                let [low, high] = split(hash.finish());
                return runtime_id(&[prefix, 1, low, high]);
            }
            AccessId::List { session, drives } => {
                let [low, high] = split(session);
                return runtime_id(&[prefix, 2, i32::from(drives), low, high]);
            }
            AccessId::SkippedDrive(rank) => {
                let [low, high] = split(rank);
                return runtime_id(&[prefix, 4, low, high]);
            }
            AccessId::Control(Focus::Search) => return Ok(null_mut()),
            AccessId::Control(focus) => i32::from(focus.order()),
            AccessId::Refresh => 20,
            AccessId::Cancel => 21,
            AccessId::Retry => 22,
            AccessId::Text(slot) => 23 + i32::from(slot),
            AccessId::Root => return Ok(null_mut()),
        };
        runtime_id(&[prefix, 3, id])
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        self.read(|_, node| Ok(bounds(node.bounds)))
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        self.read(|_, _| Ok(null_mut()))
    }

    fn SetFocus(&self) -> Result<()> {
        self.bridge.queue(AccessAction::Focus(self.id))
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        self.read(|_, _| Ok(()))?;
        self.bridge.root()?.cast()
    }
}

impl IInvokeProvider_Impl for Node_Impl {
    fn Invoke(&self) -> Result<()> {
        self.bridge.queue(AccessAction::Invoke(self.id))
    }
}

impl IToggleProvider_Impl for Node_Impl {
    fn Toggle(&self) -> Result<()> {
        self.bridge.queue(AccessAction::Toggle(self.id))
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        self.read(|_, node| {
            if node.kind == AccessKind::CheckBox {
                Ok(toggle_state(&node.check))
            } else {
                Err(invalid())
            }
        })
    }
}

pub(super) fn toggle_state(check: &gigasift_app::CheckState) -> ToggleState {
    use gigasift_app::CheckState::*;
    match check {
        Unavailable | Empty => ToggleState_Off,
        Checked | Covered(_) => ToggleState_On,
        Mixed => ToggleState_Indeterminate,
    }
}

impl IExpandCollapseProvider_Impl for Node_Impl {
    fn Expand(&self) -> Result<()> {
        self.bridge.queue(AccessAction::Open(self.id, true))
    }

    fn Collapse(&self) -> Result<()> {
        self.bridge.queue(AccessAction::Open(self.id, false))
    }

    fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> {
        self.read(|_, node| {
            Ok(match node.open {
                Some(true) => ExpandCollapseState_Expanded,
                Some(false) => ExpandCollapseState_Collapsed,
                None => ExpandCollapseState_LeafNode,
            })
        })
    }
}

impl IScrollProvider_Impl for Node_Impl {
    fn Scroll(&self, horizontal: ScrollAmount, vertical: ScrollAmount) -> Result<()> {
        let scroll = self.supports_list()?;
        if horizontal != ScrollAmount_NoAmount {
            return self.reject();
        }
        let page = i64::from(scroll.limit.max(1));
        let offset = match vertical {
            ScrollAmount_NoAmount => return Ok(()),
            ScrollAmount_LargeDecrement => -page,
            ScrollAmount_SmallDecrement => -1,
            ScrollAmount_LargeIncrement => page,
            ScrollAmount_SmallIncrement => 1,
            _ => return self.reject(),
        };
        self.bridge.queue(AccessAction::ScrollBy(self.id, offset))
    }

    fn SetScrollPercent(&self, horizontal: f64, vertical: f64) -> Result<()> {
        self.supports_list()?;
        if horizontal != UIA_ScrollPatternNoScroll {
            return self.reject();
        }
        if vertical == UIA_ScrollPatternNoScroll {
            return Ok(());
        }
        self.bridge.queue(AccessAction::Scroll(self.id, vertical))
    }

    fn HorizontalScrollPercent(&self) -> Result<f64> {
        self.supports_list().map(|_| UIA_ScrollPatternNoScroll)
    }

    fn VerticalScrollPercent(&self) -> Result<f64> {
        let scroll = self.supports_list()?;
        Ok(if scroll.end() == 0 {
            UIA_ScrollPatternNoScroll
        } else {
            100.0 * scroll.first as f64 / scroll.end() as f64
        })
    }

    fn HorizontalViewSize(&self) -> Result<f64> {
        self.supports_list().map(|_| 100.0)
    }

    fn VerticalViewSize(&self) -> Result<f64> {
        let scroll = self.supports_list()?;
        Ok(if scroll.total == 0 {
            100.0
        } else {
            100.0 * f64::from(scroll.limit).min(scroll.total as f64) / scroll.total as f64
        })
    }

    fn HorizontallyScrollable(&self) -> Result<BOOL> {
        self.supports_list().map(|_| false.into())
    }

    fn VerticallyScrollable(&self) -> Result<BOOL> {
        self.supports_list().map(|scroll| (scroll.end() > 0).into())
    }
}

impl ISelectionProvider_Impl for Node_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let current = self.read(|snapshot, _| {
            Ok(snapshot
                .nodes
                .iter()
                .find(|node| node.parent == self.id && node.current)
                .map(|node| node.id))
        })?;
        match current {
            Some(id) => selection(&[simple(&self.bridge, id)?.into()]),
            None => selection(&[]),
        }
    }

    fn CanSelectMultiple(&self) -> Result<BOOL> {
        self.read(|_, _| Ok(false.into()))
    }

    fn IsSelectionRequired(&self) -> Result<BOOL> {
        self.read(|_, node| Ok((node.kind == AccessKind::Group).into()))
    }
}

impl ISelectionItemProvider_Impl for Node_Impl {
    fn Select(&self) -> Result<()> {
        self.bridge.queue(AccessAction::Select(self.id))
    }

    fn AddToSelection(&self) -> Result<()> {
        self.reject()
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        self.reject()
    }

    fn IsSelected(&self) -> Result<BOOL> {
        self.read(|_, node| Ok(node.current.into()))
    }

    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        let parent = self.read(|_, node| Ok(node.parent))?;
        simple(&self.bridge, parent)
    }
}

pub(super) fn validate(snapshot: &AccessSnapshot, action: AccessAction) -> Result<()> {
    let node = snapshot.node(action.target()).ok_or_else(unavailable)?;
    if !node.enabled {
        return Err(disabled());
    }
    accessibility_intent(snapshot, action)
        .map(|_| ())
        .ok_or_else(invalid)
}
