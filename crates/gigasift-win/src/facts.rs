//! What the rules of `gigasift-rules` need to know of this PC, and the answers to what they ask.
//! Only reads. Wherever Windows leaves a doubt there is no answer, and the rule stays silent.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use gigasift_actions::{Guard, PlaceKind as Protects, Verdict};
use gigasift_archive::{ErrorKind, Reason, estimate_without};
use gigasift_core::record::Flags;
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_rules::{Answer, Facts, Place, PlaceKind, Question, Thresholds};
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_NO_RECALL;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
};

use crate::act::dupes::bins_below_the_root;
use crate::act::places::{
    Below, KnownFolders, Looked, Protected, Share, descend, entry, is_remote, known_folder,
    known_folders, resolve,
};
use crate::act::{ArchivePlatform, no_archive, unopenable, unopenable_in};
use crate::relative::{SHARE_ALL, open_at};
use crate::store::current_user;
use crate::volume::QuietErrors;
use crate::walk::{
    INVENTED_MIN, absolute, identity_of, join, narrow_id, os_name, unix_now, verbatim, volume_facts,
};

mod git;
mod in_use;
mod running;
#[cfg(test)]
mod tests;

use in_use::Untold;

/// What this PC says of one scanned tree. The ids in it are those of that tree: after
/// [`Tree::apply`] it must be made again.
pub struct Known {
    /// The path of the scan, without a length limit.
    root: PathBuf,
    now: i64,
    cloud_drive: bool,
    whole_volume: bool,
    places: Vec<Place>,
    /// What the actions would refuse to remove.
    kept: Vec<NodeId>,
    running: Option<Vec<String>>,
    unreadable: Vec<NodeId>,
    /// Whether no zip would be made of the folder at this path, whatever is in it.
    no_zip: fn(&Path) -> bool,
    /// The indexes of the repositories that have been asked about.
    git: RefCell<git::Git>,
    /// What cancels an estimate that is running.
    stop: Arc<Progress>,
    thresholds: Thresholds,
    ignored: Vec<NodeId>,
}

impl Known {
    /// `root` is what was scanned and `protected` what
    /// [`protected_places`](crate::act::places::protected_places) said of the same tree.
    /// `unreadable` are the [`unreadable_folders`] of the scan.
    ///
    /// Fails if Windows does not say where the folders of the user are.
    ///
    /// [`unreadable_folders`]: gigasift_core::scan::ScanOutcome::unreadable_folders
    pub fn of(
        tree: &Tree,
        root: &Path,
        protected: &Protected,
        unreadable: &[NodeId],
    ) -> io::Result<Self> {
        let _quiet = QuietErrors::new();
        let folders = Folders::ask()?;
        let real = real_root(root)?;
        let volume = real.ancestors().last().unwrap_or(&real);
        let running = running::running();
        Self::gather(tree, root, volume, protected, unreadable, &folders, running)
    }

    /// [`of`](Self::of) with what it asks of this PC handed in. `volume` is where the volume of
    /// the scan is mounted, as the disk names it.
    fn gather(
        tree: &Tree,
        root: &Path,
        volume: &Path,
        protected: &Protected,
        unreadable: &[NodeId],
        folders: &Folders,
        running: Option<Vec<String>>,
    ) -> io::Result<Self> {
        let real = real_root(root)?;
        let root = PathBuf::from(verbatim(&absolute(root)?));
        // The very judge that whoever acts asks, so that the two cannot drift apart.
        let guard = Guard::new(tree, &protected.places).map_err(io::Error::other)?;
        let kept = kept(tree, &guard);
        Ok(Self {
            root,
            now: unix_now(),
            cloud_drive: protected.cloud_drive,
            // A repository can lie above a share, on its server.
            whole_volume: protected.share == Share::No && real == volume,
            places: places(tree, &real, volume, protected, folders),
            kept,
            running,
            unreadable: unreadable.to_vec(),
            // What cannot be looked at fails where it is read, which tells why.
            no_zip: |folder| no_archive(folder).ok().flatten().is_some(),
            git: RefCell::default(),
            stop: Arc::default(),
            thresholds: Thresholds::default(),
            ignored: Vec::new(),
        })
    }

    /// Makes cancelling `progress` also cancel the estimate of a zip, which then has no answer.
    pub fn stopping_with(mut self, progress: Arc<Progress>) -> Self {
        self.stop = progress;
        self
    }

    /// Whether what was scanned is a whole volume of this computer.
    pub fn whole_volume(&self) -> bool {
        self.whole_volume
    }

    /// Keeps the rules to other limits than their own, and away from `ignored`.
    pub fn keeping_to(mut self, thresholds: Thresholds, ignored: Vec<NodeId>) -> Self {
        self.thresholds = thresholds;
        self.ignored = ignored;
        self
    }

    /// Calls `with` with the facts, among which `answers`.
    pub fn with_facts<R>(&self, answers: &[Answer], with: impl FnOnce(&Facts<'_>) -> R) -> R {
        let running: Option<Vec<&str>> = self
            .running
            .as_ref()
            .map(|names| names.iter().map(String::as_str).collect());
        with(&Facts {
            now: self.now,
            thresholds: self.thresholds,
            cloud_drive: self.cloud_drive,
            places: &self.places,
            running: running.as_deref(),
            ignored: &self.ignored,
            kept: &self.kept,
            answers,
            unreadable: &self.unreadable,
            whole_volume: self.whole_volume,
        })
    }

    /// Reads from the disk what `question` asks of `tree`, the one this was made for. `None` if
    /// that cannot be told for certain: the rules then propose nothing that depends on it, and
    /// the question, which they go on asking, is not to be answered again.
    ///
    /// `until` is when to stop asking about use, one time for all the questions of a run, so
    /// that they cannot add up without end; for the estimate of a zip it is when to give it up,
    /// with no answer.
    ///
    /// In use is what another program has open, runs or has mapped, or works in, as Windows
    /// tells it of each entry on NTFS and ReFS of this computer. For a folder with more than
    /// 500 entries, and past `until`, the answer is that it is not known. There is none
    /// elsewhere, nor if it cannot be looked at, nor if what the scan found is not what is
    /// there now.
    pub fn answer(&self, tree: &Tree, question: &Question, until: Instant) -> Option<Answer> {
        self.answer_counted(tree, question, until, &Progress::default())
    }

    /// [`Known::answer`], counting in `counted` what the estimate of a zip has looked at and
    /// read. A new one for each question: it is cancelled when the estimate is given up.
    pub fn answer_counted(
        &self,
        tree: &Tree,
        question: &Question,
        until: Instant,
        counted: &Progress,
    ) -> Option<Answer> {
        let _quiet = QuietErrors::new();
        match question {
            &Question::InUse(node) => self.answers_in_use(tree, &[node], until).pop(),
            &Question::Versioned(folder) => {
                let path = self.path(tree, folder)?;
                let tracked = self.git.borrow_mut().tracks(&path)?;
                Some(Answer::Versioned(folder, tracked))
            }
            Question::ZipSaving { folder, without } => {
                self.within(until, counted, || self.zip(tree, *folder, without, counted))
            }
        }
    }

    /// [`Known::answer`] to whether each of `nodes` is in use, many at a time: the questions to
    /// Windows about all of them are under way together. In the order of `nodes`, without those
    /// that get no answer. The progress of [`Known::stopping_with`] ends the asking too, and what
    /// was not asked to the end is then not known.
    pub fn answers_in_use(&self, tree: &Tree, nodes: &[NodeId], until: Instant) -> Vec<Answer> {
        let _quiet = QuietErrors::new();
        let mut looked_at = Vec::new();
        let items = nodes.iter().filter_map(|&node| {
            if !tree.contains(node) {
                return None;
            }
            let item = self.held(tree, node)?;
            looked_at.push(node);
            let totals = tree.totals(node);
            // Told by the tree, without listing anything.
            let large = totals.files.saturating_add(totals.dirs) > in_use::MOST_ENTRIES;
            Some(if large || self.stop.is_cancelled() {
                Err(Untold::TooMuch)
            } else {
                in_use::entries(item, in_use::MOST_ENTRIES, until)
            })
        });
        let found = in_use::used_each(items, until, &self.stop);
        looked_at
            .into_iter()
            .zip(found)
            .filter_map(|(node, found)| match found {
                Ok(open) => Some(Answer::InUse(node, open)),
                Err(Untold::TooMuch) => Some(Answer::InUseUnknown(node)),
                Err(Untold::Doubt) => None,
            })
            .collect()
    }

    /// Runs `work`, cancelling `counted` past `until` or with [`Known::stopping_with`].
    fn within<R>(&self, until: Instant, counted: &Progress, work: impl FnOnce() -> R) -> R {
        let stop = &*self.stop;
        let over = move || stop.is_cancelled() || Instant::now() >= until;
        if over() {
            counted.cancel();
            return work();
        }
        thread::scope(|scope| {
            // Dropped when the work ends, also by a panic, which ends the thread below.
            let (working, ended) = mpsc::channel::<()>();
            scope.spawn(move || {
                let waited = Duration::from_millis(50);
                while ended.recv_timeout(waited) == Err(RecvTimeoutError::Timeout) {
                    if over() {
                        counted.cancel();
                    }
                }
            });
            let result = work();
            drop(working);
            result
        })
    }

    fn zip(
        &self,
        tree: &Tree,
        folder: NodeId,
        without: &[NodeId],
        counted: &Progress,
    ) -> Option<Answer> {
        let path = self.path(tree, folder)?;
        // Before anything of it is read: no zip would come of it.
        if (self.no_zip)(&path) {
            return Some(Answer::ZipRefused(folder));
        }
        let without: Option<Vec<PathBuf>> =
            without.iter().map(|&node| self.path(tree, node)).collect();
        match estimate_without(&path, &without?, &ArchivePlatform, counted) {
            Ok(estimate) => Some(Answer::ZipSaving {
                folder,
                archive_bytes: estimate.archive_bytes,
            }),
            Err(error) => match error.kind {
                // What is only in the cloud can be fetched, and the folder archived then.
                ErrorKind::Refused(refusals) => {
                    let mut listed = refusals.listed().iter();
                    let lasting = listed.any(|refusal| refusal.reason != Reason::Cloud);
                    lasting.then_some(Answer::ZipRefused(folder))
                }
                _ => None,
            },
        }
    }

    /// The scanned item itself, opened one name at a time below the folders above it, none of
    /// which may be a link now. Where the tree has ids that stay with their files, each must
    /// still have its own.
    fn held(&self, tree: &Tree, node: NodeId) -> Option<File> {
        if tree.is_unplaced(node) {
            return None;
        }
        let mut options = OpenOptions::new();
        options
            .access_mode(in_use::FOLDER_ACCESS)
            .share_mode(SHARE_ALL);
        let mut file = options
            .custom_flags(
                FILE_FLAG_BACKUP_SEMANTICS
                    | FILE_FLAG_OPEN_NO_RECALL
                    | FILE_FLAG_OPEN_REPARSE_POINT,
            )
            .open(local_folder(&self.root)?)
            .ok()?;
        if !in_use::here(&file).ok()?.contains(Flags::DIRECTORY) {
            return None;
        }
        let volume = volume_facts(&file).ok()?;
        // No other file system is known to say who uses a file.
        if volume.remote || !volume.lasting_ids() {
            return None;
        }
        let same = |file: &File, node: NodeId| {
            let id = tree.file_id(node);
            id >= INVENTED_MIN
                || identity_of(file).and_then(|found| narrow_id(found.id)) == Some(id)
        };
        if !same(&file, tree.root()) {
            return None;
        }
        let mut names: Vec<NodeId> =
            std::iter::successors(Some(node), |&node| tree.parent(node)).collect();
        // The root is open already.
        names.pop();
        for node in names.into_iter().rev() {
            let kind = |flags: Flags| {
                (
                    flags.contains(Flags::DIRECTORY),
                    flags.contains(Flags::LINK),
                )
            };
            let scanned = kind(tree.flags(node));
            let access = if scanned == (true, false) {
                in_use::FOLDER_ACCESS
            } else {
                FILE_READ_ATTRIBUTES
            };
            let name = os_name(tree.name(node));
            file = open_at(&file, &name, access, SHARE_ALL, FILE_OPEN_NO_RECALL).ok()?;
            if kind(in_use::here(&file).ok()?) != scanned || !same(&file, node) {
                return None;
            }
        }
        Some(file)
    }

    /// Where the node is on the disk, if it has a place there.
    fn path(&self, tree: &Tree, node: NodeId) -> Option<PathBuf> {
        if !tree.contains(node) || tree.is_unplaced(node) {
            return None;
        }
        let below = tree.path(node).into_iter().skip(1);
        let path = below.fold(self.root.clone().into_os_string(), |path, name| {
            join(&path, &os_name(name))
        });
        Some(path.into())
    }
}

/// What the actions would not remove: what `guard` refuses, and what is or lies in a name that
/// nothing can be opened by.
fn kept(tree: &Tree, guard: &Guard<'_>) -> Vec<NodeId> {
    let mut kept = Vec::new();
    let root = tree.root();
    let mut stack = vec![(root, unopenable_in(tree, root).is_some())];
    while let Some((node, above)) = stack.pop() {
        let unopenable = above || (node != root && unopenable(tree.name(node)).is_some());
        if unopenable || matches!(guard.verdict(node), Verdict::Refused(_)) {
            kept.push(node);
        }
        stack.extend(tree.children(node).map(|child| (child, unopenable)));
    }
    kept
}

/// Downloads, the desktop and the temporary folders of the tree, for
/// `gigasift_dupes::Options::transient`: all of it where the scan is inside one. They only say
/// which copy is better kept, so what Windows does not tell is left out.
pub fn folders_of_passage(tree: &Tree, root: &Path) -> Vec<NodeId> {
    let _quiet = QuietErrors::new();
    match (Folders::ask(), real_root(root)) {
        (Ok(folders), Ok(real)) => passage(tree, &real, &folders),
        _ => Vec::new(),
    }
}

/// The folders of Windows and of the user, and who the user is.
struct Folders {
    windows: PathBuf,
    profile: PathBuf,
    local: PathBuf,
    roaming: PathBuf,
    program_data: PathBuf,
    program_files: Vec<PathBuf>,
    /// `None`, as for those below, where Windows does not say: the usual one may hold anything.
    desktop: Option<PathBuf>,
    downloads: Option<PathBuf>,
    personal: [Option<PathBuf>; 4],
    user: String,
}

impl Folders {
    fn ask() -> io::Result<Self> {
        Ok(Self::from(known_folders(&known_folder)?, current_user()?))
    }

    fn from(known: KnownFolders, user: String) -> Self {
        let KnownFolders {
            windows,
            profile,
            local,
            roaming,
            program_data,
            program_files,
            desktop,
            downloads,
            personal,
            ..
        } = known;
        Self {
            windows,
            profile,
            local,
            roaming,
            program_data,
            program_files,
            desktop,
            downloads,
            personal,
            user,
        }
    }

    /// The default temporary folders of the user and of Windows, which stay so where `TEMP` says
    /// another, as programs go on using them. What `TEMP` says can be any folder. Not one that
    /// is a link, which could lead to what nobody means to lose.
    fn temporary(&self, local_only: bool) -> impl Iterator<Item = PathBuf> {
        [&self.local, &self.windows]
            .into_iter()
            .filter_map(move |folder| {
                let temp = real(folder, local_only)?.join("Temp");
                let found = entry(&temp).ok()?;
                let folder = found.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                (folder && !found.link).then(|| temp.with_file_name(found.name))
            })
    }
}

fn real_root(root: &Path) -> io::Result<PathBuf> {
    // Followed wherever it leads, as the scanner does.
    match resolve(&absolute(root)?, false).looked {
        Looked::Found { real, .. } => Ok(real),
        _ => Err(io::Error::other("the scanned folder cannot be found")),
    }
}

/// Where the scanned folder lies, if on this computer. Told without asking anything of a server:
/// one that does not answer would hold the question up.
fn local_folder(root: &Path) -> Option<PathBuf> {
    real(root, true)
}

/// Where a folder of this PC really lies. With `local_only` no server is asked.
fn real(path: &Path, local_only: bool) -> Option<PathBuf> {
    match resolve(path, local_only).looked {
        Looked::Found { real, file: false } => Some(real),
        _ => None,
    }
}

/// The nodes of `path`, which is at or below `root`.
fn nodes(tree: &Tree, root: &Path, path: &Path) -> Option<Below> {
    let below = path.strip_prefix(root).ok()?;
    Some(descend(tree, below.iter().map(OsStr::as_encoded_bytes)))
}

fn passage(tree: &Tree, root: &Path, folders: &Folders) -> Vec<NodeId> {
    // A scan of a local disk asks no server.
    let local_only = !is_remote(root);
    let known = [&folders.downloads, &folders.desktop];
    let known = known.into_iter().flatten();
    let known = known.filter_map(|path| real(path, local_only));
    let mut found = Vec::new();
    for path in known.chain(folders.temporary(local_only)) {
        if root.starts_with(&path) {
            found.push(tree.root());
        } else if let Some(below) = nodes(tree, root, &path) {
            found.extend(below.nodes);
        }
    }
    found.sort_unstable_by_key(|node| node.0);
    found.dedup();
    found
}

/// What a folder is to the rules.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    Place(PlaceKind),
    /// An earlier installation of Windows, which the rules know by its name at the root.
    OldWindows,
}

impl Role {
    /// Whether nothing inside is the user's.
    fn closes(self) -> bool {
        use PlaceKind::*;
        matches!(
            self,
            Self::OldWindows
                | Self::Place(
                    Windows | Programs | LocalData | RoamingData | SharedData | RecycleBin
                )
        )
    }
}

/// The places of the tree, whose root is at `root`.
///
/// The paths of the rules start at their place, so a root further down cannot be called by the
/// name of the place around it. Where that place is closed, the root is called another
/// profile, which alone starts no rule of any kind: nothing proposed there is better than a
/// wrong "safe". Temporary folders are the exception: their rule judges only what is at their
/// first level, so a root further down is neither temporary nor closed.
fn places(
    tree: &Tree,
    root: &Path,
    volume: &Path,
    protected: &Protected,
    folders: &Folders,
) -> Vec<Place> {
    use PlaceKind::*;
    // A scan of a local disk asks no server.
    let local_only = !is_remote(root);
    let mut roles = Vec::new();
    let mut add = |path: &Path, kind: PlaceKind| {
        if let Some(path) = real(path, local_only) {
            roles.push((path, Role::Place(kind)));
        }
    };
    add(&folders.windows, Windows);
    add(&folders.profile, Profile);
    add(&folders.local, LocalData);
    add(&folders.roaming, RoamingData);
    add(&folders.program_data, SharedData);
    if let Some(folder) = &folders.desktop {
        add(folder, Desktop);
    }
    if let Some(folder) = &folders.downloads {
        add(folder, Downloads);
    }
    for folder in &folders.program_files {
        add(folder, Programs);
    }
    for folder in folders.personal.iter().flatten() {
        add(folder, Personal);
    }
    roles.extend(
        folders
            .temporary(local_only)
            .map(|path| (path, Role::Place(Temp))),
    );
    if let Some(old) = real(&volume.join("Windows.old"), local_only) {
        roles.push((old, Role::OldWindows));
    }

    let mut places = Vec::new();
    let mut around = Vec::new();
    let mut add = |nodes: Vec<NodeId>, kind: PlaceKind| {
        places.extend(nodes.into_iter().map(|node| Place { node, kind }));
    };
    // The Bin of this volume itself, never one that a link puts in its place.
    let bin = volume.join("$Recycle.Bin");
    let bin = entry(&bin).ok().and_then(|found| {
        let folder = found.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        (folder && !found.link).then(|| volume.join(found.name))
    });
    if let Some(bin) = &bin {
        let kind = |name: &[u8]| {
            let own = name.eq_ignore_ascii_case(folders.user.as_bytes());
            if own { RecycleBin } else { OtherProfile }
        };
        match root
            .strip_prefix(bin)
            .ok()
            .and_then(|below| below.iter().next())
        {
            // The root is the folder of a user in the Bin, or lies in one.
            Some(first) => match kind(first.as_encoded_bytes()) {
                RecycleBin => roles.push((bin.join(first), Role::Place(RecycleBin))),
                other => add(vec![tree.root()], other),
            },
            None => {
                for node in nodes(tree, root, bin).map_or_else(Vec::new, |found| found.nodes) {
                    for child in tree.children(node) {
                        let flags = tree.flags(child);
                        if flags.contains(Flags::DIRECTORY) && !flags.contains(Flags::LINK) {
                            add(vec![child], kind(tree.name(child)));
                        }
                    }
                }
            }
        }
    }

    for (path, role) in &roles {
        if root.starts_with(path) {
            around.push((path.as_path(), *role));
        }
        let Some(Below { nodes, doubled }) = nodes(tree, root, path) else {
            continue;
        };
        // What opens a rule needs one way to it.
        if let Role::Place(kind) = *role
            && !(doubled && matches!(kind, Temp | Downloads))
        {
            add(nodes, kind);
        }
    }

    let innermost = around
        .iter()
        .max_by_key(|(path, _)| path.components().count());
    if let Some(&(path, role)) = innermost
        // A place at the root is marked already, what only its name tells is not.
        && (path != root || role == Role::OldWindows)
    {
        // In a profile, hidden folders and `AppData` are what programs keep.
        let private = |below: &Path| {
            below.components().any(|part| match part {
                Component::Normal(name) => {
                    let name = name.as_encoded_bytes();
                    name.starts_with(b".") || name.eq_ignore_ascii_case(b"AppData")
                }
                _ => false,
            })
        };
        // Of temporary files only the first level is judged: strictly inside, that rule says
        // nothing and the folder is judged as anywhere else, not closed by what Temp lies in.
        let judged_as_anywhere = role == Role::Place(Temp);
        if !judged_as_anywhere
            && (around.iter().any(|&(_, role)| role.closes())
                || role == Role::Place(Profile) && root.strip_prefix(path).is_ok_and(private))
        {
            add(vec![tree.root()], OtherProfile);
        }
    }

    // Already told by who protects them, and mapped to the tree.
    for place in &protected.places {
        match place.kind {
            Protects::OtherProfile => add(vec![place.node], OtherProfile),
            Protects::Synced => add(vec![place.node], Synced),
            _ => {}
        }
    }
    // Recycle folders of a share are not for the rules to sort out.
    match protected.share {
        Share::No => {}
        Share::Yes => add(bins_below_the_root(tree), OtherProfile),
        Share::InABin => add(vec![tree.root()], OtherProfile),
    }
    places
}
