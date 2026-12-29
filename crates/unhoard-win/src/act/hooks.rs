//! Lets a test act between two steps of this module, as another program could, or say what
//! only a server or a provider of cloud files would. Without `test-hooks` nothing here does
//! anything.

#[cfg(any(test, feature = "test-hooks"))]
pub use set::{
    Frozen, Listed, Muted, NoJournal, OldDisk, Refused, at, forget, forget_ids, freeze_clock,
    list_as, misreport, mute_shell, no_journal, old_disk, refuse, refuse_with, refused_places,
    reopen_as, use_the_bin,
};
#[cfg(any(test, feature = "test-hooks"))]
pub(super) use set::{
    asked, clock, identified, journaled, knows_flags, listed, may_use_the_bin, muted, reached,
    refused_place, reopened,
};

/// What has just been done, and nothing after it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// A folder on the way was asked what it is, and is not held yet.
    FolderAsked,
    /// A folder on the way is held.
    FolderHeld,
    /// An entry was listed, and is not opened yet.
    EntryListed,
    /// All that was in a folder was dealt with and nothing stays, and the folder is still there.
    FolderEmptied,
    /// A file is no longer read-only, and is not marked for deletion yet.
    ReadOnlyLifted,
    /// How a file is to be read has been chosen, and it is not opened to be read yet.
    ReadingChosen,
    /// An item told its path, and the folders in it are not held yet.
    PathTold,
    /// The path that an item told does not lead to it, or did not stay, and is not gone by.
    PlaceRefused,
    /// What is in the Bin was listed, and no card is read yet.
    BinListed,
    /// The Bin of the volume is not all there, and Windows is about to be asked for it.
    BinMissing,
    /// Windows says that it made the Bin, but the folder of the user is not there.
    BinHalfMade,
    /// Somebody else was found to be moving an item to the Bin, and is about to be waited for.
    /// Nothing of the own item was asked yet.
    TurnAwaited,
    /// An item that is to go to the Bin is held, and nobody else can write to it.
    ItemHeld,
    /// An item was found fit for the Bin, and nothing was written for it yet.
    ItemCounted,
    /// The card of an item was made, and nothing is written in it yet.
    CardMade,
    /// The card of an item is in the Bin, and the item is not yet.
    CardWritten,
    /// A move to the Bin was answered with an error, not that the name is taken, and the item is
    /// about to be asked where it is.
    MoveRefused,
    /// Whoever wrote an archive has closed it, and nobody holds it alone yet.
    WriterClosed,
    /// What stands for an original was asked what it is, and is not held yet.
    KindAsked,
    /// The folder of the log is held, and nothing in it has been looked at.
    LogFolderHeld,
    /// A file of a copy was put with those of its size.
    CopySorted,
    /// What an item in a changed folder needs of a copy was noted.
    NeedNoted,
}

/// What Windows can be made to refuse, as a server that is gone or a filter would.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    /// Marking for deletion, in whatever way.
    Mark,
    /// Making a file read-only again.
    ReadOnlyAgain,
    /// Taking the mark for deletion back.
    Unmark,
    /// Writing the card of an item.
    Write,
    /// Moving an item to the Bin.
    Move,
    /// Writing over the card of an item that was not moved.
    Blank,
}

#[cfg(not(any(test, feature = "test-hooks")))]
mod unset {
    use std::fs::File;
    use std::io;
    use std::time::Duration;

    use super::{Change, Step};
    use crate::walk::{Entry, Identity};

    #[inline]
    pub fn reached(_: Step) {}

    #[inline]
    pub fn identified(identity: Option<Identity>) -> Option<Identity> {
        identity
    }

    #[inline]
    pub fn clock(real: i64) -> i64 {
        real
    }

    #[inline]
    pub fn refused_place(_: Option<&[u16]>) {
        reached(Step::PlaceRefused);
    }

    #[inline]
    pub fn knows_flags() -> bool {
        true
    }

    #[inline]
    pub fn may_use_the_bin() -> bool {
        true
    }

    #[inline]
    pub fn muted() -> Option<Duration> {
        None
    }

    #[inline]
    pub fn journaled(entry: i64) -> i64 {
        entry
    }

    #[inline]
    pub fn asked(_: Change, ask: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        ask()
    }

    #[inline]
    pub fn listed(_: &mut Entry) {}

    #[inline]
    pub fn reopened(file: File) -> File {
        file
    }
}
#[cfg(not(any(test, feature = "test-hooks")))]
pub(super) use unset::{
    asked, clock, identified, journaled, knows_flags, listed, may_use_the_bin, muted, reached,
    refused_place, reopened,
};

#[cfg(any(test, feature = "test-hooks"))]
mod set {
    use std::cell::{Cell, RefCell};
    use std::ffi::{OsStr, OsString};
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::ERROR_GEN_FAILURE;

    use super::{Change, Step};
    use crate::walk::{Entry, Identity};

    /// Something to do once, at the next such step.
    type Act = (Step, Box<dyn FnOnce()>);

    struct Refusal {
        change: Change,
        /// How many times are left.
        times: u32,
        error: u32,
        /// Windows is asked all the same.
        carried_out: bool,
    }

    thread_local! {
        static ACTS: RefCell<Vec<Act>> = const { RefCell::new(Vec::new()) };
        static LISTED: RefCell<Vec<(OsString, u32)>> = const { RefCell::new(Vec::new()) };
        static REAL_BIN: Cell<bool> = const { Cell::new(false) };
        static OLD_DISK: Cell<bool> = const { Cell::new(false) };
        static MUTED: Cell<Option<Duration>> = const { Cell::new(None) };
        static NO_JOURNAL: Cell<bool> = const { Cell::new(false) };
        static CLOCK: Cell<Option<i64>> = const { Cell::new(None) };
        static PLACES: RefCell<Vec<Option<OsString>>> = const { RefCell::new(Vec::new()) };
        static REFUSED: RefCell<Vec<Refusal>> = const { RefCell::new(Vec::new()) };
        static FORGOTTEN: Cell<u32> = const { Cell::new(0) };
        static REOPENED: RefCell<Option<File>> = const { RefCell::new(None) };
    }

    /// Does `act` at the next `step` this thread reaches.
    pub fn at(step: Step, act: impl FnOnce() + 'static) {
        ACTS.with_borrow_mut(|acts| acts.push((step, Box::new(act))));
    }

    /// Drops what waits for the next `step`. Tells whether anything did, and so was not reached.
    pub fn forget(step: Step) -> bool {
        ACTS.with_borrow_mut(|acts| {
            let all = acts.len();
            acts.retain(|(at, _)| *at != step);
            acts.len() < all
        })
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

    /// Lets this thread put items in the Bin of the disk they are on. Without this no test does, not
    /// even one that expects a refusal and does not get it.
    pub fn use_the_bin() {
        REAL_BIN.set(true);
    }

    pub fn may_use_the_bin() -> bool {
        REAL_BIN.get()
    }

    /// The Shell gives this thread no answer and is not even asked, and `patience` is how long the
    /// thread waits for one, until what is returned is dropped.
    #[must_use]
    pub fn mute_shell(patience: Duration) -> Muted {
        MUTED.set(Some(patience));
        Muted(())
    }

    pub struct Muted(());

    impl Drop for Muted {
        fn drop(&mut self) {
            MUTED.set(None);
        }
    }

    pub fn muted() -> Option<Duration> {
        MUTED.get()
    }

    /// To this thread every disk is one that cannot delete with flags, as FAT is, until what is
    /// returned is dropped.
    #[must_use]
    pub fn old_disk() -> OldDisk {
        OLD_DISK.set(true);
        OldDisk(())
    }

    pub struct OldDisk(());

    impl Drop for OldDisk {
        fn drop(&mut self) {
            OLD_DISK.set(false);
        }
    }

    pub fn knows_flags() -> bool {
        !OLD_DISK.get()
    }

    /// To this thread no volume has a journal, until what is returned is dropped.
    #[must_use]
    pub fn no_journal() -> NoJournal {
        NO_JOURNAL.set(true);
        NoJournal(())
    }

    pub struct NoJournal(());

    impl Drop for NoJournal {
        fn drop(&mut self) {
            NO_JOURNAL.set(false);
        }
    }

    /// To this thread it is `time`, as Windows counts, until what is returned is dropped.
    #[must_use]
    pub fn freeze_clock(time: i64) -> Frozen {
        CLOCK.set(Some(time));
        Frozen(())
    }

    pub struct Frozen(());

    impl Drop for Frozen {
        fn drop(&mut self) {
            CLOCK.set(None);
        }
    }

    pub fn clock(real: i64) -> i64 {
        CLOCK.get().unwrap_or(real)
    }

    /// The paths that this thread was told and did not go by since the last call, `None` where
    /// Windows told no path with a letter.
    pub fn refused_places() -> Vec<Option<OsString>> {
        PLACES.take()
    }

    pub fn refused_place(told: Option<&[u16]>) {
        PLACES.with_borrow_mut(|places| places.push(told.map(OsString::from_wide)));
        reached(Step::PlaceRefused);
    }

    pub fn journaled(entry: i64) -> i64 {
        if NO_JOURNAL.get() { 0 } else { entry }
    }

    /// The next `times` that this thread asks Windows for `change`, it fails without being
    /// asked, until what is returned is dropped.
    #[must_use]
    pub fn refuse(change: Change, times: u32) -> Refused {
        refusal(change, times, ERROR_GEN_FAILURE, false)
    }

    /// [`refuse`], with an error of Windows of one's choice.
    #[must_use]
    pub fn refuse_with(change: Change, times: u32, error: u32) -> Refused {
        refusal(change, times, error, false)
    }

    /// The next `times` that this thread asks Windows for `change`, that is done and yet answered
    /// with `error`, until what is returned is dropped.
    #[must_use]
    pub fn misreport(change: Change, times: u32, error: u32) -> Refused {
        refusal(change, times, error, true)
    }

    fn refusal(change: Change, times: u32, error: u32, carried_out: bool) -> Refused {
        REFUSED.with_borrow_mut(|all| {
            all.push(Refusal {
                change,
                times,
                error,
                carried_out,
            });
        });
        Refused(change)
    }

    pub struct Refused(Change);

    impl Drop for Refused {
        fn drop(&mut self) {
            REFUSED.with_borrow_mut(|all| all.retain(|refusal| refusal.change != self.0));
        }
    }

    pub fn asked(change: Change, ask: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let refused = REFUSED.with_borrow_mut(|all| {
            let mut left = all.iter_mut().filter(|refusal| refusal.times > 0);
            let refusal = left.find(|refusal| refusal.change == change)?;
            refusal.times -= 1;
            Some((refusal.error, refusal.carried_out))
        });
        let Some((error, carried_out)) = refused else {
            return ask();
        };
        if carried_out {
            ask()?;
        }
        Err(io::Error::from_raw_os_error(error as i32))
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
