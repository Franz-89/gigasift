//! Lets a test act between two steps of this module, as another program could, or say what
//! only a server or a provider of cloud files would. Without `test-hooks` nothing here does
//! anything.

#[cfg(any(test, feature = "test-hooks"))]
pub use set::{Listed, at, forget_ids, list_as, reopen_as};
#[cfg(any(test, feature = "test-hooks"))]
pub(super) use set::{identified, listed, reached, reopened};

/// What has just been done, and nothing after it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// A folder on the way was asked what it is, and is not held yet.
    FolderAsked,
    /// A folder on the way is held.
    FolderHeld,
    /// An entry was listed, and is not opened yet.
    EntryListed,
    /// How a file is to be read has been chosen, and it is not opened to be read yet.
    ReadingChosen,
}

#[cfg(not(any(test, feature = "test-hooks")))]
mod unset {
    use std::fs::File;

    use super::Step;
    use crate::walk::{Entry, Identity};

    #[inline]
    pub fn reached(_: Step) {}

    #[inline]
    pub fn identified(identity: Option<Identity>) -> Option<Identity> {
        identity
    }

    #[inline]
    pub fn listed(_: &mut Entry) {}

    #[inline]
    pub fn reopened(file: File) -> File {
        file
    }
}
#[cfg(not(any(test, feature = "test-hooks")))]
pub(super) use unset::{identified, listed, reached, reopened};

#[cfg(any(test, feature = "test-hooks"))]
mod set {
    use std::cell::{Cell, RefCell};
    use std::ffi::{OsStr, OsString};
    use std::fs::File;

    use super::Step;
    use crate::walk::{Entry, Identity};

    /// Something to do once, at the next such step.
    type Act = (Step, Box<dyn FnOnce()>);

    thread_local! {
        static ACTS: RefCell<Vec<Act>> = const { RefCell::new(Vec::new()) };
        static LISTED: RefCell<Vec<(OsString, u32)>> = const { RefCell::new(Vec::new()) };
        static FORGOTTEN: Cell<u32> = const { Cell::new(0) };
        static REOPENED: RefCell<Option<File>> = const { RefCell::new(None) };
    }

    /// Does `act` at the next `step` this thread reaches.
    pub fn at(step: Step, act: impl FnOnce() + 'static) {
        ACTS.with_borrow_mut(|acts| acts.push((step, Box::new(act))));
    }

    /// The listings of this thread give what is called `name` these attributes too, until what
    /// is returned is dropped.
    #[must_use]
    pub fn list_as(name: impl AsRef<OsStr>, attributes: u32) -> Listed {
        LISTED.with_borrow_mut(|all| all.push((name.as_ref().to_os_string(), attributes)));
        Listed(())
    }

    pub struct Listed(());

    impl Drop for Listed {
        fn drop(&mut self) {
            LISTED.with_borrow_mut(Vec::clear);
        }
    }

    /// The next handle that is opened again is this one, as a server may answer that opens
    /// by path once more.
    pub fn reopen_as(file: File) {
        REOPENED.set(Some(file));
    }

    /// The next `count` times that something is asked who it is, it does not say.
    pub fn forget_ids(count: u32) {
        FORGOTTEN.set(count);
    }

    pub fn identified(identity: Option<Identity>) -> Option<Identity> {
        let left = FORGOTTEN.get();
        FORGOTTEN.set(left.saturating_sub(1));
        identity.filter(|_| left == 0)
    }

    pub fn reached(step: Step) {
        let act = ACTS.with_borrow_mut(|acts| {
            let next = acts.iter().position(|(at, _)| *at == step)?;
            Some(acts.remove(next).1)
        });
        if let Some(act) = act {
            act();
        }
    }

    pub fn listed(entry: &mut Entry) {
        LISTED.with_borrow(|all| {
            for (_, attributes) in all.iter().filter(|(name, _)| *name == entry.name) {
                entry.attributes |= attributes;
            }
        });
    }

    pub fn reopened(file: File) -> File {
        REOPENED.take().unwrap_or(file)
    }
}
