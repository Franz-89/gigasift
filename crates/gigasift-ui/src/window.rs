use crate::{
    background::{ShellRequest, ShellService, ShellTask, WORK_READY, Wake},
    chrome::{self, Hit, Layout, Pointer},
    gfx::{Graphics, PixelRect, Text, ui_font_family},
    grid::Scroll,
    input::{Focus, InputIntent, Key, key_intent, row_command, tab_focus},
    menus,
    metrics::{self as m, Dpi, Point, Rect},
    model::{Controller, MenuRow, Model, RefreshTrigger, picker_result},
    review::{ReviewControl, review_intent},
    settings::{SettingsControl, settings_intent},
    side::{SideAction, Tab},
    theme::Theme,
    tooltip::{self, Tooltip},
    uia::{self, AccessAction, AccessBounds, AccessSnapshot},
};
use gigasift_app::{
    Command, RowMove, ToIgnore,
    host::{Host, ScanTarget},
    map::MapCommand,
    removal::RemovalMode,
    settings,
    shrink::ToShrink,
    start_worker,
    text::{Locale, TextKey, text},
};
use gigasift_win::{
    app_host::WinHost,
    elevation::{
        Instance, RestartArgs, RestartResult, activation_message, restart_elevated, restarted_from,
        start_instance,
    },
    running::announce,
    shell::choose_folder,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{null, null_mut},
    rc::Rc,
    sync::{Arc, mpsc},
    thread,
    time::Instant,
};
use windows::Win32::Foundation::HWND as GraphicsWindow;
use windows_sys::{
    Win32::{
        Foundation::{
            GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SetLastError, WPARAM,
        },
        Globalization::GetUserDefaultUILanguage,
        Graphics::Gdi::{
            BeginPaint, ClientToScreen, CreateFontW, DC_BRUSH, DeleteObject, EndPaint, FillRect,
            GetStockObject, HDC, HFONT, HMONITOR, InvalidateRect, MONITOR_DEFAULTTONEAREST,
            MonitorFromWindow, PAINTSTRUCT, ScreenToClient, SetBkColor, SetDCBrushColor,
            SetTextColor, UpdateWindow,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            Controls::{EM_LIMITTEXT, EM_SETMARGINS, WM_MOUSELEAVE},
            HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi},
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
    core::PCWSTR,
    w,
};

#[cfg(test)]
#[path = "../tests/accessibility/window.rs"]
mod access_tests;

const SEARCH_TIMER: usize = 1;
const WORK_TIMER: usize = 2;
const TOOLTIP_TIMER: usize = 3;
const EDIT_FOCUS: u32 = WM_APP + 2;
const ACCESS_ACTION: u32 = WM_APP + 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ElevationState {
    #[default]
    Elevated,
    FirstStart,
    Ready,
    Pending,
    Closing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElevationInput {
    /// The window is there, and the user lets it ask for the rights by itself, or does not.
    Shown {
        ask: bool,
    },
    Retry,
    Finished(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElevationAction {
    None,
    Launch,
    Close,
}

pub struct ElevationIntent {
    pub state: ElevationState,
    pub action: ElevationAction,
}

pub fn elevation_intent(state: ElevationState, input: ElevationInput) -> ElevationIntent {
    use ElevationInput::*;
    use ElevationState::*;

    let (state, action) = match (state, input) {
        (FirstStart, Shown { ask: true }) | (Ready, Retry) => (Pending, ElevationAction::Launch),
        (FirstStart, Shown { ask: false }) | (Pending, Finished(false)) => {
            (Ready, ElevationAction::None)
        }
        (Pending, Finished(true)) => (Closing, ElevationAction::Close),
        _ => (state, ElevationAction::None),
    };
    ElevationIntent { state, action }
}

fn initial_elevation(elevated: bool, restarted: bool) -> ElevationState {
    if elevated {
        ElevationState::Elevated
    } else if restarted {
        ElevationState::Ready
    } else {
        ElevationState::FirstStart
    }
}

struct Apartment;

impl Apartment {
    fn enter() -> io::Result<Self> {
        // SAFETY: The reserved pointer is null and this call initializes the current thread.
        let status = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        windows_core::HRESULT(status)
            .ok()
            .map_err(io::Error::other)?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This balances a successful CoInitializeEx on the same thread.
        unsafe { CoUninitialize() };
    }
}

struct Window {
    instance: HINSTANCE,
    hwnd: HWND,
    class: Vec<u16>,
    wake: Option<Arc<Wake>>,
}

impl Window {
    fn create(title: &[u16], name: Vec<u16>) -> io::Result<Self> {
        // SAFETY: The names are terminated wide strings and the class is initialized.
        unsafe {
            let instance = GetModuleHandleW(null());
            if instance.is_null() {
                return Err(io::Error::last_os_error());
            }
            let cursor = LoadCursorW(null_mut(), IDC_ARROW);
            if cursor.is_null() {
                return Err(io::Error::last_os_error());
            }
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                hCursor: cursor,
                hIcon: icon(instance, SM_CXICON),
                hIconSm: icon(instance, SM_CXSMICON),
                lpszClassName: name.as_ptr(),
                ..Default::default()
            };
            if RegisterClassExW(&class) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut window = Self {
                instance,
                hwnd: null_mut(),
                class: name,
                wake: None,
            };
            let dpi = Dpi::new(GetDpiForSystem());
            window.hwnd = CreateWindowExW(
                0,
                window.class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                dpi.pixels(m::DEFAULT_WIDTH),
                dpi.pixels(m::DEFAULT_HEIGHT),
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if window.hwnd.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(window)
        }
    }
}

/// The icon of the program, as large as Windows wants it there. It is null where the program has
/// none, as in the tests, and then Windows shows its own.
fn icon(instance: HINSTANCE, metric: SYSTEM_METRICS_INDEX) -> HICON {
    // SAFETY: The name is the number of a resource, and the icon is kept until the program ends.
    unsafe {
        let side = GetSystemMetricsForDpi(metric, GetDpiForSystem());
        let name = std::ptr::without_provenance(1);
        LoadImageW(instance, name, IMAGE_ICON, side, side, LR_DEFAULTCOLOR)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Some(wake) = &self.wake {
            wake.detach();
        }
        // SAFETY: The bound state outlives destruction on this thread.
        unsafe {
            if !self.hwnd.is_null() && IsWindow(self.hwnd) != 0 {
                DestroyWindow(self.hwnd);
            }
            UnregisterClassW(self.class.as_ptr(), self.instance);
        }
    }
}

struct State {
    theme: Cell<Theme>,
    frame: Cell<Option<Frame>>,
    painting: Cell<bool>,
    paint_failed: Cell<bool>,
    display_generation: Cell<u64>,
    monitor: Cell<HMONITOR>,
    controller: RefCell<Controller>,
    shell: ShellService,
    restart_send: mpsc::Sender<bool>,
    restart_recv: mpsc::Receiver<bool>,
    activation: u32,
    alive: Cell<bool>,
    modal: Cell<bool>,
    tooltip: RefCell<Tooltip>,
    layout: RefCell<Option<Layout>>,
    measure: RefCell<Text>,
    pointer: Cell<Pointer>,
    tracking_mouse: Cell<bool>,
    wake: Arc<Wake>,
    revision: Cell<u64>,
    edit: SearchEdit,
    search_timer_due: Cell<Option<Instant>>,
    wheel_lines: Cell<u32>,
    access: RefCell<Option<Rc<uia::Connection>>>,
    access_cache: RefCell<Option<(AccessKey, Arc<AccessSnapshot>)>>,
    access_events: RefCell<uia::Events>,
    access_actions: RefCell<VecDeque<AccessAction>>,
    access_row_focus: Cell<Option<gigasift_app::RowKey>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct AccessKey {
    revision: u64,
    focus: HWND,
    minimized: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FrameKey {
    size: (u32, u32),
    dpi: Dpi,
    monitor: HMONITOR,
    display_generation: u64,
    theme: Theme,
    revision: u64,
}

struct Frame {
    key: FrameKey,
    graphics: Graphics,
}

pub fn run() -> io::Result<()> {
    // SAFETY: This reads the user's UI language and needs no buffer.
    let lang = unsafe { GetUserDefaultUILanguage() };
    let locale = if lang & 0x03ff == 0x10 {
        Locale::It
    } else {
        Locale::En
    };
    let startup_error =
        |error: io::Error| io::Error::new(error.kind(), text(locale, TextKey::StartupFailed));
    let restarted = restarted_from(std::env::args_os().skip(1));
    let Some(instance) = start_instance(restarted).map_err(startup_error)? else {
        return Ok(());
    };
    let _running = announce();
    let host = WinHost::new();
    let elevation = initial_elevation(host.is_elevated(), restarted.is_some());
    run_window_inner(Box::new(host), locale, Some(&instance), elevation).map_err(startup_error)
}

/// Run with a supplied host, which a restarted executable cannot reconstruct.
pub fn run_window(host: Box<dyn Host>, locale: Locale) -> io::Result<()> {
    run_window_inner(host, locale, None, ElevationState::Elevated)
}

fn run_window_inner(
    host: Box<dyn Host>,
    locale: Locale,
    instance: Option<&Instance>,
    elevation: ElevationState,
) -> io::Result<()> {
    let _apartment = Apartment::enter()?;
    let theme = Theme::current(settings::Theme::System);
    let class = instance.map_or_else(
        || wide("Gigasift.HostWindow"),
        |owner| owner.window_class().to_vec(),
    );
    let activation = instance.map_or(0, |_| activation_message());
    let mut window = Window::create(&wide(&text(locale, TextKey::AppName)), class)?;
    let hwnd = window.hwnd;
    if activation != 0 {
        // SAFETY: The live window accepts only the registered, payload-free activation message.
        unsafe { ChangeWindowMessageFilterEx(hwnd, activation, MSGFLT_ALLOW, null_mut()) };
    }
    let state = make_state(&mut window, host, locale, theme, activation, elevation)?;
    // Drop the window before the state, including on early return.
    let _window = window;
    // SAFETY: The state outlives the binding. All callbacks run on this thread.
    unsafe { bind_state(hwnd, &state)? };
    // SAFETY: The HWND is live and the flag selects its nearest monitor.
    state
        .monitor
        .set(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) });
    theme.apply_window(hwnd);
    refresh_theme(hwnd, &state);
    update(hwnd, &state);
    // SAFETY: The HWND is live and no state is borrowed across these callbacks.
    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
        UpdateWindow(hwnd);
    }
    let ask = (state.controller.borrow().model.view.settings).ask_for_rights;
    apply_elevation(hwnd, &state, ElevationInput::Shown { ask });
    message_loop(hwnd, &state)
}

fn make_state(
    window: &mut Window,
    host: Box<dyn Host>,
    locale: Locale,
    theme: Theme,
    activation: u32,
    elevation: ElevationState,
) -> io::Result<State> {
    let hwnd = window.hwnd;
    let measure = Text::new().map_err(io::Error::other)?;
    let edit = SearchEdit::new(hwnd, window.instance, measure.variable_font())?;
    let wake = Arc::new(Wake::new(hwnd));
    window.wake = Some(Arc::clone(&wake));
    let worker_wake = Arc::clone(&wake);
    let app = start_worker(host, locale, Box::new(move || worker_wake.post()))?;
    let mut controller = Controller::new(app, locale);
    controller.model.elevation = elevation;
    let (restart_send, restart_recv) = mpsc::channel();
    Ok(State {
        theme: Cell::new(theme),
        frame: Cell::new(None),
        painting: Cell::new(false),
        paint_failed: Cell::new(false),
        display_generation: Cell::new(0),
        monitor: Cell::new(null_mut()),
        controller: RefCell::new(controller),
        shell: ShellService::start(Arc::clone(&wake))?,
        restart_send,
        restart_recv,
        activation,
        alive: Cell::new(true),
        modal: Cell::new(false),
        tooltip: RefCell::new(Tooltip::default()),
        layout: RefCell::new(None),
        measure: RefCell::new(measure),
        pointer: Cell::new(Pointer::default()),
        tracking_mouse: Cell::new(false),
        wake,
        revision: Cell::new(0),
        edit,
        search_timer_due: Cell::new(None),
        wheel_lines: Cell::new(wheel_lines()),
        access: RefCell::default(),
        access_cache: RefCell::default(),
        access_events: RefCell::default(),
        access_actions: RefCell::default(),
        access_row_focus: Cell::new(None),
    })
}

unsafe fn bind_state(hwnd: HWND, state: &State) -> io::Result<()> {
    // SAFETY: The caller keeps state at this address until the HWND is destroyed.
    unsafe {
        SetLastError(0);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (state as *const State) as isize);
        let error = GetLastError();
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
    }
    Ok(())
}

fn message_loop(hwnd: HWND, state: &State) -> io::Result<()> {
    let mut message = MSG::default();
    while state.alive.get() {
        // SAFETY: The buffer is writable. A null HWND reads the thread's queue.
        match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
            -1 => return Err(io::Error::last_os_error()),
            0 if message.wParam == 0 => return Ok(()),
            0 => return Err(io::Error::other("The Gigasift window failed.")),
            _ => {}
        }
        if message.hwnd == hwnd || message.hwnd == state.edit.hwnd {
            match message.message {
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    if handle_key(hwnd, state, message.wParam, message.lParam) {
                        continue;
                    }
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
                | WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK | WM_MBUTTONDBLCLK | WM_XBUTTONDBLCLK
                | WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN | WM_NCXBUTTONDOWN => {
                    pointer_focus(hwnd, state);
                }
                _ => {}
            }
        }
        // SAFETY: The message came from GetMessageW and stays live through dispatch.
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| dispatch(hwnd, message, wparam, lparam))) {
        Ok(result) => result,
        Err(panic) => {
            std::mem::forget(panic);
            // SAFETY: The callback is on the owning message-loop thread.
            unsafe { PostQuitMessage(1) };
            0
        }
    }
}

fn dispatch(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: The value is null or points to the state installed by run on this thread.
    let state = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() };
    match message {
        id if let Some(state) = state
            && id != 0
            && id == state.activation
            && wparam == 0
            && lparam == 0 =>
        {
            // SAFETY: This thread owns the live window and holds no model borrow.
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
            }
            return 0;
        }
        WM_GETOBJECT
            if let Some(state) = state
                && state.alive.get()
                && lparam as i32 == windows::Win32::UI::Accessibility::UiaRootObjectId =>
        {
            let connection = state
                .access
                .borrow_mut()
                .get_or_insert_with(|| Rc::new(uia::Connection::new(hwnd, state.edit.hwnd)))
                .clone();
            if let Some(snapshot) = snapshot_for(hwnd, state) {
                state
                    .access_events
                    .borrow_mut()
                    .start(snapshot, Instant::now());
            }
            return connection.object(wparam, lparam);
        }
        ACCESS_ACTION if let Some(state) = state => {
            let action = state.access_actions.borrow_mut().pop_front();
            if let Some(action) = action
                && !state.modal.get()
                && let Some(snapshot) = snapshot_for(hwnd, state)
                && let Some(intent) = uia::accessibility_intent(&snapshot, action)
            {
                if matches!(action, AccessAction::Focus(_)) {
                    state.controller.borrow_mut().model.keyboard_focus = true;
                }
                apply_intent(hwnd, state, intent, None);
            }
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            paint(hwnd, state);
            return 0;
        }
        WM_SIZE if let Some(state) = state => {
            if wparam == SIZE_MINIMIZED as usize {
                hover_help(hwnd, state, None);
                sync_access(hwnd, state);
            } else {
                update(hwnd, state);
            }
        }
        WM_ACTIVATE => {
            if let Some(state) = state {
                let active = wparam as u16 != WA_INACTIVE as u16;
                state.controller.borrow_mut().model.active = active;
                if !active {
                    hover_help(hwnd, state, None);
                }
                redraw(hwnd, state);
            }
        }
        WM_MOVE => {
            if let Some(state) = state {
                // SAFETY: The HWND is live and the flag selects its nearest monitor.
                let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                if state.monitor.replace(monitor) != monitor {
                    invalidate(hwnd);
                }
                sync_access(hwnd, state);
            }
        }
        WM_DISPLAYCHANGE => {
            if let Some(state) = state {
                state
                    .display_generation
                    .set(state.display_generation.get().wrapping_add(1));
            }
            invalidate(hwnd);
        }
        WM_GETMINMAXINFO => {
            let dpi = window_dpi(hwnd);
            // SAFETY: This message supplies a writable MINMAXINFO.
            unsafe {
                let info = &mut *(lparam as *mut MINMAXINFO);
                info.ptMinTrackSize.x = dpi.pixels(m::MIN_WIDTH);
                info.ptMinTrackSize.y = dpi.pixels(m::MIN_HEIGHT);
            }
            return 0;
        }
        WM_DPICHANGED => {
            // SAFETY: This message supplies a readable suggested rectangle.
            let rect = unsafe { (lparam as *const RECT).read() };
            // SAFETY: The HWND is live and the rectangle was copied before reentry.
            unsafe {
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Some(state) = state {
                update(hwnd, state);
            }
            return 0;
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
            if let Some(state) = state {
                state.wheel_lines.set(wheel_lines());
                refresh_theme(hwnd, state);
            }
        }
        WORK_READY if let Some(state) = state => {
            drain_worker(hwnd, state);
            return 0;
        }
        WM_ACTIVATEAPP
            if wparam != 0
                && let Some(state) = state =>
        {
            let refresh = state
                .controller
                .borrow_mut()
                .activated(state.modal.get(), Instant::now());
            if refresh {
                update(hwnd, state);
            }
        }
        WM_COMMAND
            if let Some(state) = state
                && lparam as HWND == state.edit.hwnd =>
        {
            match (wparam >> 16) as u32 & 0xffff {
                EN_CHANGE => {
                    let text = state.edit.text();
                    let filtered = state.controller.borrow_mut().edit(text, Instant::now());
                    if filtered {
                        update(hwnd, state);
                    }
                    arm_search(hwnd, state);
                }
                EN_SETFOCUS | EN_KILLFOCUS => {
                    let focused = (wparam >> 16) as u32 & 0xffff == EN_SETFOCUS;
                    state.edit.focused.set(focused);
                    if focused {
                        state.controller.borrow_mut().model.focus = Focus::Search;
                        state.access_cache.take();
                    }
                    // SAFETY: Reconcile visibility after the native focus change returns.
                    unsafe { PostMessageW(hwnd, EDIT_FOCUS, 0, 0) };
                }
                _ => {}
            }
            return 0;
        }
        EDIT_FOCUS if let Some(state) = state => {
            let search = state.controller.borrow().model.focus == Focus::Search;
            position_edit(hwnd, state, search && can_focus_edit(hwnd, state));
            redraw(hwnd, state);
            return 0;
        }
        WM_SETFOCUS | WM_KILLFOCUS if state.is_some() => {
            // SAFETY: Reconcile the edit after the parent has received focus.
            unsafe { PostMessageW(hwnd, EDIT_FOCUS, 0, 0) };
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC
            if let Some(state) = state
                && lparam as HWND == state.edit.hwnd =>
        {
            let theme = state.theme.get();
            let dc = wparam as HDC;
            // SAFETY: This message supplies a live edit DC. The brush is system-owned.
            return unsafe {
                SetTextColor(dc, theme.text.colorref());
                SetBkColor(dc, theme.surface.colorref());
                SetDCBrushColor(dc, theme.surface.colorref());
                GetStockObject(DC_BRUSH) as LRESULT
            };
        }
        WM_TIMER
            if wparam == SEARCH_TIMER
                && let Some(state) = state =>
        {
            state.search_timer_due.set(None);
            // SAFETY: This timer belongs to the callback's HWND.
            unsafe { KillTimer(hwnd, SEARCH_TIMER) };
            state.controller.borrow_mut().search_tick(Instant::now());
            arm_search(hwnd, state);
            update(hwnd, state);
            return 0;
        }
        WM_TIMER
            if wparam == WORK_TIMER
                && let Some(state) = state =>
        {
            // SAFETY: This timer belongs to the callback's HWND.
            unsafe { KillTimer(hwnd, WORK_TIMER) };
            drain_worker(hwnd, state);
            return 0;
        }
        WM_TIMER
            if wparam == TOOLTIP_TIMER
                && let Some(state) = state =>
        {
            if state.tooltip.borrow_mut().fire() {
                // SAFETY: This timer belongs to the callback's HWND.
                unsafe { KillTimer(hwnd, TOOLTIP_TIMER) };
                redraw(hwnd, state);
            }
            return 0;
        }
        WM_CONTEXTMENU if let Some(state) = state => {
            if lparam == -1 {
                let intent =
                    keyboard_menu(wparam as HWND == hwnd, &state.controller.borrow().model);
                if let Some(intent) = intent {
                    apply_intent(hwnd, state, intent, None);
                }
            } else if wparam as HWND == hwnd {
                let mut screen = POINT {
                    x: lparam as i16 as i32,
                    y: (lparam >> 16) as i16 as i32,
                };
                let original = screen;
                // SAFETY: The window is live and the point is writable.
                if unsafe { ScreenToClient(hwnd, &mut screen) } != 0 {
                    let dpi = window_dpi(hwnd);
                    let point = Point {
                        x: dpi.dips(screen.x),
                        y: dpi.dips(screen.y),
                    };
                    let row = {
                        let layout = state.layout.borrow();
                        let controller = state.controller.borrow();
                        let model = &controller.model;
                        layout.as_ref().and_then(|layout| match &layout.map {
                            Some(map) => map.key_at(model, point),
                            None => {
                                let slot = layout.grid.slot_at(point)?;
                                Some(model.pages.row(slot)?.key)
                            }
                        })
                    };
                    if let Some(row) = row {
                        apply_intent(hwnd, state, InputIntent::RowMenu(Some(row)), Some(original));
                    }
                }
            }
            return 0;
        }
        WM_LBUTTONDBLCLK if let Some(state) = state => {
            double_click(hwnd, state, mouse_point(hwnd, lparam));
            return 0;
        }
        WM_LBUTTONDOWN if let Some(state) = state => {
            click(hwnd, state, mouse_point(hwnd, lparam));
            return 0;
        }
        WM_MOUSEMOVE if let Some(state) = state => {
            let point = mouse_point(hwnd, lparam);
            pointer_moved(hwnd, state, point);
            drag(hwnd, state, point);
        }
        WM_MOUSELEAVE if let Some(state) = state => {
            state.tracking_mouse.set(false);
            hover(hwnd, state, None);
            return 0;
        }
        WM_LBUTTONUP if let Some(state) = state => {
            release(hwnd, state, mouse_point(hwnd, lparam));
            return 0;
        }
        WM_CAPTURECHANGED if let Some(state) = state => {
            if take_pressed(state).is_some() {
                redraw(hwnd, state);
            }
            stop_drag(hwnd, state);
        }
        WM_MOUSEWHEEL if let Some(state) = state => {
            hover_help(hwnd, state, None);
            wheel(hwnd, state, (wparam >> 16) as i16 as i32);
            return 0;
        }
        WM_CLOSE if let Some(state) = state => {
            if state.controller.borrow_mut().close_when_stopped() {
                update(hwnd, state);
                return 0;
            }
        }
        WM_DESTROY if let Some(state) = state => {
            state.alive.set(false);
            state.shell.session(0);
            // SAFETY: The main window is closing on its own message-loop thread.
            unsafe { PostQuitMessage(0) };
            return 0;
        }
        WM_NCDESTROY => {
            // SAFETY: This is the last message of the live HWND. Clear the binding before reentry.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            if let Some(state) = state {
                state.wake.detach();
                let connection = state.access.borrow().clone();
                if let Some(connection) = connection {
                    connection.detach();
                }
                drop(state.frame.take());
            }
        }
        _ => {}
    }
    // SAFETY: These are the original arguments for this Windows message.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// Follows the system and the settings.
fn refresh_theme(hwnd: HWND, state: &State) {
    let theme = Theme::current(state.controller.borrow().model.view.settings.theme);
    if state.theme.replace(theme) != theme {
        theme.apply_window(hwnd);
        invalidate(hwnd);
        // SAFETY: The child belongs to this window and may be invalidated.
        unsafe { InvalidateRect(state.edit.hwnd, null(), 1) };
    }
}

fn invalidate(hwnd: HWND) {
    // SAFETY: The HWND is the callback's window. Null invalidates its client area.
    unsafe { InvalidateRect(hwnd, null(), 0) };
}

fn window_dpi(hwnd: HWND) -> Dpi {
    // SAFETY: The HWND is the window that received the message.
    Dpi::new(unsafe { GetDpiForWindow(hwnd) })
}

struct Paint {
    hwnd: HWND,
    info: PAINTSTRUCT,
}

impl Drop for Paint {
    fn drop(&mut self) {
        // SAFETY: This returns the PAINTSTRUCT filled by BeginPaint on this thread.
        unsafe { EndPaint(self.hwnd, &self.info) };
    }
}

struct PaintFlag<'a>(&'a Cell<bool>);

impl Drop for PaintFlag<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

fn paint(hwnd: HWND, state: Option<&State>) {
    let outer = state.filter(|state| !state.painting.replace(true));
    let _flag = outer.map(|state| PaintFlag(&state.painting));
    let mut info = PAINTSTRUCT::default();
    // SAFETY: WM_PAINT supplies a live HWND. The initialized buffer is writable.
    let dc = unsafe { BeginPaint(hwnd, &mut info) };
    let paint = Paint { hwnd, info };
    let RECT {
        left,
        top,
        right,
        bottom,
    } = paint.info.rcPaint;
    let damage = PixelRect {
        left,
        top,
        right,
        bottom,
    };
    if dc.is_null() || damage.is_empty() {
        return;
    }
    if let Some(state) = outer
        && let Some(frame) = render(hwnd, dc, damage, state)
    {
        // SAFETY: The HWND binding may have been cleared by a nested teardown.
        let attached =
            unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } == (&raw const *state) as isize;
        if attached {
            state.frame.set(Some(frame));
            if state.paint_failed.replace(false) {
                drop(paint);
                invalidate(hwnd);
            }
        }
        return;
    }

    let theme = state.map_or_else(
        || Theme::current(settings::Theme::System),
        |state| state.theme.get(),
    );
    // SAFETY: The paint DC is live, the stock brush is system-owned, and the rect is readable.
    unsafe {
        SetDCBrushColor(dc, theme.background.colorref());
        FillRect(dc, &paint.info.rcPaint, GetStockObject(DC_BRUSH));
    }
    // Queue one retry. A later successful paint also clears any visible fallback.
    if let Some(state) = outer
        && !state.paint_failed.replace(true)
    {
        drop(paint);
        invalidate(hwnd);
    }
}

fn render(hwnd: HWND, dc: HDC, damage: PixelRect, state: &State) -> Option<Frame> {
    let key = FrameKey {
        size: client_size(hwnd)?,
        dpi: window_dpi(hwnd),
        // SAFETY: The HWND is live and the flag selects its nearest monitor.
        monitor: unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) },
        display_generation: state.display_generation.get(),
        theme: state.theme.get(),
        revision: state.revision.get(),
    };
    let layout = state.layout.borrow().clone()?;
    let compose = |graphics: &mut Graphics| -> windows_core::Result<()> {
        let model = state.controller.borrow().model.clone();
        chrome::paint(
            graphics,
            &layout,
            &model,
            key.theme,
            state.edit.shown.get(),
            state.pointer.get(),
        )?;
        let help = state.tooltip.borrow().visible();
        if let Some(help) = help {
            let bounds = Rect::new(
                m::TOP_PAD,
                m::TOP,
                key.dpi.dips(key.size.0 as i32) - m::TOP_PAD,
                key.dpi.dips(key.size.1 as i32) - 4.0,
            );
            tooltip::paint(graphics, &help, bounds, key.theme)?;
        }
        Ok(())
    };
    // Own the frame locally while drawing so callbacks never see a borrowed frame.
    if let Some(mut old) = state.frame.take()
        && old.key.monitor == key.monitor
        && old.key.display_generation == key.display_generation
    {
        let result = (|| {
            if old.key != key {
                old.graphics.resize(key.size, key.dpi)?;
                compose(&mut old.graphics)?;
            }
            old.graphics.present(dc, damage)
        })();
        if result.is_ok() {
            old.key = key;
            return Some(old);
        }
    }
    // Try one fresh surface. A failure falls back for this paint and does not invalidate.
    let mut graphics = Graphics::new(GraphicsWindow(hwnd), key.size, key.dpi).ok()?;
    compose(&mut graphics).ok()?;
    graphics.present(dc, damage).ok()?;
    Some(Frame { key, graphics })
}

fn client_size(hwnd: HWND) -> Option<(u32, u32)> {
    let mut rect = RECT::default();
    // SAFETY: The HWND is live and the output rectangle is writable.
    let read = unsafe { GetClientRect(hwnd, &mut rect) };
    (read != 0 && rect.right > 0 && rect.bottom > 0)
        .then_some((rect.right as u32, rect.bottom as u32))
}

fn redraw(hwnd: HWND, state: &State) {
    state.revision.set(state.revision.get().wrapping_add(1));
    invalidate(hwnd);
    sync_access(hwnd, state);
}

fn snapshot_for(hwnd: HWND, state: &State) -> Option<Arc<AccessSnapshot>> {
    if !state.alive.get() {
        return None;
    }
    // SAFETY: These queries read the focus on this thread and the state of its live window.
    let key = unsafe {
        AccessKey {
            revision: state.revision.get(),
            focus: GetFocus(),
            minimized: IsIconic(hwnd) != 0,
        }
    };
    if let Some((cached, snapshot)) = state.access_cache.borrow().as_ref()
        && *cached == key
    {
        return Some(Arc::clone(snapshot));
    }
    let mut origin = POINT::default();
    let mut window = RECT::default();
    // SAFETY: The HWND is live on this thread and the output buffers are writable.
    unsafe {
        if ClientToScreen(hwnd, &mut origin) == 0 || GetWindowRect(hwnd, &mut window) == 0 {
            return None;
        }
    }
    let dpi = window_dpi(hwnd);
    let bounds = if key.minimized {
        AccessBounds::default()
    } else {
        AccessBounds {
            left: window.left,
            top: window.top,
            right: window.right,
            bottom: window.bottom,
        }
    };
    let snapshot = {
        let layout = state.layout.try_borrow().ok()?;
        let layout = layout.as_ref().filter(|layout| layout.dpi == dpi)?;
        let controller = state.controller.try_borrow().ok()?;
        let model = &controller.model;
        let native = key.focus == state.edit.hwnd;
        let focused = model.active && !key.minimized && (key.focus == hwnd || native);
        let mut layout =
            layout.accessibility(model, dpi, (origin.x, origin.y), bounds, focused, native);
        if native && focused {
            layout.focus = Some(Focus::Search);
        }
        let view = gigasift_app::ViewState {
            session: model.view.session,
            phase: if model.choose {
                gigasift_app::Phase::Choose
            } else {
                model.view.phase
            },
            page: model
                .uncovered()
                .then(|| model.pages.shown.clone())
                .flatten(),
            current: model.current,
            selection: model.view.selection,
            progress: model.view.progress.filter(|_| !model.choose),
            scan: model.view.scan.filter(|_| !model.choose),
            search: model
                .view
                .search
                .filter(|_| model.uncovered() && model.search_active && !model.waiting_query),
            ..Default::default()
        };
        Arc::new(uia::accessibility_snapshot(view, layout))
    };
    state
        .access_cache
        .replace(Some((key, Arc::clone(&snapshot))));
    Some(snapshot)
}

fn sync_access(hwnd: HWND, state: &State) {
    let connection = state.access.borrow().clone();
    if let Some(connection) = connection {
        state.access_cache.take();
        let next = uia::listening()
            .then(|| snapshot_for(hwnd, state))
            .flatten();
        let changes = state
            .access_events
            .borrow_mut()
            .observe(next, Instant::now());
        connection.raise(changes);
    }
}

pub(crate) unsafe fn access_snapshot(hwnd: HWND) -> Option<Arc<AccessSnapshot>> {
    // SAFETY: The UIA bridge checked the owning thread and window lifetime.
    let state = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() }?;
    snapshot_for(hwnd, state)
}

pub(crate) unsafe fn access_root(
    hwnd: HWND,
) -> Option<windows::Win32::UI::Accessibility::IRawElementProviderSimple> {
    // SAFETY: The UIA bridge checked the owning thread and window lifetime.
    let state = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() }?;
    Some(state.access.try_borrow().ok()?.as_ref()?.root.clone())
}

pub(crate) unsafe fn queue_access(hwnd: HWND, action: AccessAction) -> bool {
    // SAFETY: The UIA bridge checked the owning thread and window lifetime.
    let Some(state) =
        (unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() })
    else {
        return false;
    };
    if state.modal.get() || !state.alive.get() || state.access_actions.borrow().len() >= 64 {
        return false;
    }
    state.access_actions.borrow_mut().push_back(action);
    // SAFETY: The HWND is still bound and the posted message carries no pointers.
    if unsafe { PostMessageW(hwnd, ACCESS_ACTION, 0, 0) } == 0 {
        state.access_actions.borrow_mut().pop_back();
        return false;
    }
    true
}

fn drain_worker(hwnd: HWND, state: &State) {
    state.wake.begin_batch();
    if let Ok(started) = state.restart_recv.try_recv() {
        apply_elevation(hwnd, state, ElevationInput::Finished(started));
    }
    let (mut changed, mut more, requests) = state.controller.borrow_mut().events(Instant::now());
    let close = {
        let controller = state.controller.borrow();
        controller.model.closing && !controller.model.at_work()
    };
    if close {
        state.wake.finish_batch();
        // SAFETY: The operation has returned and this callback owns the live main window.
        unsafe { DestroyWindow(hwnd) };
        return;
    }
    let session = sync_shell_session(state);
    for (index, (request_session, result)) in state
        .shell
        .outcomes
        .try_iter()
        .take(crate::background::EVENT_BATCH)
        .enumerate()
    {
        more |= index + 1 == crate::background::EVENT_BATCH;
        if request_session == session {
            state.controller.borrow_mut().shell_result(result);
            changed = true;
        }
    }
    for request in requests {
        if let Some(key) = state.shell.send(request) {
            state.controller.borrow_mut().shell_result(Err(key));
            changed = true;
        }
    }
    if more {
        // A timer lets input and paint run before the next batch.
        // SAFETY: The timer posts to this HWND without a callback pointer.
        if unsafe { SetTimer(hwnd, WORK_TIMER, USER_TIMER_MINIMUM, None) } == 0 {
            state.wake.finish_batch();
            state.wake.post();
        }
    } else {
        state.wake.finish_batch();
    }
    if changed {
        arm_search(hwnd, state);
        update(hwnd, state);
    }
}

fn sync_shell_session(state: &State) -> u64 {
    let controller = state.controller.borrow();
    let model = &controller.model;
    let session = if state.alive.get() && model.folders() && !model.previous() {
        model.view.session
    } else {
        0
    };
    state.shell.session(session);
    session
}

fn update(hwnd: HWND, state: &State) {
    if !state.alive.get() {
        return;
    }
    sync_shell_session(state);
    if let Some(size) = client_size(hwnd) {
        let dpi = window_dpi(hwnd);
        let (layout, focus_edit, focus_row) = {
            let mut controller = state.controller.borrow_mut();
            let layout =
                Layout::for_controller(size, dpi, &mut controller, &mut state.measure.borrow_mut());
            let model = &mut controller.model;
            let focus_row = state.access_row_focus.get().is_some_and(|row| {
                let ready = model.current == Some(row) && model.can_use_rows();
                if ready
                    || !model.can_use_rows()
                    || model.map().is_none() && model.row_slot(row).is_none()
                {
                    state.access_row_focus.set(None);
                }
                ready
            });
            if focus_row {
                model.focus = Focus::List;
            }
            let focus_edit = recover_focus(&layout, model);
            (layout, focus_edit, focus_row)
        };
        state.layout.replace(Some(layout));
        state.access_cache.take();
        if focus_row {
            // SAFETY: A worker reply confirmed the requested row and no model borrow is held.
            unsafe { SetFocus(hwnd) };
        }
        position_edit(hwnd, state, focus_edit && can_focus_edit(hwnd, state));
        if state.tooltip.borrow().active() {
            hover_help(hwnd, state, state.pointer.get().point);
        }
    }
    redraw(hwnd, state);
}

fn keyboard_menu(from_window: bool, model: &Model) -> Option<InputIntent> {
    // Let DefWindowProc generate the keyboard request instead of opening on keydown.
    from_window
        .then(|| key_intent(Key::ContextMenu, model.input_state()))
        .flatten()
}

pub(crate) fn recover_focus(layout: &Layout, model: &mut Model) -> bool {
    let order = layout.focus_order(model);
    let focus = model.focus;
    // The list keeps the focus while it is empty, so that a key never lands on a button by itself.
    if !model.removing() && model.review.is_some() && !order.contains(&focus) {
        model.focus = Focus::Review(if model.showing_result() {
            ReviewControl::Close
        } else {
            ReviewControl::Back
        });
    } else if model.settings.is_some() && !order.contains(&focus) {
        model.focus = Focus::Settings(SettingsControl::List);
    } else if matches!(
        focus,
        Focus::ClearSelection
            | Focus::ReviewSelection
            | Focus::SideAction(_)
            | Focus::MapUp(_)
            | Focus::Shrink(_)
    ) && !order.contains(&focus)
    {
        model.focus = Focus::List;
    } else if focus != Focus::List && !order.contains(&focus) {
        model.focus = order
            .iter()
            .copied()
            .find(|next| next.order() > focus.order())
            .unwrap_or_else(|| order.first().copied().unwrap_or_default());
    }
    model.focus == Focus::Search
}

fn can_focus_edit(hwnd: HWND, state: &State) -> bool {
    // SAFETY: GetFocus reads the focused HWND for this thread.
    !state.modal.get() && !state.edit.focused.get() && unsafe { GetFocus() } == hwnd
}

fn position_edit(hwnd: HWND, state: &State, focus: bool) {
    let Some(rect) = state.layout.borrow().as_ref().map(|layout| layout.edit) else {
        return;
    };
    let (field, enabled, has_text, programs, query) = {
        let controller = state.controller.borrow();
        let model = &controller.model;
        (
            model.folders(),
            model.can_search(),
            !model.query().is_empty(),
            model.shown_tab() == Tab::Programs,
            model.query().to_owned(),
        )
    };
    // Draw the idle cue in the parent so its color follows the chrome.
    let shown = enabled && (focus || has_text || state.edit.focused.get());
    state
        .edit
        .layout(hwnd, rect, window_dpi(hwnd), shown, enabled);
    if state.edit.has_field.replace(field) && !field {
        // SAFETY: The edit is live, the string is terminated and no model borrow is held.
        unsafe { SetWindowTextW(state.edit.hwnd, w!("")) };
    }
    if state.edit.programs.replace(programs) != programs && field {
        let query: Vec<u16> = query.encode_utf16().chain([0]).collect();
        // SAFETY: As above. What the edit then tells is what the model already has.
        unsafe { SetWindowTextW(state.edit.hwnd, query.as_ptr()) };
    }
    if focus && shown {
        // SAFETY: The editor is visible and belongs to this thread.
        unsafe { SetFocus(state.edit.hwnd) };
    }
}

fn handle_key(hwnd: HWND, state: &State, wparam: WPARAM, lparam: LPARAM) -> bool {
    if state.modal.get() {
        return false;
    }
    hover_help(hwnd, state, None);
    // SAFETY: GetKeyState reads the modifier state for the thread's current input.
    let down = |key| unsafe { GetKeyState(i32::from(key)) } < 0;
    let shift = down(VK_SHIFT);
    let key = match wparam as u16 {
        VK_TAB => Key::Tab { backwards: shift },
        VK_UP => Key::Move(RowMove::Up),
        VK_DOWN => Key::Move(RowMove::Down),
        VK_LEFT if down(VK_MENU) => Key::AltLeft,
        VK_LEFT => Key::Move(RowMove::Left),
        VK_RIGHT => Key::Move(RowMove::Right),
        VK_PRIOR => Key::Move(RowMove::PageUp),
        VK_NEXT => Key::Move(RowMove::PageDown),
        VK_HOME => Key::Move(RowMove::Home),
        VK_END => Key::Move(RowMove::End),
        VK_RETURN => Key::Enter,
        VK_SPACE => Key::Space,
        VK_F if down(VK_CONTROL) => Key::Find,
        VK_ESCAPE => Key::Escape,
        VK_BACK => Key::Backspace,
        VK_F5 => Key::Refresh,
        _ => return false,
    };
    if down(VK_MENU) && key != Key::AltLeft {
        return false;
    }
    let input = {
        let controller = state.controller.borrow();
        let model = &controller.model;
        if let Some(review) = model.review_input() {
            review_intent(key, review)
        } else if model.settings.is_some() {
            settings_intent(key, model.focus)
        } else {
            key_intent(key, model.input_state())
        }
    };
    if let Some(intent) = input {
        state.access_row_focus.set(None);
        if lparam & (1 << 30) == 0 || intent.accepts_repeat() {
            if matches!(
                intent,
                InputIntent::Tab { .. }
                    | InputIntent::FocusSearch
                    | InputIntent::Move(_)
                    | InputIntent::MapMove(_)
                    | InputIntent::Map(_)
                    | InputIntent::Setting(..)
            ) && !std::mem::replace(
                &mut state.controller.borrow_mut().model.keyboard_focus,
                true,
            ) {
                redraw(hwnd, state);
            }
            apply_intent(hwnd, state, intent, None);
        }
        true
    } else {
        false
    }
}

fn pointer_focus(hwnd: HWND, state: &State) {
    state.access_row_focus.set(None);
    hover_help(hwnd, state, None);
    if std::mem::take(&mut state.controller.borrow_mut().model.keyboard_focus) {
        redraw(hwnd, state);
    }
}

fn set_focus(hwnd: HWND, state: &State, focus: Focus) {
    state.access_row_focus.set(None);
    {
        let mut controller = state.controller.borrow_mut();
        controller.model.focus = focus;
        if focus == Focus::List && controller.model.choose {
            controller.model.reveal_drive();
        }
    }
    if focus == Focus::Search {
        state.controller.borrow_mut().show_searched();
        update(hwnd, state);
        position_edit(hwnd, state, true);
    } else {
        // SAFETY: The parent is live and no controller borrow survives the focus change.
        unsafe { SetFocus(hwnd) };
    }
    redraw(hwnd, state);
}

fn apply_intent(hwnd: HWND, state: &State, intent: InputIntent, screen: Option<POINT>) {
    match intent {
        InputIntent::Tab { backwards } => {
            let focus = {
                let controller = state.controller.borrow();
                let layout = state.layout.borrow();
                let Some(layout) = layout.as_ref() else {
                    return;
                };
                tab_focus(
                    &layout.focus_order(&controller.model),
                    controller.model.focus,
                    backwards,
                )
            };
            set_focus(hwnd, state, focus);
        }
        InputIntent::Press(focus) => {
            let hit = {
                let controller = state.controller.borrow();
                let model = &controller.model;
                state
                    .layout
                    .borrow()
                    .as_ref()
                    .and_then(|layout| layout.focus_hit(model, focus))
            };
            if let Some(hit) = hit {
                press(hwnd, state, hit);
            }
        }
        InputIntent::SetFocus(focus) => set_focus(hwnd, state, focus),
        InputIntent::OpenDrive(key) => press(hwnd, state, Hit::Drive(key)),
        InputIntent::FocusDrive(key) => {
            let rank = {
                let controller = state.controller.borrow();
                let model = &controller.model;
                let start = model.volumes.first as usize;
                model
                    .view
                    .volumes
                    .volumes
                    .iter()
                    .skip(start)
                    .take(usize::from(model.volumes.limit))
                    .position(|volume| volume.key == key)
                    .map(|slot| (start + slot) as u64)
            };
            if let Some(rank) = rank {
                state.controller.borrow_mut().model.drive_current = rank;
                set_focus(hwnd, state, Focus::List);
            }
        }
        InputIntent::FocusRow(row) => {
            if state.controller.borrow().model.current == Some(row) {
                set_focus(hwnd, state, Focus::List);
            } else {
                state.access_row_focus.set(Some(row));
                state
                    .controller
                    .borrow_mut()
                    .command(Command::SetCurrent(row));
            }
        }
        InputIntent::FocusReviewRow(id, rank) => {
            let focused = {
                let mut controller = state.controller.borrow_mut();
                controller.model.review.as_mut().is_some_and(|review| {
                    if review.id != Some(id)
                        || rank
                            .checked_sub(review.scroll.first)
                            .is_none_or(|slot| slot >= review.rows().len() as u64)
                    {
                        return false;
                    }
                    review.rank = rank;
                    true
                })
            };
            if focused {
                set_focus(hwnd, state, Focus::Review(ReviewControl::List));
            }
        }
        InputIntent::SettingsRow(rank) => {
            if let Some(page) = &mut state.controller.borrow_mut().model.settings {
                page.rank = rank;
            }
            set_focus(hwnd, state, Focus::Settings(SettingsControl::List));
        }
        InputIntent::Setting(rank, step) => {
            state.controller.borrow_mut().change_setting(rank, step);
            refresh_theme(hwnd, state);
            update(hwnd, state);
        }
        InputIntent::ConfirmReview(id) => press(hwnd, state, Hit::ConfirmReview(id)),
        InputIntent::ReviewDetails => {
            let help =
                {
                    let controller = state.controller.borrow();
                    let layout = state.layout.borrow();
                    controller.model.review.as_ref().and_then(|review| {
                        layout.as_ref()?.review.as_ref()?.help(review, review.rank)
                    })
                };
            if let Some(help) = help {
                let mut tooltip = state.tooltip.borrow_mut();
                tooltip.hover(Some(help));
                tooltip.fire();
                drop(tooltip);
                redraw(hwnd, state);
            }
        }
        InputIntent::ScrollTo(first) => {
            let moved = {
                let mut controller = state.controller.borrow_mut();
                if let Some(review) = &mut controller.model.review {
                    let moved = review.scroll.move_to(first);
                    if moved {
                        controller.request_review_page();
                    }
                    moved
                } else if let Some(page) = &mut controller.model.settings {
                    page.scroll.move_to(first)
                } else if let Some(scroll) = controller.model.side_scroll_mut() {
                    let moved = scroll.move_to(first);
                    controller.request_side();
                    moved
                } else if controller.model.choose {
                    controller.model.volumes.move_to(first)
                } else {
                    let moved = controller.model.pages.scroll.move_to(first);
                    if moved {
                        controller.request_page();
                    }
                    moved
                }
            };
            if moved {
                redraw(hwnd, state);
            }
        }
        InputIntent::FocusSearch => set_focus(hwnd, state, Focus::Search),
        InputIntent::ClearSearch => {
            state.controller.borrow_mut().clear_search();
            // SAFETY: The live edit copies this static, terminated string. EN_CHANGE may reenter.
            unsafe { SetWindowTextW(state.edit.hwnd, w!("")) };
            arm_search(hwnd, state);
            update(hwnd, state);
        }
        InputIntent::Refresh => {
            state
                .controller
                .borrow_mut()
                .refresh(RefreshTrigger::Manual, Instant::now());
            update(hwnd, state);
        }
        InputIntent::Sort(column) => {
            state.controller.borrow_mut().sort(column);
            update(hwnd, state);
        }
        InputIntent::SideRow(id, rank) => {
            if state.controller.borrow_mut().choose_side(id, rank) {
                update(hwnd, state);
                set_focus(hwnd, state, Focus::List);
            }
        }
        InputIntent::SideCheck(id, rank) => {
            state.controller.borrow_mut().check_side(id, rank);
            update(hwnd, state);
        }
        InputIntent::SideOpen(id, rank, open) => {
            state.controller.borrow_mut().open_side(id, rank, open);
            update(hwnd, state);
        }
        InputIntent::Map(command) => {
            state.controller.borrow_mut().command(Command::Map(command));
        }
        InputIntent::MapMove(towards) => state.controller.borrow_mut().move_map(towards),
        InputIntent::RowMenu(row) => show_menu(hwnd, state, row, screen),
        InputIntent::Move(movement) if state.controller.borrow().model.review.is_some() => {
            state.controller.borrow_mut().move_review(movement);
            redraw(hwnd, state);
        }
        InputIntent::Move(movement) if state.controller.borrow().model.settings.is_some() => {
            let model = &mut state.controller.borrow_mut().model;
            if let Some(page) = &mut model.settings {
                page.navigate(&model.view, movement);
            }
            redraw(hwnd, state);
        }
        InputIntent::Move(movement) if state.controller.borrow().model.beside() => {
            state.controller.borrow_mut().move_side(movement);
            // The text of the row can change the height of the list.
            update(hwnd, state);
        }
        InputIntent::Move(movement) if state.controller.borrow().model.choose => {
            state.controller.borrow_mut().model.move_drive(movement);
            redraw(hwnd, state);
        }
        _ => {
            if let Some(command) = row_command(intent) {
                state.controller.borrow_mut().command(command);
            }
        }
    }
}

fn press(hwnd: HWND, state: &State, hit: Hit) {
    {
        let now = Instant::now();
        match hit {
            Hit::ChooseFolder => return pick_folder(hwnd, state),
            Hit::Journal => state.controller.borrow_mut().open_journal(),
            Hit::Restart => return apply_elevation(hwnd, state, ElevationInput::Retry),
            Hit::Header(column) => {
                return apply_intent(hwnd, state, InputIntent::Sort(column), None);
            }
            Hit::OpenSettings => state.controller.borrow_mut().open_settings(),
            Hit::Settings(SettingsControl::Close) => {
                state.controller.borrow_mut().close_settings();
            }
            Hit::Settings(SettingsControl::Reset) => {
                state.controller.borrow_mut().reset_settings();
                refresh_theme(hwnd, state);
            }
            Hit::Settings(SettingsControl::List) => return,
            Hit::Setting(rank, step) => {
                return apply_intent(hwnd, state, InputIntent::Setting(Some(rank), step), None);
            }
            Hit::Back => state.controller.borrow_mut().back(),
            Hit::Tab(tab) => state.controller.borrow_mut().show_tab(tab),
            Hit::MapUp(levels) => {
                let command = MapCommand::Up(levels.into());
                state.controller.borrow_mut().command(Command::Map(command));
            }
            Hit::Side(action) => {
                let mut controller = state.controller.borrow_mut();
                match action {
                    SideAction::Stop => controller.stop_seeking(),
                    SideAction::Suggest => controller.suggest(),
                    SideAction::Zip(id, index) => controller.start_suggested_zip(id, index),
                    SideAction::Find(within) => controller.find_duplicates(within),
                    SideAction::Others { id, group, clear } => {
                        controller.choose_others(id, group, clear);
                    }
                    SideAction::NewSearch => controller.ask_where(true),
                    SideAction::ToResults => controller.ask_where(false),
                    SideAction::Ignore { id, index, item } => {
                        let item = ToIgnore::Suggested { id, index, item };
                        controller.command(Command::Ignore(item));
                    }
                    SideAction::RecycleBin => {
                        ask_shell(state, &mut controller, ShellTask::RecycleBin);
                    }
                    SideAction::List => controller.list_programs(),
                    SideAction::Sort(column) => {
                        controller.filter_programs(|programs| programs.sort(column));
                    }
                    SideAction::Components(shown) => {
                        controller.filter_programs(|programs| programs.filter.components = shown);
                    }
                    SideAction::OpenFolder => {
                        if let Some(task) = controller.program_folder() {
                            ask_shell(state, &mut controller, task);
                        }
                    }
                    SideAction::OpenSettings => {
                        ask_shell(state, &mut controller, ShellTask::ProgramSettings);
                    }
                    SideAction::AskUninstall => controller.ask_uninstall(),
                    SideAction::KeepProgram => controller.answer_uninstall(false),
                    SideAction::Uninstall => controller.answer_uninstall(true),
                    SideAction::StopWaiting => controller.command(Command::StopWaiting),
                    SideAction::ShowPrograms => controller.show_tab(Tab::Programs),
                    SideAction::ReviewLeft => controller.review_left(Instant::now()),
                    SideAction::CloseRemoval => controller.close_removal(),
                    SideAction::Shrink(way) => controller.estimate_program(way),
                    SideAction::ShrinkAdvised(id, number) => {
                        controller.estimate_advised(id, number);
                    }
                }
            }
            Hit::Shrink(press) => state.controller.borrow_mut().press_shrink(press),
            Hit::ReviewSelection => state
                .controller
                .borrow_mut()
                .start_review(RemovalMode::Recycle, None),
            Hit::Review(ReviewControl::Back) => state.controller.borrow_mut().leave_review(),
            Hit::Review(ReviewControl::Close) => {
                state.controller.borrow_mut().close_result(Instant::now())
            }
            Hit::Review(ReviewControl::Cancel) => state.controller.borrow_mut().cancel(),
            Hit::Review(ReviewControl::Mode(mode)) => {
                state.controller.borrow_mut().start_review(mode, None)
            }
            Hit::Review(ReviewControl::FollowUp(follow_up)) => {
                state.controller.borrow_mut().start_follow_up(follow_up)
            }
            Hit::Review(_) => return,
            Hit::ConfirmReview(id) => state.controller.borrow_mut().confirm_review(id),
            Hit::ClearSelection(generation) => state
                .controller
                .borrow_mut()
                .command(Command::ClearSelection { generation }),
            Hit::Refresh | Hit::Retry => state
                .controller
                .borrow_mut()
                .refresh(RefreshTrigger::Manual, now),
            Hit::Cancel => state.controller.borrow_mut().cancel(),
            Hit::Drive(key) => state
                .controller
                .borrow_mut()
                .open(ScanTarget::Volume { key }),
        }
    }
    arm_search(hwnd, state);
    update(hwnd, state);
}

fn ask_shell(state: &State, controller: &mut Controller, task: ShellTask) {
    let session = controller.model.view.session;
    if let Some(key) = state.shell.send(ShellRequest { session, task }) {
        controller.shell_result(Err(key));
    }
}

fn apply_elevation(hwnd: HWND, state: &State, input: ElevationInput) {
    if state.controller.borrow().model.at_work() && matches!(input, ElevationInput::Retry) {
        return;
    }
    let (action, changed) = {
        let mut controller = state.controller.borrow_mut();
        let previous = controller.model.elevation;
        let intent = elevation_intent(previous, input);
        controller.model.elevation = intent.state;
        (intent.action, previous != intent.state)
    };
    match action {
        ElevationAction::Launch => {
            let args = RestartArgs::new(hwnd);
            let outbox = state.restart_send.clone();
            let wake = Arc::clone(&state.wake);
            if thread::Builder::new()
                .name("gigasift-elevation".into())
                .spawn(move || {
                    let started = matches!(restart_elevated(args), Ok(RestartResult::Started));
                    if outbox.send(started).is_ok() {
                        wake.post();
                    }
                })
                .is_err()
            {
                apply_elevation(hwnd, state, ElevationInput::Finished(false));
                return;
            }
        }
        ElevationAction::Close => {
            // SAFETY: This is the live main window's usual close message, with no payload.
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
            return;
        }
        ElevationAction::None => {}
    }
    if changed {
        update(hwnd, state);
    }
}

fn pick_folder(hwnd: HWND, state: &State) {
    if !state.controller.borrow().model.can_choose_folder() || state.modal.replace(true) {
        return;
    }
    hover_help(hwnd, state, None);
    let result = choose_folder(hwnd);
    state.modal.set(false);
    let can_open = state.alive.get() && state.controller.borrow().model.can_choose_folder();
    if let Some(result) = picker_result(can_open, result) {
        {
            let mut controller = state.controller.borrow_mut();
            match result {
                Ok(target) => controller.open(target),
                Err(message) => controller.model.shell_notice = Some(message),
            }
        }
        arm_search(hwnd, state);
        update(hwnd, state);
    }
}

fn show_menu(hwnd: HWND, state: &State, row: Option<gigasift_app::RowKey>, screen: Option<POINT>) {
    if state.modal.get() {
        return;
    }
    let pending = {
        let layout = state.layout.borrow();
        let controller = state.controller.borrow();
        let model = &controller.model;
        if model.beside() && model.map().is_none() {
            return;
        }
        let Some(key) = row.or(model.current).filter(|_| model.can_use_rows()) else {
            return;
        };
        let slot = model.row_slot(key);
        let Some(layout) = layout.as_ref() else {
            return;
        };
        let anchor = match &layout.map {
            Some(map) => map.anchor(model),
            None => slot.map_or(layout.grid.header, |index| layout.grid.row(index as u16)),
        };
        (
            MenuRow {
                key,
                session: model.view.session,
                visible: slot.is_some() && model.map().is_none(),
            },
            model.locale,
            anchor,
        )
    };
    let explicit = row.is_some();
    let (row, locale, anchor) = pending;
    if screen.is_some() || explicit {
        state
            .controller
            .borrow_mut()
            .command(Command::SetCurrent(row.key));
        set_focus(hwnd, state, Focus::List);
    }
    let point = if let Some(screen) = screen {
        screen
    } else {
        let dpi = window_dpi(hwnd);
        let mut point = POINT {
            x: dpi.pixels(anchor.left + 20.0),
            y: dpi.pixels(anchor.bottom),
        };
        // SAFETY: The window is live and the point is writable.
        if unsafe { ClientToScreen(hwnd, &mut point) } == 0 {
            return;
        }
        point
    };
    if !state.alive.get() {
        return;
    }
    state.modal.set(true);
    hover_help(hwnd, state, None);
    let (can_review, can_open_journal) = {
        let model = &state.controller.borrow().model;
        (model.can_review_row(row.key), model.can_open_journal())
    };
    let program = {
        let pages = &state.controller.borrow().model.pages;
        let slot = state.controller.borrow().model.row_slot(row.key);
        let rows = pages.shown.as_ref().map(|page| &page.rows);
        rows.and_then(|rows| rows[slot?].program.clone())
    };
    let shrinkable = state.controller.borrow().model.shrinkable_row(row.key);
    let can = menus::CanDo {
        review: can_review,
        open_journal: can_open_journal,
        show_program: program.is_some(),
        shrink: shrinkable.is_some(),
    };
    let action = menus::row_menu(hwnd, point, locale, can);
    state.modal.set(false);
    if state.alive.get()
        && let Some(action) = action
    {
        {
            let mut controller = state.controller.borrow_mut();
            match action {
                menus::RowAction::Path(action) => {
                    if let Some(command) = row.command(&controller.model, action) {
                        controller.command(command);
                    }
                }
                menus::RowAction::Review(mode)
                    if row.valid(&controller.model) && controller.model.can_review_row(row.key) =>
                {
                    controller.start_review(mode, Some(row.key));
                }
                menus::RowAction::Review(_) => return,
                menus::RowAction::Ignore if row.valid(&controller.model) => {
                    controller.command(Command::Ignore(ToIgnore::Row(row.key)));
                }
                menus::RowAction::Ignore => return,
                menus::RowAction::Shrink(way) if row.valid(&controller.model) => {
                    if let Some(name) = controller.model.shrinkable_row(row.key) {
                        controller.estimate(way, ToShrink::Row(row.key), name);
                    }
                }
                menus::RowAction::Shrink(_) => return,
                menus::RowAction::Journal => controller.open_journal(),
                menus::RowAction::Program => {
                    if let Some(id) = program {
                        controller.show_program(&id);
                    }
                }
            }
        }
        arm_search(hwnd, state);
        update(hwnd, state);
    }
}

fn hover_help(hwnd: HWND, state: &State, point: Option<Point>) {
    let target = point
        .filter(|_| !state.modal.get() && state.pointer.get().pressed.is_none())
        .and_then(|point| {
            let layout = state.layout.borrow();
            let controller = state.controller.borrow();
            let model = &controller.model;
            if model.pages.scroll.grab.is_some()
                || model
                    .side_scroll()
                    .is_some_and(|scroll| scroll.grab.is_some())
                || model.volumes.grab.is_some()
                || model
                    .review
                    .as_ref()
                    .is_some_and(|review| review.scroll.grab.is_some())
                || model
                    .settings
                    .as_ref()
                    .is_some_and(|page| page.scroll.grab.is_some())
            {
                return None;
            }
            layout
                .as_ref()?
                .help_at(model, point, &mut state.measure.borrow_mut())
        });
    let pending = target.is_some();
    let changed = state.tooltip.borrow_mut().hover(target);
    if changed {
        // SAFETY: No state is borrowed. The timer belongs to the live window and posts messages.
        unsafe {
            KillTimer(hwnd, TOOLTIP_TIMER);
            if pending {
                SetTimer(hwnd, TOOLTIP_TIMER, tooltip::DELAY.as_millis() as u32, None);
            }
        }
        redraw(hwnd, state);
    }
}

fn double_click(hwnd: HWND, state: &State, point: Point) {
    if let Some(hit) = hit_at(state, Some(point)) {
        if !matches!(hit, Hit::ConfirmReview(_)) {
            click(hwnd, state, point);
        }
        return;
    }
    let intent = {
        let layout = state.layout.borrow();
        let controller = state.controller.borrow();
        let model = &controller.model;
        let layout = layout.as_ref().filter(|layout| layout.settings.is_none());
        layout.and_then(|layout| match (&layout.side, &layout.map) {
            (Some(side), _) => side.intent(model, point, true),
            (_, Some(map)) => map.double_intent(model, point),
            _ => layout.grid.row_intent(model, point, true),
        })
    };
    if let Some(intent) = intent {
        apply_intent(hwnd, state, intent, None);
    }
}

fn wheel_lines() -> u32 {
    let mut lines = 3u32;
    // SAFETY: SPI_GETWHEELSCROLLLINES writes a UINT into this buffer.
    unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&raw mut lines).cast(), 0) };
    lines
}

fn mouse_point(hwnd: HWND, packed: LPARAM) -> Point {
    let dpi = window_dpi(hwnd);
    Point {
        x: dpi.dips(packed as i16 as i32),
        y: dpi.dips((packed >> 16) as i16 as i32),
    }
}

fn wheel(hwnd: HWND, state: &State, delta: i32) {
    let moved = {
        let mut controller = state.controller.borrow_mut();
        if let Some(review) = &mut controller.model.review {
            let moved = review.scroll.wheel(delta, state.wheel_lines.get());
            if moved {
                controller.request_review_page();
            }
            moved
        } else if let Some(page) = &mut controller.model.settings {
            page.scroll.wheel(delta, state.wheel_lines.get())
        } else if let Some(scroll) = controller.model.side_scroll_mut() {
            let moved = scroll.wheel(delta, state.wheel_lines.get());
            controller.request_side();
            moved
        } else if controller.model.choose {
            controller
                .model
                .volumes
                .wheel(delta, state.wheel_lines.get())
        } else {
            let moved = controller
                .model
                .pages
                .scroll
                .wheel(delta, state.wheel_lines.get());
            if moved {
                controller.request_page();
            }
            moved
        }
    };
    if moved {
        redraw(hwnd, state);
    }
}

fn click(hwnd: HWND, state: &State, point: Point) {
    let (capture, focus_edit, pressed) = {
        let layout = state.layout.borrow();
        let Some(layout) = layout.as_ref() else {
            return;
        };
        let mut controller = state.controller.borrow_mut();
        if let Some(hit) = layout.hit(&controller.model, point) {
            controller.model.focus = match hit {
                Hit::Back => Focus::Back,
                Hit::Tab(tab) => Focus::Tab(tab),
                Hit::MapUp(levels) => Focus::MapUp(levels),
                Hit::OpenSettings => Focus::OpenSettings,
                Hit::Settings(control) => Focus::Settings(control),
                Hit::Setting(..) => Focus::Settings(SettingsControl::List),
                Hit::Side(_) => {
                    let side = layout.side.as_ref().and_then(|side| side.hit(point));
                    side.map_or(Focus::List, |(focus, _)| focus)
                }
                Hit::ClearSelection(_) => Focus::ClearSelection,
                Hit::Shrink(press) => {
                    let panel = layout.shrink.as_ref();
                    panel.map_or(Focus::List, |panel| panel.focus_of(press))
                }
                Hit::ReviewSelection => Focus::ReviewSelection,
                Hit::Review(control) => Focus::Review(control),
                Hit::ConfirmReview(_) => Focus::Review(ReviewControl::Confirm),
                Hit::ChooseFolder => Focus::ChooseFolder,
                Hit::Restart => Focus::Restart,
                Hit::Journal => Focus::Journal,
                // As in Explorer, the arrows go on moving the rows after a click on a header.
                Hit::Header(_) | Hit::Drive(_) => Focus::List,
                _ => Focus::Action,
            };
            if let Hit::Drive(key) = hit
                && let Some(rank) = controller
                    .model
                    .view
                    .volumes
                    .volumes
                    .iter()
                    .position(|volume| volume.key == key)
            {
                controller.model.drive_current = rank as u64;
            }
            (true, false, Some(hit))
        } else if controller.model.can_search() && layout.search.contains(point) {
            controller.model.focus = Focus::Search;
            controller.show_searched();
            (false, true, None)
        } else {
            if controller.model.focus == Focus::Search {
                controller.model.focus = Focus::List;
            }
            // SAFETY: GetKeyState reads the modifier state for the thread's current input.
            let add = unsafe { GetKeyState(i32::from(VK_CONTROL)) } < 0;
            (click_body(&mut controller, layout, point, add), false, None)
        }
    };
    pointer_moved(hwnd, state, point);
    state.pointer.set(Pointer {
        point: Some(point),
        pressed,
    });
    hover_help(hwnd, state, None);
    if focus_edit {
        update(hwnd, state);
        position_edit(hwnd, state, true);
        redraw(hwnd, state);
        return;
    }
    // SAFETY: The HWND belongs to this thread and no state borrow is held.
    unsafe {
        SetFocus(hwnd);
        if capture {
            SetCapture(hwnd);
        }
    }
    if state.controller.borrow().model.beside() {
        // The text below the list is of the row that was clicked.
        update(hwnd, state);
    }
    redraw(hwnd, state);
}

fn release(hwnd: HWND, state: &State, point: Point) {
    let pressed = take_pressed(state);
    let dragged = stop_drag(hwnd, state);
    let hit = hit_at(state, Some(point)).filter(|&hit| pressed == Some(hit));
    hover(hwnd, state, Some(point));
    if pressed.is_some() || dragged {
        // SAFETY: This window owned capture for the press or drag and holds no borrows.
        unsafe { ReleaseCapture() };
    }
    if let Some(hit) = hit {
        press(hwnd, state, hit);
    } else if pressed.is_some() {
        redraw(hwnd, state);
    }
}

fn hit_at(state: &State, point: Option<Point>) -> Option<Hit> {
    state
        .layout
        .borrow()
        .as_ref()?
        .hit(&state.controller.borrow().model, point?)
}

fn hover(hwnd: HWND, state: &State, point: Option<Point>) {
    let mut pointer = state.pointer.get();
    let dirty = hit_at(state, pointer.point) != hit_at(state, point);
    pointer.point = point;
    state.pointer.set(pointer);
    hover_help(hwnd, state, point);
    if dirty {
        redraw(hwnd, state);
    }
}

fn pointer_moved(hwnd: HWND, state: &State, point: Point) {
    if !state.tracking_mouse.get() {
        let mut tracking = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        // SAFETY: The HWND and writable tracking request are live for this call.
        state
            .tracking_mouse
            .set(unsafe { TrackMouseEvent(&mut tracking) } != 0);
    }
    hover(hwnd, state, Some(point));
}

fn take_pressed(state: &State) -> Option<Hit> {
    let mut pointer = state.pointer.get();
    let pressed = pointer.pressed.take();
    state.pointer.set(pointer);
    pressed
}

fn click_body(controller: &mut Controller, layout: &Layout, point: Point, add: bool) -> bool {
    let model = &mut controller.model;
    if let (Some(review), Some(layout)) = (&mut model.review, &layout.review) {
        if let Some((track, thumb)) = review.scroll.track(layout.body)
            && track.contains(point)
        {
            let old = review.scroll.first;
            press_scrollbar(&mut review.scroll, thumb, point);
            let capture = review.scroll.grab.is_some();
            if old != review.scroll.first {
                controller.request_review_page();
            }
            return capture;
        }
        if let Some(rank) = layout.rank_at(review, point) {
            review.rank = rank;
            model.focus = Focus::Review(ReviewControl::List);
        }
        return false;
    }
    if let (Some(page), Some(layout)) = (&mut model.settings, &layout.settings) {
        if let Some((track, thumb)) = page.scroll.track(layout.body)
            && track.contains(point)
        {
            press_scrollbar(&mut page.scroll, thumb, point);
            return page.scroll.grab.is_some();
        }
        if let Some(rank) = layout.rank_at(page, point) {
            page.choose(&model.view, rank);
            model.focus = Focus::Settings(SettingsControl::List);
        }
        return false;
    }
    if model.choose {
        if let Some((track, thumb)) = model.volumes.track(layout.volumes)
            && track.contains(point)
        {
            press_scrollbar(&mut model.volumes, thumb, point);
            return model.volumes.grab.is_some();
        }
        return false;
    }
    if !model.folders() {
        return false;
    }
    if let Some(layout) = &layout.side {
        if let Some(scroll) = model.side_scroll_mut()
            && let Some((track, thumb)) = scroll.track(layout.body)
            && track.contains(point)
        {
            press_scrollbar(scroll, thumb, point);
            let capture = scroll.grab.is_some();
            controller.request_side();
            return capture;
        }
        let intent = layout.intent(model, point, false);
        if intent.is_some() {
            model.focus = Focus::List;
        }
        match intent {
            Some(InputIntent::SideRow(id, rank)) => {
                controller.choose_side(id, rank);
            }
            Some(InputIntent::SideCheck(id, rank)) => controller.check_side(id, rank),
            Some(InputIntent::SideOpen(id, rank, open)) => {
                controller.open_side(id, rank, open);
            }
            _ => {}
        }
        return false;
    }
    if let Some(map) = &layout.map {
        if map.body.contains(point) {
            model.focus = Focus::List;
        }
        if let Some(command) = map.intent(model, point, add).and_then(row_command) {
            controller.command(command);
        }
        return false;
    }
    let grid = layout.grid;
    if grid.body.contains(point) {
        model.focus = Focus::List;
    }
    if let Some((track, thumb)) = model.pages.scroll.track(grid.body)
        && track.contains(point)
    {
        let old = model.pages.scroll.first;
        press_scrollbar(&mut model.pages.scroll, thumb, point);
        let capture = model.pages.scroll.grab.is_some();
        if old != model.pages.scroll.first {
            controller.request_page();
        }
        return capture;
    }
    if let Some(command) = grid.row_intent(model, point, false).and_then(row_command) {
        controller.command(command);
    }
    false
}

fn press_scrollbar(scroll: &mut Scroll, thumb: Rect, point: Point) {
    if (thumb.top..thumb.bottom).contains(&point.y) {
        scroll.grab = Some(point.y - thumb.top);
    } else {
        let page = u64::from(scroll.limit.max(1));
        scroll.move_to(if point.y < thumb.top {
            scroll.first.saturating_sub(page)
        } else {
            scroll.first.saturating_add(page)
        });
    }
}

fn drag(hwnd: HWND, state: &State, point: Point) {
    let moved = {
        let layout = state.layout.borrow();
        let Some(layout) = layout.as_ref() else {
            return;
        };
        let mut controller = state.controller.borrow_mut();
        if let (Some(review), Some(layout)) = (&mut controller.model.review, &layout.review) {
            let moved = review.scroll.drag(layout.body, point.y);
            if moved {
                controller.request_review_page();
            }
            moved
        } else if let (Some(page), Some(layout)) =
            (&mut controller.model.settings, &layout.settings)
        {
            page.scroll.drag(layout.body, point.y)
        } else if let (Some(layout), Some(scroll)) =
            (&layout.side, controller.model.side_scroll_mut())
        {
            let moved = scroll.drag(layout.body, point.y);
            controller.request_side();
            moved
        } else if controller.model.choose {
            controller.model.volumes.drag(layout.volumes, point.y)
        } else {
            let moved = controller
                .model
                .pages
                .scroll
                .drag(layout.grid.body, point.y);
            if moved {
                controller.request_page();
            }
            moved
        }
    };
    if moved {
        redraw(hwnd, state);
    }
}

fn stop_drag(hwnd: HWND, state: &State) -> bool {
    let stopped = {
        let mut controller = state.controller.borrow_mut();
        let rows = controller.model.pages.scroll.grab.take().is_some();
        let volumes = controller.model.volumes.grab.take().is_some();
        let review = controller
            .model
            .review
            .as_mut()
            .is_some_and(|review| review.scroll.grab.take().is_some());
        let side = controller
            .model
            .side_scroll_mut()
            .is_some_and(|scroll| scroll.grab.take().is_some());
        let settings = controller
            .model
            .settings
            .as_mut()
            .is_some_and(|page| page.scroll.grab.take().is_some());
        rows || volumes || review || side || settings
    };
    if stopped {
        redraw(hwnd, state);
    }
    stopped
}

fn arm_search(hwnd: HWND, state: &State) {
    let due = state.controller.borrow().search_due();
    if state.search_timer_due.replace(due) == due {
        return;
    }
    // SAFETY: The timer belongs to this HWND. Messages carry no callback pointer.
    unsafe {
        KillTimer(hwnd, SEARCH_TIMER);
        if let Some(due) = due {
            let millis = due.saturating_duration_since(Instant::now()).as_millis() as u32 + 1;
            SetTimer(hwnd, SEARCH_TIMER, millis, None);
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

struct SearchEdit {
    hwnd: HWND,
    font: Cell<HFONT>,
    dpi: Cell<Dpi>,
    bounds: Cell<Option<Rect>>,
    focused: Cell<bool>,
    shown: Cell<bool>,
    enabled: Cell<bool>,
    has_field: Cell<bool>,
    /// What it holds is for the programs.
    programs: Cell<bool>,
    variable_font: bool,
}

impl SearchEdit {
    fn new(parent: HWND, instance: HINSTANCE, variable_font: bool) -> io::Result<Self> {
        // SAFETY: The parent is live. Both strings are terminated.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                w!("EDIT"),
                w!(""),
                WS_CHILD | ES_LEFT as u32 | ES_AUTOHSCROLL as u32,
                0,
                0,
                0,
                0,
                parent,
                null_mut(),
                instance,
                null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: This synchronous message sets the text limit on the live edit.
        unsafe { SendMessageW(hwnd, EM_LIMITTEXT, 1024, 0) };
        Ok(Self {
            hwnd,
            font: Cell::new(null_mut()),
            dpi: Cell::new(Dpi::new(0)),
            bounds: Cell::new(None),
            focused: Cell::new(false),
            shown: Cell::new(false),
            enabled: Cell::new(true),
            has_field: Cell::new(false),
            programs: Cell::new(false),
            variable_font,
        })
    }

    fn text(&self) -> String {
        let mut buffer = [0u16; 1025];
        // SAFETY: The edit is live and the buffer fits its configured text limit.
        let copied = unsafe { GetWindowTextW(self.hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        String::from_utf16_lossy(&buffer[..copied as usize])
    }

    fn layout(&self, parent: HWND, rect: Rect, dpi: Dpi, shown: bool, enabled: bool) {
        if Self::focus_parent(self.focused.get(), shown, enabled) {
            // SAFETY: This is the live parent on the same thread.
            unsafe { SetFocus(parent) };
        }
        if self.enabled.replace(enabled) != enabled {
            // SAFETY: The edit is live and no model borrow is held across focus changes.
            unsafe { EnableWindow(self.hwnd, i32::from(enabled)) };
        }
        let was_shown = self.shown.replace(shown);
        if !shown {
            if was_shown {
                // SAFETY: The edit is live and any focus was moved to the parent.
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            }
            return;
        }
        let dpi_changed = self.dpi.replace(dpi) != dpi;
        if dpi_changed || self.font.get().is_null() {
            // SAFETY: The face name is static and the returned font is owned by this edit.
            let font = unsafe {
                CreateFontW(
                    -dpi.pixels(m::BODY_TEXT),
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    1,
                    0,
                    0,
                    5,
                    0,
                    Self::font_face(self.variable_font),
                )
            };
            if !font.is_null() {
                let old = self.font.replace(font);
                // SAFETY: The font is live and the edit stops using the old one synchronously.
                unsafe {
                    SendMessageW(self.hwnd, WM_SETFONT, font as WPARAM, 1);
                    SendMessageW(
                        self.hwnd,
                        EM_SETMARGINS,
                        (EC_LEFTMARGIN | EC_RIGHTMARGIN) as WPARAM,
                        0,
                    );
                    if !old.is_null() {
                        DeleteObject(old);
                    }
                }
            }
        }
        let moved = self.bounds.replace(Some(rect)) != Some(rect);
        if !was_shown || dpi_changed || moved {
            let left = dpi.pixels(rect.left);
            let top = dpi.pixels(rect.top);
            // SAFETY: The edit is live and positioned in its parent's physical pixels.
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    left,
                    top,
                    (dpi.pixels(rect.right) - left).max(0),
                    (dpi.pixels(rect.bottom) - top).max(0),
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
    }

    fn focus_parent(focused: bool, shown: bool, enabled: bool) -> bool {
        focused && (!shown || !enabled)
    }

    fn font_face(variable: bool) -> PCWSTR {
        ui_font_family(variable).0
    }
}

impl Drop for SearchEdit {
    fn drop(&mut self) {
        let font = self.font.get();
        if !font.is_null() {
            // SAFETY: The parent and its edit have been destroyed before this font is freed.
            unsafe { DeleteObject(font) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders_model() -> crate::model::Model {
        let mut model = crate::model::Model::new(Locale::En);
        model.choose = false;
        model.view.scan = Some(gigasift_app::ScanInfo {
            generation: 1,
            method: gigasift_core::scan::Method::FileIndex,
            unreadable: 0,
            allocated: 0,
            used_bytes: None,
            full_scan_reason: None,
            files: 0,
            folders: 0,
            scanned_at: 0,
            local_scan_time: None,
            saved_at: None,
            can_shrink: false,
        });
        model
    }

    #[test]
    fn keyboard_context_menu_accepts_only_the_list_of_the_main_window() {
        let mut model = folders_model();
        for focus in [
            Focus::Back,
            Focus::ChooseFolder,
            Focus::Search,
            Focus::Action,
            Focus::Restart,
            Focus::Header(gigasift_app::SortColumn::Name),
            Focus::List,
        ] {
            model.focus = focus;
            assert_eq!(
                keyboard_menu(true, &model),
                (focus == Focus::List).then_some(InputIntent::RowMenu(None))
            );
            assert_eq!(keyboard_menu(false, &model), None);
        }
        model.choose = true;
        assert_eq!(keyboard_menu(true, &model), None);
    }

    #[test]
    fn a_restarted_process_only_asks_when_the_button_is_pressed() {
        let parent = restarted_from(["--restarted-from".into(), "42".into()]);
        let state = initial_elevation(false, parent.is_some());
        let shown = elevation_intent(state, ElevationInput::Shown { ask: true });
        assert_eq!(shown.action, ElevationAction::None);
        assert_eq!(shown.state, ElevationState::Ready);
        let retry = elevation_intent(shown.state, ElevationInput::Retry);
        assert_eq!(retry.action, ElevationAction::Launch);
        assert_eq!(retry.state, ElevationState::Pending);
    }

    #[test]
    fn disappearing_picker_moves_native_focus_to_search() {
        let mut model = folders_model();
        model.focus = Focus::ChooseFolder;
        let dpi = Dpi::new(96);
        let mut measure = Text::new().unwrap();
        let wide = Layout::new((1000, 670), dpi, &model, &mut measure);
        assert!(wide.choose_folder.is_some());
        assert!(!recover_focus(&wide, &mut model));
        let narrow = Layout::new((460, 670), dpi, &model, &mut measure);
        assert!(narrow.choose_folder.is_none());
        assert!(recover_focus(&narrow, &mut model));
        assert_eq!(model.focus, Focus::Search);
    }

    #[test]
    fn the_list_has_the_focus_at_the_start_and_on_every_new_screen() {
        let mut controller = crate::model::fixture::controller();
        let dpi = Dpi::new(96);
        let mut measure = Text::new().unwrap();
        let mut recovered = |controller: &mut Controller| {
            let layout = Layout::new((1000, 670), dpi, &controller.model, &mut measure);
            recover_focus(&layout, &mut controller.model);
            controller.model.focus
        };
        controller.model.view.volumes.volumes.clear();
        assert_eq!(recovered(&mut controller), Focus::List);
        controller.model.focus = Focus::ChooseFolder;
        crate::model::fixture::open(&mut controller);
        assert_eq!(recovered(&mut controller), Focus::List);
        // Its button goes away with the selection. Enter must not land on the way out.
        controller.model.focus = Focus::ClearSelection;
        assert_eq!(recovered(&mut controller), Focus::List);
        controller.model.focus = Focus::Back;
        controller.back();
        assert_eq!(recovered(&mut controller), Focus::List);
    }

    #[test]
    fn edit_returns_focus_to_the_parent_before_it_goes_away() {
        assert!(SearchEdit::focus_parent(true, false, true));
        assert!(SearchEdit::focus_parent(true, true, false));
        assert!(!SearchEdit::focus_parent(false, false, false));
        assert!(!SearchEdit::focus_parent(true, true, true));
    }

    #[test]
    fn edit_uses_the_same_font_family_as_directwrite() {
        for variable in [false, true] {
            let native = windows_core::PCWSTR(SearchEdit::font_face(variable));
            let drawn = crate::gfx::ui_font_family(variable);
            // SAFETY: Both are static, terminated family names.
            assert_eq!(unsafe { native.as_wide() }, unsafe { drawn.as_wide() });
        }
    }

    #[test]
    fn unbound_window_drop_detaches_the_worker_wake() {
        let wake = Arc::new(Wake::new(1usize as HWND));
        let window = Window {
            instance: null_mut(),
            hwnd: null_mut(),
            class: wide("Gigasift.HostWindow"),
            wake: Some(Arc::clone(&wake)),
        };
        assert!(wake.attached());
        drop(window);
        assert!(!wake.attached());
    }
}
