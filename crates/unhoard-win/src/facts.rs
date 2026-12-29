//! What the rules of `unhoard-rules` need to know of this PC, and the answers to what they ask.
//! Only reads. Wherever Windows leaves a doubt there is no answer, and the rule stays silent.

use std::io;
use std::path::{Component, Path, PathBuf};

use unhoard_actions::PlaceKind as Guard;
use unhoard_archive::{ErrorKind, estimate_without};
use unhoard_core::record::Flags;
use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_rules::{Answer, Facts, Place, PlaceKind, Question, Thresholds};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

use crate::act::ArchivePlatform;
use crate::act::dupes::bins_below_the_root;
use crate::act::places::{
    Below, KnownFolders, Looked, Protected, Share, descend, entry, is_remote, known_folder,
    known_folders, names_of, resolve,
};
use crate::store::current_user;
use crate::volume::QuietErrors;
use crate::walk::{absolute, join, os_name, unix_now, verbatim};

mod in_use;
mod running;
#[cfg(test)]
mod tests;

/// What this PC says of one scanned tree. The ids in it are those of that tree: after
/// [`Tree::apply`] it must be made again.
pub struct Known {
    /// The path of the scan, without a length limit.
    root: PathBuf,
    now: i64,
    cloud_drive: bool,
    whole_volume: bool,
    places: Vec<Place>,
    running: Option<Vec<String>>,
    unreadable: Vec<NodeId>,
}

impl Known {
    /// `root` is what was scanned and `protected` what
    /// [`protected_places`](crate::act::places::protected_places) said of the same tree.
    /// `unreadable` are the [`unreadable_folders`] of the scan.
    ///
    /// Fails if Windows does not say where the folders of the user are.
    ///
    /// [`unreadable_folders`]: unhoard_core::scan::ScanOutcome::unreadable_folders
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
        Ok(Self {
            root,
            now: unix_now(),
            cloud_drive: protected.cloud_drive,
            // A repository can lie above a share, on its server.
            whole_volume: protected.share == Share::No && real == volume,
            places: places(tree, &real, volume, protected, folders),
            running,
            unreadable: unreadable.to_vec(),
        })
    }

    /// Calls `with` with the facts, among which `answers`. Nothing is ignored yet.
    pub fn with_facts<R>(&self, answers: &[Answer], with: impl FnOnce(&Facts<'_>) -> R) -> R {
        let running: Option<Vec<&str>> = self
            .running
            .as_ref()
            .map(|names| names.iter().map(String::as_str).collect());
        with(&Facts {
            now: self.now,
            thresholds: Thresholds::default(),
            cloud_drive: self.cloud_drive,
            places: &self.places,
            running: running.as_deref(),
            ignored: &[],
            answers,
            unreadable: &self.unreadable,
            whole_volume: self.whole_volume,
        })
    }

    /// Reads from the disk what `question` asks of `tree`, the one this was made for. `None` if
    /// that cannot be told for certain: the rules then propose nothing that depends on it, and
    /// the question, which they go on asking, is not to be answered again.
    ///
    /// A file counts as open if it cannot be opened for deletion, which is tried while sharing
    /// everything, so that other programs go on as before. Not seen is a program that lets
    /// others delete what it has open, as well as a program that only runs from a file or has
    /// mapped one without keeping it open. A folder with more than 20,000 entries gets no
    /// answer.
    pub fn answer(&self, tree: &Tree, question: &Question) -> Option<Answer> {
        let _quiet = QuietErrors::new();
        match question {
            &Question::InUse(node) => {
                let path = self.path(tree, node)?;
                // Told by the tree, without opening anything.
                if tree.totals(node).files > in_use::MOST_ENTRIES {
                    return None;
                }
                let open = in_use::in_use(&path, in_use::MOST_ENTRIES)?;
                Some(Answer::InUse(node, open))
            }
            // Reading the index of a repository is not done yet.
            Question::Versioned(_) => None,
            Question::ZipSaving { folder, without } => self.zip(tree, *folder, without),
        }
    }

    fn zip(&self, tree: &Tree, folder: NodeId, without: &[NodeId]) -> Option<Answer> {
        let path = self.path(tree, folder)?;
        let without: Option<Vec<PathBuf>> =
            without.iter().map(|&node| self.path(tree, node)).collect();
        let progress = Progress::default();
        match estimate_without(&path, &without?, &ArchivePlatform, &progress) {
            Ok(estimate) => Some(Answer::ZipSaving {
                folder,
                archive_bytes: estimate.archive_bytes,
            }),
            Err(error) => match error.kind {
                ErrorKind::Refused(_) => Some(Answer::ZipRefused(folder)),
                _ => None,
            },
        }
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

/// Downloads, the desktop and the temporary folders of the tree, for
/// `unhoard_dupes::Options::transient`: all of it where the scan is inside one. They only say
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
    desktop: PathBuf,
    downloads: PathBuf,
    personal: [PathBuf; 4],
    user: String,
}

impl Folders {
    fn ask() -> io::Result<Self> {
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
        } = known_folders(&known_folder)?;
        Ok(Self {
            windows,
            profile,
            local,
            roaming,
            program_data,
            program_files,
            desktop,
            downloads,
            personal,
            user: current_user()?,
        })
    }

    /// The temporary folders of the user and of Windows. Not what `TEMP` says, which can be any
    /// folder, and not one that is a link, which could lead to what nobody means to lose.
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
    Some(descend(tree, names_of(below)))
}

fn passage(tree: &Tree, root: &Path, folders: &Folders) -> Vec<NodeId> {
    // A scan of a local disk asks no server.
    let local_only = !is_remote(root);
    let known = [&folders.downloads, &folders.desktop];
    let known = known.into_iter().filter_map(|path| real(path, local_only));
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
/// name of the place around it. It is said to be closed instead where that place is, as shared
/// data, which of all closed places has the fewest rules of its own. Temporary files are the
/// exception: what is further down in a temporary folder is temporary too.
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
    add(&folders.desktop, Desktop);
    add(&folders.downloads, Downloads);
    for folder in &folders.program_files {
        add(folder, Programs);
    }
    for folder in &folders.personal {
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
    let bin = real(&volume.join("$Recycle.Bin"), local_only);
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
                        if tree.flags(child).contains(Flags::DIRECTORY) {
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
        if role == Role::Place(Temp) {
            add(vec![tree.root()], Temp);
        } else if around.iter().any(|&(_, role)| role.closes())
            || role == Role::Place(Profile) && root.strip_prefix(path).is_ok_and(private)
        {
            add(vec![tree.root()], SharedData);
        }
    }

    // Already told by who protects them, and mapped to the tree.
    for place in &protected.places {
        match place.kind {
            Guard::OtherProfile => add(vec![place.node], OtherProfile),
            Guard::Synced => add(vec![place.node], Synced),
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
