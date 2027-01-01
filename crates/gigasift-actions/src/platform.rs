//! What the actions need from the system, to be implemented once for each.
//!
//! Whoever implements [`Platform`] decides what can be lost: the rest of the
//! crate trusts every answer. When the system does not let an implementation be
//! sure, it must answer with an error or a refusal.

use std::ops::ControlFlow;

/// The disk and the Bin of one system.
///
/// For each item the calls are all on the same `Held`, which may be dropped after
/// any of them:
///
/// - to move it to the Bin: [`open`](Self::open), [`state`](Self::state), for a
///   folder one full [`contents`](Self::contents),
///   [`bin_accepts`](Self::bin_accepts) and [`recycle`](Self::recycle);
/// - to delete it for good: [`open`](Self::open), [`state`](Self::state), for a
///   folder one full [`contents`](Self::contents), and [`delete`](Self::delete);
/// - to delete from the Bin what was moved there:
///   [`open_recycled`](Self::open_recycled) and then the same as the line above.
pub trait Platform {
    /// An opened item. What is checked through it is what is acted on: until it
    /// is dropped or acted on, the folders around it cannot be renamed or
    /// exchanged. Where the system acts by path, the item itself can still be,
    /// and [`recycle`](Self::recycle) checks that it moved the item held.
    type Held;
    /// Finds again, with certainty, one item this operation put in the Bin.
    type Receipt;

    /// Whether this id, found in the tree or read from the disk, is the one the
    /// disk gives the item and keeps giving it, in the Bin too. Some scans
    /// number the folders themselves, and the files too where the disk has no
    /// suitable ids. Ids are compared only when this is true.
    fn lasting_id(&self, file_id: u64) -> bool;

    /// Opens the item at a path: the names of [`Tree::path`], the root first.
    ///
    /// No link is followed in any component below the root. A link as the last
    /// component is opened itself, never its target; a link or a file where a
    /// folder should be means nothing is at the path: [`Failure::Missing`].
    ///
    /// The names are bytes from a scan, maybe a saved and altered one. Every
    /// component below the root must equal the name on the disk exactly, case
    /// included. So whatever the system would read as more than one name or as
    /// another one must be refused: `..`, and on Windows `\`, short names like
    /// `NAME~1`, trailing dots or spaces, names of streams.
    ///
    /// The root must still be the volume or folder that was scanned: where ids
    /// are not lasting, nothing else would notice another disk in its place.
    ///
    /// A refused name and a changed root are [`Failure::Other`], not
    /// [`Failure::Missing`]: something may well be there.
    ///
    /// Opening must not download what is only in the cloud.
    ///
    /// [`Tree::path`]: gigasift_core::tree::Tree::path
    fn open(&self, path: &[&[u8]]) -> Result<Self::Held, Failure>;

    /// What the opened item is now. The values are read from the item itself,
    /// not from the listing of its folder, which some file systems leave out of
    /// date for files with several names or open for writing.
    fn state(&self, held: &Self::Held) -> Result<State, Failure>;

    /// Lists everything below an opened folder, each entry once and a folder
    /// before what it holds. It never goes through a link, which is listed as
    /// itself, and never opens what is only in the cloud.
    ///
    /// [`Entry::folder`] counts the entries of this call: n is the n-th one
    /// given to `visit`.
    ///
    /// It fails if anything cannot be listed: a partial list must never look
    /// complete. When `visit` returns [`ControlFlow::Break`], the listing ends
    /// there and the call succeeds.
    ///
    /// The states may come from the listings themselves. A write that these do
    /// not show yet, as to a file with several names or one still open, then goes
    /// unnoticed, and the file moves to the Bin with its folder.
    fn contents(
        &self,
        held: &Self::Held,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure>;

    /// Whether the Bin would take the item, whose content is `size`.
    ///
    /// It must refuse whenever the system would delete for good instead, or
    /// would drop older entries of the Bin to make room. Room is judged with a
    /// margin, as something else may be filling the Bin. What is only in the
    /// cloud, the item or anything in it, is refused with [`NoBin::CloudOnly`]
    /// unless it surely ends up in the Bin of this disk. If any of this cannot
    /// be told, the answer is [`NoBin::Unknown`].
    fn bin_accepts(&self, held: &Self::Held, size: &Size) -> Result<(), NoBin>;

    /// Moves the opened item to the Bin: the whole of it or nothing.
    ///
    /// It never deletes for good, neither the item nor older entries of the
    /// Bin, whatever changed since [`bin_accepts`](Self::bin_accepts): it then
    /// returns [`RecycleError::NoBin`], under the same rules, those for what is
    /// only in the cloud included. It never forces a file in use.
    ///
    /// Where the system can only act on a path, the item itself cannot be kept
    /// from being renamed, as the move is a rename. The folders around it are
    /// then held, the time between the last check and the move is kept as short
    /// as possible, and what arrived in the Bin is checked to be the item held:
    /// if it is not, it is put back and an error returned.
    ///
    /// What is added to a folder after its content was listed goes to the Bin
    /// with it: where the system can hold the content still, it should.
    ///
    /// The receipt is `None` unless that very item can be found in the Bin
    /// again.
    fn recycle(&self, held: Self::Held) -> Result<Option<Self::Receipt>, RecycleError>;

    /// Opens the very entry of the Bin that [`recycle`](Self::recycle) gave this
    /// receipt for: that one or an error. Never another with the same name, nor a
    /// later one for the same original place. [`Failure::Missing`] means it is
    /// no longer in the Bin, restored or deleted: a Bin or a volume that cannot
    /// be reached is [`Failure::Other`].
    ///
    /// No link is followed: the entry is opened itself, as for
    /// [`open`](Self::open), and the `Held` is used in the same way.
    fn open_recycled(&self, receipt: &Self::Receipt) -> Result<Self::Held, Failure>;

    /// Deletes the opened item for good. Nothing brings it back.
    ///
    /// A file or link is deleted itself, and `approve` is not called: what
    /// [`state`](Self::state) answered is all that was checked. From then on
    /// nobody must be able to write to it, or, where the system cannot keep
    /// them from it, it must be read again right before: if it changed, the
    /// answer is [`Failure::Other`] and nothing is deleted.
    ///
    /// For a folder, `approve` is called for each entry below it, a folder before
    /// what it holds, right before acting on that entry. The state is read from
    /// the entry itself, opened, never from a listing of its folder; the action
    /// is then on that same opened entry, not on whatever has its name by then.
    /// [`Entry::folder`] counts the calls of `approve` in this deletion: 0 is the
    /// opened folder, n the folder given to the n-th call, refused or not.
    ///
    /// When `approve` returns `false` the entry stays with all it holds, which is
    /// not visited, and so do the folders around it. The opened item itself is
    /// not given to `approve`: it goes only once nothing is left in it. A folder
    /// is never removed by a call that takes its content with it, so that what
    /// appears in it meanwhile stays.
    ///
    /// It never goes through a link: the link itself is deleted. It never forces
    /// a file in use. After an error on one entry it goes on with the others. An
    /// entry whose state cannot be read is not given to `approve` and has no
    /// number; it stays, and counts in `left` with all it holds.
    ///
    /// The read-only attribute does not stop it, as the user confirmed the
    /// deletion. The attribute belongs to the file, not to one of its names:
    /// where the system can delete while ignoring it, as recent Windows can with
    /// a flag of the deletion by handle, it must not be changed. Otherwise it is
    /// lifted on the opened entry right before, and put back if the deletion
    /// fails or the file keeps other names.
    /// Where the system can keep the content of an entry from being written to
    /// between the reading of its state and its deletion, it should. What is
    /// only in the cloud is not downloaded.
    ///
    /// The Bin may keep a record beside the content of an entry, such as its
    /// original place. For an item of the Bin the record goes last, only once
    /// the content is entirely gone, and stays on [`Deletion::Partial`] or on an
    /// error. If only the record cannot be removed, the answer is
    /// [`Deletion::Whole`].
    ///
    /// [`Deletion::Whole`] only if nothing is left: never when something could
    /// not be listed or counted, as what it holds is then unknown. An error
    /// means that nothing was deleted, as far as can be told; if anything was,
    /// the answer is [`Deletion::Partial`].
    fn delete(
        &self,
        held: Self::Held,
        approve: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure>;
}

/// How far a deletion went.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Deletion {
    Whole,
    Partial {
        /// Files, folders and links left, the item included. A minimum when
        /// something cannot be listed or counted.
        left: u64,
    },
}

/// What an item is on the disk. The id, kind, size and date must be those the
/// scanner of the volume would report, or nothing will match.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct State {
    pub file_id: u64,
    pub kind: Kind,
    /// Logical size in bytes. Every name of a file gives its full size.
    pub logical: u64,
    /// Unix seconds; `i64::MIN` if unknown.
    pub modified: i64,
    /// The content, or part of it, is not on this disk now, and reading it
    /// would download it.
    ///
    /// This is not the scan's [`Flags::CLOUD`](gigasift_core::record::Flags),
    /// which a scanner also sets where it cannot tell that all is here, and
    /// which may have been true only when the scan was made. So a file that
    /// was local and no longer is counts as changed only if the scan had not
    /// flagged it; otherwise [`Platform::bin_accepts`] is what stops it. For a
    /// deletion for good `bin_accepts` is not asked: there the warning in the
    /// reviewed plan is what the user relies on.
    pub cloud: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    File,
    Directory,
    /// Symbolic link or junction, whatever it leads to.
    Link,
}

/// One entry below an opened folder.
#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    /// The folder that holds it: 0 for the opened one, n for the folder that was
    /// the n-th entry of this listing or deletion.
    pub folder: u64,
    /// The name as the scanner reports it.
    pub name: &'a [u8],
    pub state: State,
}

/// What an item holds, as found on the disk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Size {
    /// Logical size of the item and everything below it. A file counts once for
    /// each name it has there.
    pub logical: u64,
    /// Files, folders and links, the item included.
    pub entries: u64,
    /// Longest path below the item, relative to it, in bytes with the separators
    /// counted: never less than in UTF-16 units. Zero if nothing is below.
    pub longest: u64,
    /// Something in it is only in the cloud.
    pub cloud: bool,
}

/// Why the Bin does not take an item.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoBin {
    Disabled,
    TooLarge,
    /// Making room would drop older entries.
    Full,
    PathTooLong,
    /// The volume has no Bin.
    Unsupported,
    /// The content is only in the cloud, and deleting the item deletes it there
    /// too.
    CloudOnly,
    Unknown,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Failure {
    Missing,
    InUse,
    Denied,
    Other(String),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RecycleError {
    /// Nothing was moved.
    NoBin(NoBin),
    /// The move went wrong. It may not be known where the item is now.
    Failed(Failure),
}
