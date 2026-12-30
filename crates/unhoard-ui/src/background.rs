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
