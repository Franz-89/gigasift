use crate::{
    gfx::{Graphics, PixelRect},
    metrics::{self as m, Dpi},
    theme::Theme,
};
use std::{
    cell::Cell,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{null, null_mut},
};
use windows::Win32::Foundation::HWND as GraphicsWindow;
use windows_sys::{
    Win32::{
        Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SetLastError, WPARAM},
        Graphics::Gdi::{
            BeginPaint, DC_BRUSH, EndPaint, FillRect, GetStockObject, HDC, HMONITOR,
            InvalidateRect, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, PAINTSTRUCT,
            SetDCBrushColor, UpdateWindow,
        },
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::{GetDpiForSystem, GetDpiForWindow},
            WindowsAndMessaging::*,
        },
    },
    core::PCWSTR,
    w,
};

const CLASS: PCWSTR = w!("Unhoard.MainWindow");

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
}

impl Window {
    fn create() -> io::Result<Self> {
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
            };
            let dpi = Dpi::new(GetDpiForSystem());
            window.hwnd = CreateWindowExW(
                0,
                CLASS,
                w!("Unhoard"),
                WS_OVERLAPPEDWINDOW,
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FrameKey {
    size: (u32, u32),
    dpi: Dpi,
    monitor: HMONITOR,
    display_generation: u64,
    theme: Theme,
}

struct Frame {
    key: FrameKey,
    graphics: Graphics,
}

pub fn run() -> io::Result<()> {
    let _apartment = Apartment::enter()?;
    let theme = Theme::current();
    let state = State {
        theme: Cell::new(theme),
        frame: Cell::new(None),
        painting: Cell::new(false),
        paint_failed: Cell::new(false),
        display_generation: Cell::new(0),
        monitor: Cell::new(null_mut()),
    };
    let window = Window::create()?;
    let hwnd = window.hwnd;
    // SAFETY: The state outlives the HWND binding. All callbacks run on this thread.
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
        WM_SIZE if wparam != SIZE_MINIMIZED as usize => invalidate(hwnd),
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
            invalidate(hwnd);
            return 0;
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
            if let Some(state) = state {
                let theme = Theme::current();
                if state.theme.replace(theme) != theme {
                    theme.apply_window(hwnd);
                    invalidate(hwnd);
                }
            }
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
    let mut rect = RECT::default();
    // SAFETY: The HWND is the paint window and the client-rect output is writable.
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 || rect.right <= 0 || rect.bottom <= 0 {
        return None;
    }
    let key = FrameKey {
        size: (rect.right as u32, rect.bottom as u32),
        dpi: window_dpi(hwnd),
        // SAFETY: The HWND is live and the flag selects its nearest monitor.
        monitor: unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) },
        display_generation: state.display_generation.get(),
        theme: state.theme.get(),
    };
    // Own the frame locally while drawing so callbacks never see a borrowed frame.
    if let Some(mut old) = state.frame.take()
        && old.key.monitor == key.monitor
        && old.key.display_generation == key.display_generation
    {
        let result = (|| {
            if old.key != key {
                old.graphics.resize(key.size, key.dpi)?;
                old.graphics.compose(key.theme)?;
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
    graphics.compose(key.theme).ok()?;
    graphics.present(dc, damage).ok()?;
    Some(Frame { key, graphics })
}
