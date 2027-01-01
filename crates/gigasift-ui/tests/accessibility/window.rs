use super::*;
use crate::model::fixture::{Fixture, open, until};
use gigasift_app::CheckState;
use windows::Win32::{
    Foundation::{HWND as WinHwnd, VARIANT_FALSE, VARIANT_TRUE},
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Ole::{SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetUBound},
        Variant::{VT_BOOL, VT_BSTR, VT_I4, VariantClear},
    },
    UI::Accessibility::*,
};
use windows_core::Interface;

#[allow(dead_code)]
#[path = "../../examples/uia_check.rs"]
mod checker;

fn with_window(test: impl FnOnce(Window, &State)) {
    static WINDOW: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _window = WINDOW
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _apartment = Apartment::enter().unwrap();
    let title = wide("Accessibility fixture");
    let mut window = Window::create(&title, wide("Gigasift.AccessibilityFixture")).unwrap();
    let state = make_state(
        &mut window,
        Box::<Fixture>::default(),
        Locale::En,
        Theme::current(Default::default()),
        0,
        ElevationState::Elevated,
    )
    .unwrap();
    let hwnd = window.hwnd;
    let bound = window;
    // SAFETY: The test owns the hidden window and drops it before the state.
    unsafe {
        bind_state(hwnd, &state).unwrap();
        assert_eq!(IsWindowVisible(hwnd), 0);
    }
    open(&mut state.controller.borrow_mut());
    state.controller.borrow_mut().model.active = true;
    update(hwnd, &state);
    assert!(state.access.borrow().is_none());
    dispatch(hwnd, WM_GETOBJECT, 0, UiaRootObjectId as isize);
    test(bound, &state);
}

#[test]
fn hidden_search_reports_the_state_of_the_painted_control() {
    with_window(|window, state| {
        let root = state.access.borrow().as_ref().unwrap().root.clone();
        let overrides: IRawElementProviderHwndOverride = root.cast().unwrap();
        // SAFETY: Both HWNDs and the override are live on this thread.
        unsafe {
            let edit = overrides
                .GetOverrideProviderForHwnd(WinHwnd(state.edit.hwnd))
                .unwrap();
            for (id, expected) in [
                (UIA_IsOffscreenPropertyId, VARIANT_FALSE),
                (UIA_IsKeyboardFocusablePropertyId, VARIANT_TRUE),
            ] {
                let value = edit.GetPropertyValue(id).unwrap();
                assert_eq!(value.Anonymous.Anonymous.vt, VT_BOOL);
                assert_eq!(value.Anonymous.Anonymous.Anonymous.boolVal, expected);
            }
        }
        drop(window);
    });
}

fn property_text(fragment: &IRawElementProviderFragment, id: UIA_PROPERTY_ID) -> String {
    let provider: IRawElementProviderSimple = fragment.cast().unwrap();
    // SAFETY: Name is a BSTR. Clear the owned variant after copying its value.
    unsafe {
        let mut value = provider.GetPropertyValue(id).unwrap();
        let data = &*value.Anonymous.Anonymous;
        assert_eq!(data.vt, VT_BSTR);
        let name = String::from_utf16_lossy(&data.Anonymous.bstrVal);
        VariantClear(&mut value).unwrap();
        name
    }
}

fn name(fragment: &IRawElementProviderFragment) -> String {
    property_text(fragment, UIA_NamePropertyId)
}

fn runtime(fragment: &IRawElementProviderFragment) -> Vec<i32> {
    // SAFETY: GetRuntimeId transfers a zero-based array of i32s to the caller.
    unsafe {
        let array = fragment.GetRuntimeId().unwrap();
        if array.is_null() {
            return Vec::new();
        }
        let values = (0..=SafeArrayGetUBound(array, 1).unwrap())
            .map(|index| {
                let mut value = 0i32;
                SafeArrayGetElement(array, &index, (&raw mut value).cast()).unwrap();
                value
            })
            .collect();
        SafeArrayDestroy(array).unwrap();
        values
    }
}

#[test]
fn providers_navigate_and_hit_test_a_hidden_window() {
    with_window(|window, state| {
        let hwnd = window.hwnd;
        let root = state.access.borrow().as_ref().unwrap().root.clone();
        let fragment: IRawElementProviderFragment = root.cast().unwrap();
        let fragment_root: IRawElementProviderFragmentRoot = root.cast().unwrap();
        let snapshot = snapshot_for(hwnd, state).unwrap();
        let search = snapshot
            .node(uia::AccessId::Control(Focus::Search))
            .unwrap();
        let first = &snapshot.nodes[1];
        let last = snapshot
            .nodes
            .iter()
            .rfind(|node| node.parent == uia::AccessId::Root)
            .unwrap();
        // SAFETY: The window and all fragments are live on their provider STA.
        unsafe {
            assert!(runtime(&fragment).is_empty());
            let a = fragment.Navigate(NavigateDirection_FirstChild).unwrap();
            let b = a.Navigate(NavigateDirection_NextSibling).unwrap();
            assert_eq!(name(&a), first.name);
            assert_eq!(name(&b), snapshot.nodes[2].name);
            assert_eq!(
                runtime(&a),
                runtime(&b.Navigate(NavigateDirection_PreviousSibling).unwrap())
            );
            assert_ne!(runtime(&a), runtime(&b));
            let parent: IRawElementProviderSimple = b
                .Navigate(NavigateDirection_Parent)
                .unwrap()
                .cast()
                .unwrap();
            assert_eq!(parent, root);
            assert_eq!(b.FragmentRoot().unwrap(), fragment_root);
            assert_eq!(fragment.FragmentRoot().unwrap(), fragment_root);
            assert_eq!(
                name(&fragment.Navigate(NavigateDirection_LastChild).unwrap()),
                last.name
            );
            assert!(a.Navigate(NavigateDirection_PreviousSibling).is_err());
            let center =
                |bounds: AccessBounds| (f64::from(bounds.left + 5), f64::from(bounds.top + 5));
            let (x, y) = center(first.bounds);
            assert_eq!(
                runtime(&fragment_root.ElementProviderFromPoint(x, y).unwrap()),
                runtime(&a)
            );
            assert!(
                fragment_root
                    .ElementProviderFromPoint(-1.0e6, -1.0e6)
                    .is_err()
            );

            let header = snapshot
                .node(uia::AccessId::Control(Focus::Header(
                    gigasift_app::SortColumn::Allocated,
                )))
                .unwrap();
            let (x, y) = center(header.bounds);
            let sorted = fragment_root.ElementProviderFromPoint(x, y).unwrap();
            assert_eq!(name(&sorted), header.name);
            assert_eq!(
                property_text(&sorted, UIA_ItemStatusPropertyId),
                "descending order"
            );

            let row = snapshot
                .nodes
                .iter()
                .find(|node| node.kind == uia::AccessKind::Row)
                .unwrap();
            let (x, y) = center(row.bounds);
            let item = fragment_root.ElementProviderFromPoint(x, y).unwrap();
            let simple: IRawElementProviderSimple = item.cast().unwrap();
            for (id, expected) in [
                (UIA_LevelPropertyId, row.level as i32),
                (UIA_PositionInSetPropertyId, row.position as i32),
                (UIA_SizeOfSetPropertyId, snapshot.total as i32),
            ] {
                let value = simple.GetPropertyValue(id).unwrap();
                assert_eq!(value.Anonymous.Anonymous.vt, VT_I4);
                assert_eq!(value.Anonymous.Anonymous.Anonymous.lVal, expected);
            }

            let (x, y) = center(search.bounds);
            let edit = fragment_root.ElementProviderFromPoint(x, y).unwrap();
            assert_eq!(name(&edit), search.name);
            assert_eq!(property_text(&edit, UIA_FrameworkIdPropertyId), "Gigasift");
            let simple: IRawElementProviderSimple = edit.cast().unwrap();
            let overrides: IRawElementProviderHwndOverride = root.cast().unwrap();
            let native = overrides
                .GetOverrideProviderForHwnd(WinHwnd(state.edit.hwnd))
                .unwrap();
            assert_eq!(name(&native.cast().unwrap()), search.name);

            drop(window);
            assert_eq!(
                simple.ProviderOptions().unwrap_err().code().0,
                UIA_E_ELEMENTNOTAVAILABLE as i32
            );
            assert_eq!(
                root.ProviderOptions().unwrap_err().code().0,
                UIA_E_ELEMENTNOTAVAILABLE as i32
            );
        }
    });
}

#[test]
fn providers_queue_scroll_and_expand_and_refuse_disabled_controls() {
    with_window(|window, state| {
        let hwnd = window.hwnd;
        let root: IRawElementProviderFragmentRoot =
            state.access.borrow().as_ref().unwrap().root.cast().unwrap();
        let locate = |node: &uia::AccessNode| {
            // SAFETY: The root and rectangle are from the live window on this STA.
            unsafe {
                root.ElementProviderFromPoint(
                    f64::from(node.bounds.left + 5),
                    f64::from(node.bounds.top + 5),
                )
                .unwrap()
            }
        };
        let snapshot = snapshot_for(hwnd, state).unwrap();
        let row = snapshot
            .nodes
            .iter()
            .find(|node| node.open == Some(false))
            .unwrap();
        let fragment = locate(row);
        let provider: IRawElementProviderSimple = fragment.cast().unwrap();
        // SAFETY: These COM calls are on the window thread while its providers are live.
        unsafe {
            let expand: IExpandCollapseProvider = provider
                .GetPatternProvider(UIA_ExpandCollapsePatternId)
                .unwrap()
                .cast()
                .unwrap();
            assert_eq!(
                expand.ExpandCollapseState().unwrap(),
                ExpandCollapseState_Collapsed
            );
            expand.Expand().unwrap();
            assert_eq!(
                state.access_actions.borrow_mut().pop_front(),
                Some(AccessAction::Open(row.id, true))
            );
            let parent: IRawElementProviderSimple = fragment
                .Navigate(NavigateDirection_Parent)
                .unwrap()
                .cast()
                .unwrap();
            let scroll: IScrollProvider = parent
                .GetPatternProvider(UIA_ScrollPatternId)
                .unwrap()
                .cast()
                .unwrap();
            let limit = snapshot.viewport.limit;
            for total in [300_001, 1] {
                {
                    let mut controller = state.controller.borrow_mut();
                    let page = controller.model.pages.shown.as_mut().unwrap();
                    page.total = total;
                }
                state.access_cache.take();
                let snapshot = snapshot_for(hwnd, state).unwrap();
                let end = total.saturating_sub(u64::from(limit));
                for (percent, rank) in [(0.0, 0), (50.0, end.div_ceil(2)), (100.0, end)] {
                    scroll
                        .SetScrollPercent(UIA_ScrollPatternNoScroll, percent)
                        .unwrap();
                    let action = state.access_actions.borrow_mut().pop_front().unwrap();
                    assert_eq!(
                        uia::accessibility_intent(&snapshot, action),
                        Some(InputIntent::ScrollTo(rank))
                    );
                }
            }
            let mut controller = state.controller.borrow_mut();
            controller.command(Command::Refresh);
            assert_eq!(controller.model.view.phase, gigasift_app::Phase::Refreshing);
        }
        update(hwnd, state);
        let snapshot = snapshot_for(hwnd, state).unwrap();
        let header = snapshot
            .nodes
            .iter()
            .find(|node| node.kind == uia::AccessKind::Header)
            .unwrap();
        let provider: IRawElementProviderSimple = locate(header).cast().unwrap();
        // SAFETY: This disabled header still belongs to the live window on this STA.
        unsafe {
            let invoke: IInvokeProvider = provider
                .GetPatternProvider(UIA_InvokePatternId)
                .unwrap()
                .cast()
                .unwrap();
            assert_eq!(
                invoke.Invoke().unwrap_err().code().0,
                UIA_E_ELEMENTNOTENABLED as i32
            );
            assert!(state.access_actions.borrow().is_empty());
        }
    });
}

#[test]
fn checkbox_pattern_distinguishes_current_checked_and_included() {
    with_window(|window, state| {
        use uia::AccessId::{CheckBox, Row};

        let hwnd = window.hwnd;
        let (parent, child) = {
            let mut controller = state.controller.borrow_mut();
            let row = controller.model.pages.row(0).unwrap().key;
            controller.command(Command::SetOpen { row, open: true });
            until(&mut controller, |model| model.pages.row(0).unwrap().open);
            (row, controller.model.pages.row(1).unwrap().key)
        };
        update(hwnd, state);
        let root: IRawElementProviderFragmentRoot =
            state.access.borrow().as_ref().unwrap().root.cast().unwrap();
        let snapshot = snapshot_for(hwnd, state).unwrap();
        let locate = |id| -> IRawElementProviderSimple {
            let bounds = snapshot
                .nodes
                .iter()
                .find(|node| node.id == id)
                .unwrap()
                .bounds;
            // SAFETY: The root and bounds are from the live window on this STA.
            unsafe {
                root.ElementProviderFromPoint(f64::from(bounds.left + 2), f64::from(bounds.top + 6))
                    .unwrap()
                    .cast()
                    .unwrap()
            }
        };
        let toggle = |id| -> IToggleProvider {
            // SAFETY: The checkbox belongs to the live window on this STA.
            unsafe {
                locate(id)
                    .GetPatternProvider(UIA_TogglePatternId)
                    .unwrap()
                    .cast()
                    .unwrap()
            }
        };
        let parent_check = toggle(CheckBox(parent));
        let child_check = toggle(CheckBox(child));
        let update_after = |ready: fn(&crate::model::Model) -> bool| {
            dispatch(hwnd, ACCESS_ACTION, 0, 0);
            until(&mut state.controller.borrow_mut(), ready);
            update(hwnd, state);
        };

        // SAFETY: The providers belong to this window and are called on its STA.
        unsafe {
            let child_row: ISelectionItemProvider = locate(Row(child))
                .GetPatternProvider(UIA_SelectionItemPatternId)
                .unwrap()
                .cast()
                .unwrap();
            child_row.Select().unwrap();
            dispatch(hwnd, ACCESS_ACTION, 0, 0);
            until(&mut state.controller.borrow_mut(), |model| {
                model.current == Some(child)
            });
            assert_eq!(state.controller.borrow().model.view.selection.count, 0);
            assert_eq!(parent_check.ToggleState().unwrap(), ToggleState_Off);

            child_check.Toggle().unwrap();
            update_after(|model| model.view.selection.count == 1);
            assert_eq!(
                parent_check.ToggleState().unwrap(),
                ToggleState_Indeterminate
            );
            assert_eq!(child_check.ToggleState().unwrap(), ToggleState_On);

            parent_check.Toggle().unwrap();
            update_after(|model| model.pages.row(0).unwrap().check == CheckState::Checked);
            assert_eq!(state.controller.borrow().model.view.selection.count, 1);
            assert_eq!(state.controller.borrow().model.current, Some(child));
            assert_eq!(parent_check.ToggleState().unwrap(), ToggleState_On);
            assert_eq!(child_check.ToggleState().unwrap(), ToggleState_On);
            assert_eq!(
                child_check.Toggle().unwrap_err().code().0,
                UIA_E_ELEMENTNOTENABLED as i32
            );
            assert!(state.access_actions.borrow().is_empty());

            open(&mut state.controller.borrow_mut());
            update(hwnd, state);
            assert_eq!(
                parent_check.Toggle().unwrap_err().code().0,
                UIA_E_ELEMENTNOTAVAILABLE as i32
            );
            assert!(state.access_actions.borrow().is_empty());
        }
    });
}

#[test]
fn focus_is_current_before_the_posted_edit_message() {
    with_window(|window, state| {
        let hwnd = window.hwnd;
        let root: IRawElementProviderFragmentRoot =
            state.access.borrow().as_ref().unwrap().root.cast().unwrap();
        state.controller.borrow_mut().model.focus = Focus::List;
        // SAFETY: Both HWNDs belong to this thread. SetFocus sends native focus messages
        // synchronously and this test leaves the posted EDIT_FOCUS messages pending.
        unsafe {
            SetFocus(hwnd);
            assert_eq!(GetFocus(), hwnd);
            let before = root.GetFocus().unwrap();
            assert!(!runtime(&before).is_empty());
            SetFocus(state.edit.hwnd);
            assert_eq!(GetFocus(), state.edit.hwnd);
            assert!(root.GetFocus().is_err());
            SetFocus(hwnd);
            assert_eq!(GetFocus(), hwnd);
            assert_eq!(name(&root.GetFocus().unwrap()), "Search");
        }
    });
}

#[test]
fn client_reads_the_provider_tree_of_a_hidden_window() {
    with_window(|window, _| {
        let hwnd = window.hwnd as usize;
        let (send, receive) = mpsc::channel();
        let client = thread::spawn(move || {
            // SAFETY: The client thread owns its MTA. Only the HWND value crosses threads.
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
                let result = (|| -> windows_core::Result<(Vec<String>, bool)> {
                    let uia: IUIAutomation =
                        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
                    let hwnd = hwnd as HWND;
                    let mut bounds = RECT::default();
                    assert_ne!(GetWindowRect(hwnd, &mut bounds), 0);
                    let root = uia.ElementFromHandle(WinHwnd(hwnd))?;
                    let children =
                        root.FindAll(TreeScope_Descendants, &uia.ControlViewCondition()?)?;
                    let labels = (0..children.Length()?)
                        .map(|i| {
                            let node = children.GetElement(i)?;
                            let framework = String::from_utf16_lossy(&node.CurrentFrameworkId()?);
                            let name = String::from_utf16_lossy(&node.CurrentName()?);
                            Ok(format!("{framework}/{name}"))
                        })
                        .collect::<windows_core::Result<Vec<_>>>()?;
                    Ok((labels, checker::check_window(&uia, hwnd, bounds, true)?))
                })();
                CoUninitialize();
                send.send(result).unwrap();
            }
        });
        let limit = Instant::now() + std::time::Duration::from_secs(30);
        let (values, valid) = loop {
            let mut message = MSG::default();
            // SAFETY: This services sent messages on the HWND's owning STA with a writable MSG.
            unsafe {
                if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&message);
                }
            }
            if let Ok(result) = receive.try_recv() {
                break result.unwrap();
            }
            assert!(Instant::now() < limit, "UI Automation client timed out");
            thread::sleep(std::time::Duration::from_millis(1));
        };
        client.join().unwrap();
        assert!(valid, "the native caption must not affect the checker");
        assert_eq!(
            values
                .iter()
                .filter(|label| *label == "Gigasift/Search")
                .count(),
            1,
            "{values:?}"
        );
    });
}
