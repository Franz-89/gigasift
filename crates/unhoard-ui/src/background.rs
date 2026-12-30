use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};

use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub(crate) const WORK_READY: u32 = WM_APP + 1;
pub(crate) const EVENT_BATCH: usize = 32;
const WAKING: u8 = 1;
const ARRIVED: u8 = 2;

pub(crate) struct Wake {
    window: AtomicIsize,
    flags: AtomicU8,
}

impl Wake {
    pub fn new(window: HWND) -> Self {
        Self {
            window: AtomicIsize::new(window as isize),
            flags: AtomicU8::new(0),
        }
    }

    pub fn post(&self) {
        self.flags.fetch_or(ARRIVED, Ordering::AcqRel);
        self.schedule();
    }

    fn schedule(&self) {
        if self.flags.fetch_or(WAKING, Ordering::AcqRel) & WAKING != 0 {
            return;
        }
        let hwnd = self.window.load(Ordering::Acquire) as HWND;
        // SAFETY: PostMessage takes no owned data. A closed HWND can reject the post.
        if !hwnd.is_null() && unsafe { PostMessageW(hwnd, WORK_READY, 0, 0) } == 0 {
            self.flags.fetch_and(!WAKING, Ordering::AcqRel);
        }
    }

    pub fn begin_batch(&self) {
        self.flags.fetch_and(!ARRIVED, Ordering::AcqRel);
    }

    pub fn finish_batch(&self) {
        if self.flags.fetch_and(!WAKING, Ordering::AcqRel) & ARRIVED != 0 {
            self.schedule();
        }
    }

    pub fn detach(&self) {
        self.window.store(0, Ordering::Release);
    }

    #[cfg(test)]
    pub fn attached(&self) -> bool {
        self.window.load(Ordering::Acquire) != 0
    }
}

use std::{
    io,
    sync::{Arc, atomic::AtomicU64, mpsc},
    thread,
};
use unhoard_app::{PathAction, text::TextKey};
use unhoard_win::shell;

pub(crate) struct ShellRequest {
    pub session: u64,
    pub parts: Vec<Vec<u8>>,
    pub folder: bool,
    pub action: PathAction,
}

pub(crate) struct ShellService {
    inbox: mpsc::Sender<ShellRequest>,
    pub outcomes: mpsc::Receiver<(u64, Result<(), TextKey>)>,
    session: Arc<AtomicU64>,
}

impl ShellService {
    pub fn start(wake: Arc<Wake>) -> io::Result<Self> {
        let (inbox, requests) = mpsc::channel::<ShellRequest>();
        let (outbox, outcomes) = mpsc::channel();
        let session = Arc::new(AtomicU64::new(0));
        let live = Arc::clone(&session);
        thread::Builder::new()
            .name("unhoard-shell".into())
            .spawn(move || {
                for request in requests {
                    if request.session != live.load(Ordering::Acquire) {
                        continue;
                    }
                    let (result, key) = match request.action {
                        PathAction::OpenInExplorer => (
                            shell::open_in_explorer(&request.parts, request.folder),
                            TextKey::OpenInExplorerFailed,
                        ),
                        PathAction::Copy => {
                            (shell::copy_path(&request.parts), TextKey::CopyPathFailed)
                        }
                    };
                    if outbox
                        .send((request.session, result.map_err(|_| key)))
                        .is_ok()
                    {
                        wake.post();
                    }
                }
            })?;
        Ok(Self {
            inbox,
            outcomes,
            session,
        })
    }

    pub fn session(&self, session: u64) {
        self.session.store(session, Ordering::Release);
    }

    pub fn send(&self, request: ShellRequest) -> Option<TextKey> {
        if request.session != self.session.load(Ordering::Acquire) {
            return None;
        }
        self.inbox
            .send(request)
            .err()
            .map(|error| match error.0.action {
                PathAction::OpenInExplorer => TextKey::OpenInExplorerFailed,
                PathAction::Copy => TextKey::CopyPathFailed,
            })
    }
}
