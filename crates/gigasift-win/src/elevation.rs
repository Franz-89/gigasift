//! The UI's per-user instance and administrator restart.

use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, ERROR_CANCELLED, GetLastError, HWND, SetLastError},
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        Threading::CreateMutexW,
    },
    UI::{
        Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::{
            AllowSetForegroundWindow, FindWindowExW, GetWindowThreadProcessId, PostMessageW,
            RegisterWindowMessageW, SW_SHOWNORMAL,
        },
    },
};
use windows_sys::w;

use crate::store::current_user;

const RESTART: &str = "--restarted-from";
const TIMEOUT: Duration = Duration::from_secs(8);
const POLL: Duration = Duration::from_millis(25);

pub struct Instance {
    _mutex: Option<OwnedHandle>,
    class: Vec<u16>,
}

impl Instance {
    pub fn window_class(&self) -> &[u16] {
        &self.class
    }
}

pub fn restarted_from(args: impl IntoIterator<Item = OsString>) -> Option<u32> {
    let mut args = args.into_iter();
    let (Some(flag), Some(value), None) = (args.next(), args.next(), args.next()) else {
        return None;
    };
    let digits = value.to_str()?;
    if flag != RESTART || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let pid = digits.parse().ok()?;
    (pid != 0).then_some(pid)
}

/// Run before creating the window. A secondary launch has no window to run.
pub fn start_instance(restarted_from: Option<u32>) -> io::Result<Option<Instance>> {
    let sid = current_user()?;
    let name = wide(&format!("Local\\Gigasift.Instance.{sid}"));
    let class = wide(&format!("Gigasift.MainWindow.{sid}"));
    let mut desktop = Desktop {
        name: &name,
        class: &class,
        activation: activation_message(),
        started: Instant::now(),
    };
    let Startup::Open(mutex) = start(&mut desktop, restarted_from) else {
        return Ok(None);
    };
    Ok(Some(Instance {
        _mutex: mutex,
        class,
    }))
}

enum Startup<M> {
    Open(Option<M>),
    Activated,
}

trait StartupIo {
    type Mutex;
    type Window;

    fn create_mutex(&mut self) -> (Option<Self::Mutex>, u32);
    fn windows(&self) -> impl Iterator<Item = (Self::Window, u32)>;
    fn activate(&mut self, window: Self::Window, pid: u32) -> bool;
    fn elapsed(&self) -> Duration;
    fn sleep(&mut self, duration: Duration);
}

fn start<I: StartupIo>(desktop: &mut I, restarted_from: Option<u32>) -> Startup<I::Mutex> {
    while desktop.elapsed() < TIMEOUT {
        match desktop.create_mutex() {
            (Some(handle), ERROR_ALREADY_EXISTS) => drop(handle),
            (Some(handle), _) => return Startup::Open(Some(handle)),
            // An elevated owner can deny access. Other creation errors also use the fallback.
            (None, _) => {}
        }
        let peer = desktop
            .windows()
            .take_while(|_| desktop.elapsed() < TIMEOUT)
            .find(|&(_, pid)| pid != 0 && Some(pid) != restarted_from);
        if let Some((window, pid)) = peer
            && desktop.activate(window, pid)
        {
            return Startup::Activated;
        }
        let remaining = TIMEOUT.saturating_sub(desktop.elapsed());
        if !remaining.is_zero() {
            desktop.sleep(POLL.min(remaining));
        }
    }
    Startup::Open(None)
}

struct Desktop<'a> {
    name: &'a [u16],
    class: &'a [u16],
    activation: u32,
    started: Instant,
}

impl StartupIo for Desktop<'_> {
    type Mutex = OwnedHandle;
    type Window = HWND;

    fn create_mutex(&mut self) -> (Option<OwnedHandle>, u32) {
        // SAFETY: The name is terminated. Null attributes use default security.
        let (handle, error) = unsafe {
            SetLastError(0);
            let handle = CreateMutexW(null(), 0, self.name.as_ptr());
            (handle, GetLastError())
        };
        // SAFETY: Every non-null handle is owned by this call, even if the mutex existed.
        let handle = (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) });
        (handle, error)
    }

    fn windows(&self) -> impl Iterator<Item = (HWND, u32)> {
        let mut after = null_mut();
        std::iter::from_fn(move || {
            // SAFETY: The class is terminated, and a null title avoids sending a message.
            after = unsafe { FindWindowExW(null_mut(), after, self.class.as_ptr(), null()) };
            if after.is_null() {
                return None;
            }
            let mut pid = 0;
            // SAFETY: The PID output is writable. Windows validates the HWND.
            unsafe { GetWindowThreadProcessId(after, &mut pid) };
            Some((after, pid))
        })
    }

    fn activate(&mut self, window: HWND, pid: u32) -> bool {
        // SAFETY: The PID came from the window and the registered message carries no data.
        self.activation != 0
            && unsafe {
                AllowSetForegroundWindow(pid);
                PostMessageW(window, self.activation, 0, 0) != 0
            }
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    fn sleep(&mut self, duration: Duration) {
        thread::sleep(duration);
    }
}

pub fn activation_message() -> u32 {
    // SAFETY: The message name is a static, terminated string.
    unsafe { RegisterWindowMessageW(w!("Gigasift.ActivateInstance")) }
}

pub struct RestartArgs {
    owner: isize,
}

impl RestartArgs {
    pub fn new(owner: HWND) -> Self {
        Self {
            owner: owner as isize,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartResult {
    Started,
    Cancelled,
}

pub type RestartError = io::Error;

/// Runs on the service thread while the owner keeps pumping messages.
pub fn restart_elevated(args: RestartArgs) -> Result<RestartResult, RestartError> {
    let image = std::env::current_exe()?;
    if !image.is_absolute() {
        return Err(io::Error::other("The running image has no full path."));
    }
    let path: Vec<_> = image.as_os_str().encode_wide().chain([0]).collect();
    let parameters = restart_parameters(std::process::id());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: args.owner as HWND,
        lpVerb: w!("runas"),
        lpFile: path.as_ptr(),
        lpParameters: parameters.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: This initializes COM only on the service thread. The reserved pointer is null.
    let status = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    windows::core::HRESULT(status)
        .ok()
        .map_err(io::Error::other)?;
    // SAFETY: The structure and its terminated strings live through the shell call.
    let started = unsafe { ShellExecuteExW(&mut info) } != 0;
    let error = (!started).then(io::Error::last_os_error);
    // SAFETY: This balances the successful call to CoInitializeEx on this thread.
    unsafe { CoUninitialize() };
    match error {
        None => Ok(RestartResult::Started),
        Some(error) if error.raw_os_error() == Some(ERROR_CANCELLED as i32) => {
            Ok(RestartResult::Cancelled)
        }
        Some(error) => Err(error),
    }
}

fn restart_parameters(pid: u32) -> Vec<u16> {
    wide(&format!("{RESTART} {pid}"))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, os::windows::ffi::OsStringExt, rc::Rc};
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    #[derive(Default)]
    struct Fake {
        time: Duration,
        free_at: Option<Duration>,
        mutex_error: u32,
        probes: usize,
        handles: Rc<Cell<usize>>,
        windows: Vec<u32>,
        posted: Vec<u32>,
        refuse_first: bool,
    }

    impl Fake {
        fn with_windows(windows: &[u32]) -> Self {
            Self {
                windows: windows.to_vec(),
                ..Self::default()
            }
        }
    }

    struct Mutex(Rc<Cell<usize>>);
    impl Drop for Mutex {
        fn drop(&mut self) {
            self.0.set(0);
        }
    }

    impl StartupIo for Fake {
        type Mutex = Mutex;
        type Window = usize;

        fn create_mutex(&mut self) -> (Option<Mutex>, u32) {
            assert_eq!(self.handles.get(), 0);
            self.probes += 1;
            if self.mutex_error != 0 {
                return (None, self.mutex_error);
            }
            self.handles.set(1);
            let error = if self.free_at.is_some_and(|time| self.time >= time) {
                0
            } else {
                ERROR_ALREADY_EXISTS
            };
            (Some(Mutex(Rc::clone(&self.handles))), error)
        }

        fn windows(&self) -> impl Iterator<Item = (usize, u32)> {
            assert_eq!(self.handles.get(), 0);
            self.windows.iter().copied().enumerate()
        }

        fn activate(&mut self, window: usize, pid: u32) -> bool {
            assert_eq!(self.windows[window], pid);
            self.posted.push(pid);
            !self.refuse_first || self.posted.len() > 1
        }

        fn elapsed(&self) -> Duration {
            self.time
        }

        fn sleep(&mut self, duration: Duration) {
            assert_eq!(duration, Duration::from_millis(25));
            self.time += duration;
        }
    }

    #[test]
    fn new_mutex_opens_at_once() {
        let mut desktop = Fake::with_windows(&[42]);
        desktop.free_at = Some(Duration::ZERO);
        let startup = start(&mut desktop, None);
        assert!(matches!(startup, Startup::Open(Some(_))));
        assert_eq!(desktop.handles.get(), 1);
        assert_eq!((desktop.probes, desktop.time), (1, Duration::ZERO));
        assert!(desktop.posted.is_empty());
    }

    #[test]
    fn held_mutex_activates_once_without_opening_a_window() {
        let mut desktop = Fake::with_windows(&[42]);
        assert!(matches!(start(&mut desktop, None), Startup::Activated));
        assert_eq!(desktop.posted, [42]);
        assert_eq!(desktop.probes, 1);
    }

    #[test]
    fn the_old_window_is_skipped_until_the_mutex_is_free() {
        let mut desktop = Fake::with_windows(&[42]);
        desktop.free_at = Some(POLL * 2);
        assert!(matches!(
            start(&mut desktop, Some(42)),
            Startup::Open(Some(_))
        ));
        assert_eq!((desktop.probes, desktop.time), (3, POLL * 2));
        assert!(desktop.posted.is_empty());
    }

    #[test]
    fn a_refused_post_is_retried() {
        let mut desktop = Fake::with_windows(&[42, 43]);
        desktop.refuse_first = true;
        assert!(matches!(start(&mut desktop, Some(42)), Startup::Activated));
        assert_eq!(desktop.posted, [43, 43]);
        assert_eq!((desktop.probes, desktop.time), (2, POLL));
    }

    #[test]
    fn silence_for_eight_seconds_opens_without_a_mutex() {
        let mut desktop = Fake::default();
        assert!(matches!(start(&mut desktop, None), Startup::Open(None)));
        assert_eq!(desktop.time, Duration::from_secs(8));
        assert_eq!(desktop.probes, 320);
        assert!(desktop.posted.is_empty());
    }

    #[test]
    fn access_denied_counts_as_held() {
        let mut desktop = Fake::with_windows(&[42]);
        desktop.mutex_error = ERROR_ACCESS_DENIED;
        assert!(matches!(start(&mut desktop, None), Startup::Activated));
        assert_eq!(desktop.posted, [42]);
        assert_eq!(desktop.time, Duration::ZERO);
    }

    #[test]
    fn malformed_restart_arguments_are_ignored() {
        fn parse(args: &[&str]) -> Option<u32> {
            restarted_from(args.iter().map(OsString::from))
        }
        assert_eq!(parse(&["--restarted-from", "42"]), Some(42));
        for args in [
            &[][..],
            &["--restarted-from"],
            &["--restart-from", "42"],
            &["--restarted-from", "42", "extra"],
            &["--restarted-from", ""],
            &["--restarted-from", "0"],
            &["--restarted-from", "+42"],
            &["--restarted-from", " 42"],
            &["--restarted-from", "4294967296"],
            &["--restarted-from", "42:123:S-1-5-21-1"],
        ] {
            assert_eq!(parse(args), None, "{args:?}");
        }
        assert_eq!(
            restarted_from([RESTART.into(), OsString::from_wide(&[0xD800])]),
            None
        );
    }

    #[test]
    fn restart_sets_the_exact_command_line_parameters() {
        let expected: Vec<_> = "--restarted-from 4294967295\0".encode_utf16().collect();
        assert_eq!(restart_parameters(u32::MAX), expected);
    }
}
