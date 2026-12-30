use crate::{
    background::{WORK_READY, Wake},
    chrome::{self, Hit, Layout, Pointer},
    gfx::{Graphics, PixelRect, Text, ui_font_family},
    grid::Scroll,
    metrics::{self as m, Dpi, Point, Rect},
    model::{Controller, RefreshTrigger},
    theme::Theme,
};
use std::{
    cell::{Cell, RefCell},
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{null, null_mut},
    sync::Arc,
    time::Instant,
};
use unhoard_app::{
    Command,
    host::{Host, ScanTarget},
    start_worker,
    text::{Locale, TextKey, text},
};
use unhoard_win::app_host::WinHost;
use windows::Win32::Foundation::HWND as GraphicsWindow;
use windows_sys::{
    Win32::{
        Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SetLastError, WPARAM},
        Globalization::GetUserDefaultUILanguage,
        Graphics::Gdi::{
            BeginPaint, CreateFontW, DC_BRUSH, DeleteObject, EndPaint, FillRect, GetStockObject,
            HDC, HFONT, HMONITOR, InvalidateRect, MONITOR_DEFAULTTONEAREST, MonitorFromWindow,
            PAINTSTRUCT, SetBkColor, SetDCBrushColor, SetTextColor, UpdateWindow,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            Controls::{EM_LIMITTEXT, EM_SETMARGINS, WM_MOUSELEAVE},
            HiDpi::{GetDpiForSystem, GetDpiForWindow},
            Input::KeyboardAndMouse::{
                EnableWindow, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT,
                TrackMouseEvent, VK_F5,
            },
            WindowsAndMessaging::*,
        },
    },
    core::PCWSTR,
    w,
};

const CLASS: PCWSTR = w!("Unhoard.MainWindow");
const SEARCH_TIMER: usize = 1;
const WORK_TIMER: usize = 2;
const EDIT_FOCUS: u32 = WM_APP + 2;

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
    wake: Option<Arc<Wake>>,
}

impl Window {
    fn create(title: &[u16]) -> io::Result<Self> {
        // SAFETY: The names are static wide strings and the class is initialized.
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
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                hCursor: cursor,
                lpszClassName: CLASS,
                ..Default::default()
            };
            if RegisterClassExW(&class) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut window = Self {
                instance,
                hwnd: null_mut(),
                wake: None,
            };
            let dpi = Dpi::new(GetDpiForSystem());
            window.hwnd = CreateWindowExW(
                0,
                CLASS,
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

impl Drop for Window {
    fn drop(&mut self) {
        if let Some(wake) = &self.wake {
            wake.detach();
        }
        // SAFETY: This thread owns the class and any surviving window. Detach the state first.
        unsafe {
            if !self.hwnd.is_null() && IsWindow(self.hwnd) != 0 {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
            UnregisterClassW(CLASS, self.instance);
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
    layout: RefCell<Option<Layout>>,
    measure: RefCell<Text>,
    pointer: Cell<Pointer>,
    tracking_mouse: Cell<bool>,
    wake: Arc<Wake>,
    revision: Cell<u64>,
    edit: SearchEdit,
    search_timer_due: Cell<Option<Instant>>,
    wheel_lines: Cell<u32>,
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
    run_window(Box::new(WinHost::new()), locale)
        .map_err(|error| io::Error::new(error.kind(), text(locale, TextKey::StartupFailed)))
}

pub fn run_window(host: Box<dyn Host>, locale: Locale) -> io::Result<()> {
    let _apartment = Apartment::enter()?;
    let theme = Theme::current();
    let mut window = Window::create(&wide(&text(locale, TextKey::AppName)))?;
    let hwnd = window.hwnd;
    let measure = Text::new().map_err(io::Error::other)?;
    let edit = SearchEdit::new(hwnd, window.instance, measure.variable_font())?;
    let wake = Arc::new(Wake::new(hwnd));
    window.wake = Some(Arc::clone(&wake));
    let worker_wake = Arc::clone(&wake);
    let app = start_worker(host, locale, Box::new(move || worker_wake.post()))?;
    let state = State {
        theme: Cell::new(theme),
        frame: Cell::new(None),
        painting: Cell::new(false),
        paint_failed: Cell::new(false),
        display_generation: Cell::new(0),
        monitor: Cell::new(null_mut()),
        controller: RefCell::new(Controller::new(app, locale)),
        layout: RefCell::new(None),
        measure: RefCell::new(measure),
        pointer: Cell::new(Pointer::default()),
        tracking_mouse: Cell::new(false),
        wake,
        revision: Cell::new(0),
        edit,
        search_timer_due: Cell::new(None),
        wheel_lines: Cell::new(wheel_lines()),
    };
    // Drop the window before the state, including on early return.
    let _window = window;
    // SAFETY: The state outlives the binding. All callbacks run on this thread.
    unsafe {
        SetLastError(0);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const state) as isize);
        let error = GetLastError();
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
    }
    // SAFETY: The HWND is live and the flag selects its nearest monitor.
    state
        .monitor
        .set(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) });
    theme.apply_window(hwnd);
    update(hwnd, &state);
    // SAFETY: The HWND is live and no state is borrowed across these callbacks.
    unsafe {
        ShowWindow(hwnd, SW_SHOWNORMAL);
        UpdateWindow(hwnd);
    }
    message_loop()
}

fn message_loop() -> io::Result<()> {
    let mut message = MSG::default();
    loop {
        // SAFETY: The buffer is writable. A null HWND reads the thread's queue.
        match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
            -1 => return Err(io::Error::last_os_error()),
            0 if message.wParam == 0 => return Ok(()),
            0 => return Err(io::Error::other("The Unhoard window failed.")),
            _ => {}
        }
        if message.message == WM_KEYDOWN && message.wParam == VK_F5 as usize {
            // SAFETY: The message belongs to this thread; the root owns its edit.
            unsafe {
                let root = GetAncestor(message.hwnd, GA_ROOT);
                SendMessageW(root, WM_KEYDOWN, message.wParam, message.lParam);
            }
            continue;
        }
        // SAFETY: The message came from GetMessageW and stays live through dispatch.
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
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
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            paint(hwnd, state);
            return 0;
        }
        WM_SIZE if wparam != SIZE_MINIMIZED as usize => {
            if let Some(state) = state {
                update(hwnd, state);
            }
        }
        WM_MOVE => {
            if let Some(state) = state {
                // SAFETY: The HWND is live and the flag selects its nearest monitor.
                let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                if state.monitor.replace(monitor) != monitor {
                    invalidate(hwnd);
                }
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
                let theme = Theme::current();
                if state.theme.replace(theme) != theme {
                    theme.apply_window(hwnd);
                    invalidate(hwnd);
                    // SAFETY: The child belongs to this window and may be invalidated.
                    unsafe { InvalidateRect(state.edit.hwnd, null(), 1) };
                }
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
            state
                .controller
                .borrow_mut()
                .refresh(RefreshTrigger::Return, Instant::now());
            update(hwnd, state);
        }
        WM_KEYDOWN
            if wparam == VK_F5 as usize
                && let Some(state) = state =>
        {
            if lparam & (1 << 30) == 0 {
                state
                    .controller
                    .borrow_mut()
                    .refresh(RefreshTrigger::Manual, Instant::now());
                update(hwnd, state);
            }
            return 0;
        }
        WM_COMMAND
            if let Some(state) = state
                && lparam as HWND == state.edit.hwnd =>
        {
            match (wparam >> 16) as u32 & 0xffff {
                EN_CHANGE => {
                    let text = state.edit.text();
                    state.controller.borrow_mut().edit(text, Instant::now());
                    arm_search(hwnd, state);
                }
                EN_SETFOCUS | EN_KILLFOCUS => {
                    state
                        .edit
                        .focused
                        .set((wparam >> 16) as u32 & 0xffff == EN_SETFOCUS);
                    // SAFETY: Reconcile visibility after the native focus change returns.
                    unsafe { PostMessageW(hwnd, EDIT_FOCUS, 0, 0) };
                }
                _ => {}
            }
            return 0;
        }
        EDIT_FOCUS if let Some(state) = state => {
            position_edit(hwnd, state, false);
            redraw(hwnd, state);
            return 0;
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
            wheel(hwnd, state, (wparam >> 16) as i16 as i32);
            return 0;
        }
        WM_DESTROY if state.is_some() => {
            // SAFETY: The main window is closing on its own message-loop thread.
            unsafe { PostQuitMessage(0) };
            return 0;
        }
        WM_NCDESTROY => {
            // SAFETY: This is the last message of the live HWND. Clear the binding before reentry.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            if let Some(state) = state {
                state.wake.detach();
                drop(state.frame.take());
            }
        }
        _ => {}
    }
    // SAFETY: These are the original arguments for this Windows message.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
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

    let theme = state.map_or_else(Theme::current, |state| state.theme.get());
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
    let compose = |graphics: &mut Graphics| {
        let model = state.controller.borrow().model.clone();
        chrome::paint(
            graphics,
            &layout,
            &model,
            key.theme,
            state.edit.shown.get(),
            state.edit.focused.get(),
            state.pointer.get(),
        )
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
}

fn drain_worker(hwnd: HWND, state: &State) {
    state.wake.begin_batch();
    let (changed, more) = state.controller.borrow_mut().events(Instant::now());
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

fn update(hwnd: HWND, state: &State) {
    if let Some(size) = client_size(hwnd) {
        let dpi = window_dpi(hwnd);
        let layout = {
            let mut controller = state.controller.borrow_mut();
            Layout::for_controller(size, dpi, &mut controller, &mut state.measure.borrow_mut())
        };
        state.layout.replace(Some(layout));
        position_edit(hwnd, state, false);
    }
    redraw(hwnd, state);
}

fn position_edit(hwnd: HWND, state: &State, focus: bool) {
    let Some(rect) = state.layout.borrow().as_ref().map(|layout| layout.edit) else {
        return;
    };
    let (field, enabled, has_text) = {
        let controller = state.controller.borrow();
        let model = &controller.model;
        (
            model.folders(),
            model.can_search(),
            !model.search_text.is_empty(),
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
    if focus && shown {
        // SAFETY: The editor is visible and belongs to this thread.
        unsafe { SetFocus(state.edit.hwnd) };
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
        if controller.model.choose {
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
            (true, false, Some(hit))
        } else if controller.model.can_search() && layout.search.contains(point) {
            (false, true, None)
        } else {
            (click_body(&mut controller, layout, point), false, None)
        }
    };
    pointer_moved(hwnd, state, point);
    state.pointer.set(Pointer {
        point: Some(point),
        pressed,
    });
    if focus_edit {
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
        {
            let mut controller = state.controller.borrow_mut();
            match hit {
                Hit::Back => controller.back(),
                Hit::Refresh | Hit::Retry => {
                    controller.refresh(RefreshTrigger::Manual, Instant::now())
                }
                Hit::Cancel => controller.cancel(),
                Hit::Drive(key) => controller.open(ScanTarget::Volume { key }),
            }
        }
        arm_search(hwnd, state);
        update(hwnd, state);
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

fn click_body(controller: &mut Controller, layout: &Layout, point: Point) -> bool {
    let model = &mut controller.model;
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
    let grid = layout.grid;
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
    if !model.previous()
        && !model.waiting_query
        && let Some(slot) = grid.slot_at(point)
        && let Some(row) = model.pages.row(slot)
    {
        let command = if !model.search_active
            && row.expandable
            && grid.arrow(grid.row(slot as u16), row).contains(point)
        {
            Command::SetOpen {
                row: row.key,
                open: !row.open,
            }
        } else {
            Command::SetCurrent(row.key)
        };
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
        if controller.model.choose {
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
        rows || volumes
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

    #[test]
    fn round_two_edit_returns_focus_to_the_parent_before_it_goes_away() {
        assert!(SearchEdit::focus_parent(true, false, true));
        assert!(SearchEdit::focus_parent(true, true, false));
        assert!(!SearchEdit::focus_parent(false, false, false));
        assert!(!SearchEdit::focus_parent(true, true, true));
    }

    #[test]
    fn round_two_edit_uses_the_same_font_family_as_directwrite() {
        for variable in [false, true] {
            let native = windows_core::PCWSTR(SearchEdit::font_face(variable));
            let drawn = crate::gfx::ui_font_family(variable);
            // SAFETY: Both are static, terminated family names.
            assert_eq!(unsafe { native.as_wide() }, unsafe { drawn.as_wide() });
        }
    }

    #[test]
    fn round_two_unbound_window_drop_detaches_the_worker_wake() {
        let wake = Arc::new(Wake::new(1usize as HWND));
        let window = Window {
            instance: null_mut(),
            hwnd: null_mut(),
            wake: Some(Arc::clone(&wake)),
        };
        assert!(wake.attached());
        drop(window);
        assert!(!wake.attached());
    }
}
