//! The places of this PC that no action may take away, found in a scanned tree.
//!
//! Every path comes from Windows and is looked for where it really lies on the
//! disk, under the names the disk gives it: what the registry spells is only a
//! way to get there. A link on the way is protected too.
//!
//! When Windows names a place and the way to it cannot be read to the end, it may
//! lie anywhere, so the whole answer is an error. A certain protection at the
//! point where the way is lost excuses only a registered program, which counts
//! just inside `Program Files`, and a profile lost inside the folder of Windows.

use std::collections::HashSet;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};

use unhoard_actions::{Place, PlaceKind};
use unhoard_core::record::Flags;
use unhoard_core::tree::{NodeId, Tree};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_SYSTEM};

pub(crate) mod system;
pub(crate) use system::{
    KnownFolders, Looked, entry, is_remote, known_folder, known_folders, resolve,
};
#[cfg(test)]
mod tests;

use system::Walked;

use crate::act::bin::is_taken_for_a_bin;
use crate::volume::QuietErrors;
use crate::walk::absolute;

pub struct Protected {
    pub places: Vec<Place>,
    /// Places Windows names that are not on this PC, or are on a server that was
    /// not asked because the scan is of a local disk, and data of Unhoard that
    /// the tree does not have yet.
    pub missing: Vec<PathBuf>,
    /// Folders of Windows, of programs and of their data, or the root where the
    /// scan is inside one. They say nothing about what may be deleted: copies
    /// in them belong there.
    pub applications: Vec<NodeId>,
    /// Whether what was scanned is a cloud service shown as a disk.
    pub cloud_drive: bool,
    /// Which Bins of a share the search for copies has to leave out. Those of a volume of this
    /// computer are among the places.
    pub share: Share,
    /// Whether the scanned folder is, or lies in, Windows, a folder of programs or an
    /// installed program.
    pub in_software: bool,
}

/// What a scan has to do with a share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Share {
    /// The scan is of a disk of this computer.
    No,
    /// The scan is of a share.
    Yes,
    /// The scan is of a share, and lies in a Bin of it as a whole.
    InABin,
}

#[derive(Debug)]
pub enum PlacesError {
    /// The scanned root cannot be looked at.
    Root(io::Error),
    /// Windows did not say which places there are.
    System(io::Error),
    /// A place that may lie in the tree, and cannot be looked at.
    Unreadable(PathBuf),
    /// A place on the disk that the tree lacks: the scan must be brought up to
    /// date before anything is done with it.
    NotInTree(PathBuf),
}

impl fmt::Display for PlacesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Root(error) => write!(f, "the scanned folder cannot be read: {error}"),
            Self::System(error) => {
                write!(f, "Windows does not say what must be protected: {error}")
            }
            Self::Unreadable(path) => write!(
                f,
                "the protected place {} cannot be looked at",
                path.display()
            ),
            Self::NotInTree(path) => write!(
                f,
                "the protected place {} is not in the scan, which must be updated",
                path.display()
            ),
        }
    }
}

impl Error for PlacesError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Root(error) | Self::System(error) => Some(error),
            Self::Unreadable(_) | Self::NotInTree(_) => None,
        }
    }
}

/// The places of this PC that lie in the scanned tree. An error if one that
/// exists cannot be found in it.
///
/// A scan of a local disk asks no server. A scan of a share asks the server of
/// every registered place, as one may lead back into the share through a link
/// there: a server that is off makes such a scan wait.
pub fn protected_places(tree: &Tree, root: &Path) -> Result<Protected, PlacesError> {
    protect(tree, root, &system::Windows)
}

/// A volume, by where it is mounted.
struct Mount {
    root: PathBuf,
    /// A cloud service shown as a disk.
    cloud: bool,
}

/// A folder as some source names it.
#[derive(Debug, PartialEq)]
struct Written {
    text: OsString,
    /// The variables in it are meant to be expanded.
    expands: bool,
}

/// What Windows says about one PC. The lists from the registry are as written
/// there.
#[derive(Default)]
struct Pc {
    windows: PathBuf,
    /// The volumes whose own folders count: those on the way to the scanned
    /// folder and the one of Windows.
    volumes: Vec<Mount>,
    program_files: Vec<PathBuf>,
    /// Folders that stay while their content is free.
    folders: Vec<PathBuf>,
    /// Those of them that hold what programs keep.
    app_data: Vec<PathBuf>,
    /// The profile of the user this process runs as.
    profile: PathBuf,
    profiles: Vec<Written>,
    installs: Vec<OsString>,
    synced: Vec<Written>,
    data: Vec<PathBuf>,
    /// The executable alone: it is one file that people start from Downloads or
    /// the desktop, whose other content is theirs.
    program: Option<PathBuf>,
}

trait Source {
    /// `hops` are the links on the way to the scanned folder, and last where it
    /// really lies.
    fn pc(&self, hops: &[PathBuf]) -> io::Result<Pc>;
}

/// What a rule may propose to delete inside the folder of Windows: the content
/// of these folders, and these files.
const FREE_FOLDERS_IN_WINDOWS: [&str; 3] = ["Temp", "Minidump", "LiveKernelReports"];
const FREE_FILES_IN_WINDOWS: [&str; 1] = ["MEMORY.DMP"];
/// Names Windows gives to folders at the root of a volume.
const AT_VOLUME_ROOT: [&str; 6] = [
    "$Recycle.Bin",
    "System Volume Information",
    "Recovery",
    "Boot",
    "EFI",
    "WindowsApps",
];
/// Folders of installed apps inside `Program Files`.
const IN_PROGRAM_FILES: [&str; 2] = ["WindowsApps", "ModifiableWindowsApps"];
/// A real position on the disk, to be protected.
struct Location {
    path: PathBuf,
    /// As Windows names it.
    spelled: PathBuf,
    kind: PlaceKind,
    /// A folder that Windows or the user has, not the scanned one marked for
    /// what is said of its volume or of the way to it.
    folder: bool,
}

/// A place that exists, as far as can be told, but whose position is not known.
struct Hidden {
    spelled: PathBuf,
    /// The folder it lies below, if even that is known.
    above: Option<PathBuf>,
    /// The links that were passed on the way to it, where they are.
    way: Vec<PathBuf>,
    /// A certain protection around `above` is enough.
    excusable: bool,
}

struct Finder {
    root: PathBuf,
    /// The scan is of a local disk, so no server is asked about anything.
    local_only: bool,
    found: Vec<Location>,
    hidden: Vec<Hidden>,
    missing: Vec<PathBuf>,
    applications: Vec<PathBuf>,
}

impl Finder {
    /// Whether what lies at, above or below `path` can be in the tree.
    fn concerns(&self, path: &Path) -> bool {
        path.starts_with(&self.root) || self.root.starts_with(path)
    }

    /// Every position that protecting `path` covers: where it leads, and each
    /// link on the way there. `false` if there is nothing at the path.
    fn add(&mut self, path: &Path, kind: PlaceKind) -> bool {
        let Walked { looked, links } = resolve(path, self.local_only);
        let followed = !links.is_empty();
        let way = links.clone();
        self.found.extend(links.into_iter().map(|link| Location {
            path: link,
            spelled: path.to_path_buf(),
            kind,
            folder: true,
        }));
        match looked {
            Looked::Found { real, .. } => self.found.push(Location {
                path: real,
                spelled: path.to_path_buf(),
                kind,
                folder: true,
            }),
            Looked::Blocked { above } => self.hidden.push(Hidden {
                spelled: path.to_path_buf(),
                above,
                way,
                excusable: false,
            }),
            Looked::Absent | Looked::Remote => return followed,
        }
        true
    }

    /// Where `path` really lies, and whether it is a file.
    fn real(&self, path: &Path) -> Option<(PathBuf, bool)> {
        match resolve(path, self.local_only).looked {
            Looked::Found { real, file } => Some((real, file)),
            _ => None,
        }
    }

    /// What the registry names in a way that leads nowhere in particular.
    fn lost(&mut self, raw: &OsStr) {
        self.hidden.push(Hidden {
            spelled: PathBuf::from(raw),
            above: None,
            way: Vec::new(),
            excusable: false,
        });
    }

    /// Another user's profile. Windows keeps those of its own accounts inside
    /// its folder, the one of the system where only administrators may list:
    /// what they alone can lay out there, under a lock, leads nowhere else.
    fn profile(&mut self, path: &Path, windows: Option<&Path>) {
        let before = self.hidden.len();
        self.place(path, PlaceKind::OtherProfile);
        for hidden in &mut self.hidden[before..] {
            hidden.excusable = windows.is_some_and(|windows| {
                let above = hidden.above.as_ref();
                above.is_some_and(|above| above.starts_with(windows))
            });
        }
    }

    /// Where a folder of Windows, of programs or of their data leads.
    fn application(&mut self, path: &Path) {
        let Walked { looked, links } = resolve(path, self.local_only);
        self.applications.extend(links);
        if let Looked::Found { real, .. } = looked {
            self.applications.push(real);
        }
    }

    fn place(&mut self, path: &Path, kind: PlaceKind) {
        if !self.add(path, kind) {
            self.missing.push(path.to_path_buf());
        }
    }

    /// A place that most PCs do not have.
    fn optional(&mut self, path: &Path, kind: PlaceKind) {
        self.add(path, kind);
    }

    /// Whether everything at `path` is refused whatever else is said of it, by
    /// a place around it that the tree has.
    fn covered(&self, tree: &Tree, path: &Path) -> bool {
        self.shielded(tree, path, |exception| {
            exception != path && path.starts_with(exception)
        })
    }

    /// [`covered`](Self::covered) for what lies somewhere below `above`, maybe
    /// inside an exception that is further down.
    fn covered_below(&self, tree: &Tree, above: &Path) -> bool {
        self.shielded(tree, above, |exception| {
            above.starts_with(exception) || exception.starts_with(above)
        })
    }

    /// Whether a protection in force around `path` holds, `lifts` saying which
    /// of the exceptions inside it undo a lock.
    fn shielded(&self, tree: &Tree, path: &Path, lifts: impl Fn(&Path) -> bool) -> bool {
        self.found.iter().any(|shield| {
            // One that the tree should have and lacks protects nothing.
            let there = || match shield.path.strip_prefix(&self.root) {
                Ok(below) => !descend(tree, names_of(below)).nodes.is_empty(),
                // What lies beside the scanned folder is not freed by what frees that folder.
                Err(_) => {
                    !self.concerns(path)
                        || !self.root.starts_with(&shield.path)
                        || covers_content(self, shield)
                }
            };
            let holds = || match shield.kind {
                PlaceKind::OtherProfile => true,
                PlaceKind::Locked => !self.found.iter().any(|exception| {
                    matches!(exception.kind, PlaceKind::FreeInside | PlaceKind::Free)
                        && exception.path.starts_with(&shield.path)
                        && lifts(&exception.path)
                }),
                _ => false,
            };
            path.starts_with(&shield.path) && holds() && there()
        })
    }
}

fn protect(tree: &Tree, root: &Path, source: &dyn Source) -> Result<Protected, PlacesError> {
    // A registry path on an empty drive must not put up a dialog.
    let _quiet = QuietErrors::new();
    // As the scanner reads it.
    let root = absolute(root).map_err(PlacesError::Root)?;
    // The user chose it: it is followed wherever it leads, as the scanner does.
    let Walked { looked, links } = resolve(&root, false);
    let real_root = match looked {
        Looked::Found { real, .. } => real,
        Looked::Absent | Looked::Remote => {
            return Err(PlacesError::Root(io::ErrorKind::NotFound.into()));
        }
        Looked::Blocked { .. } => {
            return Err(PlacesError::Root(io::ErrorKind::PermissionDenied.into()));
        }
    };
    let mut hops = links;
    hops.push(real_root.clone());
    let pc = source.pc(&hops).map_err(PlacesError::System)?;
    let mut finder = Finder {
        local_only: !is_remote(&real_root),
        root: real_root,
        found: Vec::new(),
        hidden: Vec::new(),
        missing: Vec::new(),
        applications: Vec::new(),
    };

    fixed_places(&mut finder, &pc);
    let at_volume_root = volume_places(&mut finder, &pc, &hops);
    user_places(&mut finder, &pc);
    let in_program = programs(&mut finder, &pc);
    let mut system_folders = pc.program_files.iter().chain([&pc.windows]);
    let in_software = in_program
        || system_folders.any(|folder| {
            let real = finder.real(folder);
            real.is_some_and(|(real, _)| finder.root.starts_with(real))
        });

    let protected = map(tree, finder, at_volume_root)?;
    Ok(Protected {
        in_software,
        ..protected
    })
}

/// Windows, the folders of programs and of the user, and the names of volumes.
fn fixed_places(finder: &mut Finder, pc: &Pc) {
    finder.place(&pc.windows, PlaceKind::Locked);
    // Only an entry that is itself there frees anything, in a folder of Windows
    // that no link leads to: through a link an exception would reach what no
    // rule proposes.
    let Walked { looked, links } = resolve(&pc.windows, finder.local_only);
    if links.is_empty()
        && let Looked::Found { real: windows, .. } = looked
    {
        let folders = FREE_FOLDERS_IN_WINDOWS.map(|name| (name, false, PlaceKind::FreeInside));
        let files = FREE_FILES_IN_WINDOWS.map(|name| (name, true, PlaceKind::Free));
        for (name, is_file, kind) in folders.into_iter().chain(files) {
            if let Ok(entry) = system::entry(&windows.join(name))
                && !entry.link
                && (entry.attributes & FILE_ATTRIBUTE_DIRECTORY == 0) == is_file
            {
                // Under the name the disk gives it, which the tree has.
                finder.found.push(Location {
                    path: windows.join(&entry.name),
                    spelled: pc.windows.join(name),
                    kind,
                    folder: true,
                });
            }
        }
    }
    for folder in &pc.program_files {
        finder.place(folder, PlaceKind::RootOnly);
        for name in IN_PROGRAM_FILES {
            finder.optional(&folder.join(name), PlaceKind::Locked);
        }
    }
    for folder in &pc.folders {
        finder.place(folder, PlaceKind::RootOnly);
    }
    let folders = pc.program_files.iter().chain(&pc.app_data);
    for folder in folders.chain([&pc.windows]) {
        finder.application(folder);
    }
}

/// What the volumes on the way to the scanned folder ask: the folders Windows
/// keeps at their roots, their system entries, and whether they are of a cloud.
/// `true` if the scanned folder is itself the root of one.
fn volume_places(finder: &mut Finder, pc: &Pc, hops: &[PathBuf]) -> bool {
    let mut at_volume_root = false;
    let mut cloud = false;
    for mount in &pc.volumes {
        for name in AT_VOLUME_ROOT {
            finder.optional(&mount.root.join(name), PlaceKind::Locked);
        }
        let Some((volume, _)) = finder.real(&mount.root) else {
            continue;
        };
        at_volume_root |= volume == finder.root;
        for (number, hop) in hops.iter().enumerate() {
            let Ok(below) = hop.strip_prefix(&volume) else {
                continue;
            };
            cloud |= mount.cloud;
            if let Some(first) = below.components().next() {
                system_entry(finder, &volume, first.as_os_str(), number + 1 < hops.len());
            }
        }
    }
    if cloud {
        finder.found.push(Location {
            path: finder.root.clone(),
            spelled: finder.root.clone(),
            kind: PlaceKind::Synced,
            folder: false,
        });
    }
    at_volume_root
}

/// A system entry at the root of a volume holds for a scan made inside it too.
/// At the root itself the tree tells them. A link on the way that lies in one,
/// or in a folder Windows keeps there, locks what it leads to.
fn system_entry(finder: &mut Finder, volume: &Path, name: &OsStr, link: bool) {
    let path = volume.join(name);
    let named = link
        && AT_VOLUME_ROOT
            .iter()
            .any(|kept| name.eq_ignore_ascii_case(kept));
    match system::entry(&path) {
        Ok(entry) if named || entry.attributes & FILE_ATTRIBUTE_SYSTEM != 0 => {
            finder.found.push(Location {
                path: if link {
                    finder.root.clone()
                } else {
                    path.clone()
                },
                spelled: path,
                kind: PlaceKind::Locked,
                folder: !link,
            });
        }
        Ok(_) => {}
        // The way goes through it, so it is there.
        Err(_) => finder.lost(path.as_os_str()),
    }
}

/// Other users, synced folders and Unhoard itself.
fn user_places(finder: &mut Finder, pc: &Pc) {
    finder.place(&pc.profile, PlaceKind::RootOnly);
    let own = finder.real(&pc.profile).map(|(real, _)| real);
    let windows = finder.real(&pc.windows).map(|(real, _)| real);
    for raw in &pc.profiles {
        match system::located(raw) {
            Ok(Some(path)) => match finder.real(&path) {
                Some((real, _)) if Some(&real) == own.as_ref() => {}
                _ => finder.profile(&path, windows.as_deref()),
            },
            Ok(None) => {}
            Err(()) => finder.lost(&raw.text),
        }
    }
    for raw in &pc.synced {
        match system::located(raw) {
            Ok(Some(path)) => finder.place(&path, PlaceKind::Synced),
            Ok(None) => {}
            Err(()) => finder.lost(&raw.text),
        }
    }
    for folder in &pc.data {
        finder.place(folder, PlaceKind::OwnData);
    }
    if let Some(folder) = &pc.program {
        finder.place(folder, PlaceKind::OwnData);
    }
}

/// The folders of registered programs, only inside `Program Files`: elsewhere,
/// and on a folder around other places, one generic entry would lock too much. `true` if the
/// scanned folder lies in the folder of an installed program, wherever that is.
fn programs(finder: &mut Finder, pc: &Pc) -> bool {
    let roots: Vec<PathBuf> = pc
        .program_files
        .iter()
        .filter_map(|folder| Some(finder.real(folder)?.0))
        .collect();
    let inside = |path: &Path| {
        !roots.iter().any(|root| root == path) && roots.iter().any(|root| path.starts_with(root))
    };

    let mut own = Finder {
        root: finder.root.clone(),
        local_only: finder.local_only,
        found: Vec::new(),
        hidden: Vec::new(),
        missing: Vec::new(),
        applications: Vec::new(),
    };
    let mut seen = HashSet::new();
    let installs = pc.installs.iter();
    for mut path in installs.filter_map(|raw| system::cleaned(raw, true).ok().flatten()) {
        // Some entries name the executable.
        if finder.real(&path).is_some_and(|(_, file)| file) {
            path.pop();
        }
        if seen.insert(path.clone()) {
            own.place(&path, PlaceKind::Program);
        }
    }

    let folders = finder.found.iter().filter(|at| at.folder);
    let others: Vec<&Path> = folders.map(|at| at.path.as_path()).collect();
    // A program installed elsewhere is not locked, but its copies are still its own. An
    // entry that names a whole volume, or a folder around other places, says nothing.
    let installed = own.found.iter().filter(|program| {
        program.path.parent().is_some()
            && !others.iter().any(|other| other.starts_with(&program.path))
    });
    let installed: Vec<PathBuf> = installed.map(|program| program.path.clone()).collect();
    let programs: Vec<Location> = own
        .found
        .into_iter()
        .filter(|program| inside(&program.path))
        .filter(|program| {
            !others
                .iter()
                .any(|&other| other != program.path && other.starts_with(&program.path))
        })
        .collect();
    let in_program = installed.iter().any(|at| finder.root.starts_with(at));
    finder.found.extend(programs);
    finder.applications.extend(installed);
    // One that cannot be seen matters only if it may be a program folder, and
    // then only to a scan that has to do with `Program Files`.
    if roots.iter().any(|root| finder.concerns(root)) {
        // Where the way is lost outside of it, only what is registered inside, or was on
        // its way through it, counts.
        let may_be_inside = |path: &Path| {
            let mut folders = pc.program_files.iter().chain(&roots);
            folders.any(|folder| may_be_within(path, folder))
        };
        let registered = |program: &Hidden| {
            may_be_inside(&program.spelled) || program.way.iter().any(|link| may_be_inside(link))
        };
        let hidden = own
            .hidden
            .into_iter()
            .filter(|program| match &program.above {
                None => registered(program),
                Some(above) => roots.iter().any(|root| {
                    above.starts_with(root) || root.starts_with(above) && registered(program)
                }),
            });
        finder.hidden.extend(hidden.map(|program| Hidden {
            excusable: true,
            ..program
        }));
    }
    finder.missing.extend(own.missing);
    in_program
}

/// Whether what is at `path`, going by its text alone, may lie in `folder`: in any case,
/// however the drive is written, and with a short name standing for any.
fn may_be_within(path: &Path, folder: &Path) -> bool {
    let path = system::collapsed(path);
    let mut path = path.components();
    folder.components().all(|part| {
        path.next().is_some_and(|other| match (part, other) {
            (Component::Prefix(part), Component::Prefix(other)) => {
                drive(part.kind()) == drive(other.kind())
            }
            (part, other) => {
                part.as_os_str().eq_ignore_ascii_case(other.as_os_str())
                    || is_short(other.as_os_str())
            }
        })
    })
}

/// A prefix with `\\?\C:` as `C:`, and letters in one case.
fn drive(prefix: Prefix<'_>) -> Vec<u8> {
    match prefix {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            vec![letter.to_ascii_uppercase(), b':']
        }
        Prefix::Verbatim(name) => name.as_encoded_bytes().to_ascii_lowercase(),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            let names = [server.as_encoded_bytes(), share.as_encoded_bytes()];
            names.join(&b'\\').to_ascii_lowercase()
        }
        Prefix::DeviceNS(name) => name.as_encoded_bytes().to_ascii_lowercase(),
    }
}

/// Whether a name may be a short one, as `PROGRA~1`: a tilde with a digit after it.
fn is_short(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    name.windows(2)
        .any(|pair| pair[0] == b'~' && pair[1].is_ascii_digit())
}

fn share_of(finder: &Finder) -> Share {
    if finder.local_only {
        return Share::No;
    }
    // The name of the share is that of a folder on its server, the name of the server is not.
    let inside = finder.root.components().any(|part| {
        let name = match part {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) => share,
                _ => return false,
            },
            Component::Normal(name) => name,
            _ => return false,
        };
        is_taken_for_a_bin(name.as_encoded_bytes(), true)
    });
    if inside { Share::InABin } else { Share::Yes }
}

/// The nodes of the positions found.
fn map(tree: &Tree, finder: Finder, at_volume_root: bool) -> Result<Protected, PlacesError> {
    let mut places = Vec::new();
    let mut done = HashSet::new();
    let mut missing = Vec::new();
    let mut add = |node: NodeId, kind: PlaceKind| {
        if done.insert((node, kind)) {
            places.push(Place { node, kind });
        }
    };

    for location in &finder.found {
        if let Ok(below) = location.path.strip_prefix(&finder.root) {
            let Below { nodes, doubled } = descend(tree, names_of(below));
            if nodes.is_empty() {
                if finder.covered(tree, &location.path) {
                    continue;
                }
                // Made by the first save, after the first scan. What the tree
                // lacks cannot be chosen, and a folder found to hold more than
                // the tree says is left alone.
                if location.kind != PlaceKind::OwnData {
                    return Err(PlacesError::NotInTree(location.path.clone()));
                }
                missing.push(location.spelled.clone());
            }
            // What frees something needs one way to it.
            if doubled && matches!(location.kind, PlaceKind::FreeInside | PlaceKind::Free) {
                continue;
            }
            for node in nodes {
                add(node, location.kind);
            }
        } else if finder.root.starts_with(&location.path) && covers_content(&finder, location) {
            add(tree.root(), location.kind);
        }
    }
    for hidden in &finder.hidden {
        let excused = hidden.excusable
            && hidden
                .above
                .as_ref()
                .is_some_and(|above| finder.covered_below(tree, above));
        if !excused {
            return Err(PlacesError::Unreadable(hidden.spelled.clone()));
        }
    }

    if at_volume_root {
        for node in tree.children(tree.root()) {
            if tree.flags(node).contains(Flags::SYSTEM) {
                add(node, PlaceKind::Locked);
            }
        }
    }

    // What the tree lacks has no copies in it.
    let mut applications: Vec<NodeId> = finder
        .applications
        .iter()
        .flat_map(|path| match path.strip_prefix(&finder.root) {
            Ok(below) => descend(tree, names_of(below)).nodes,
            Err(_) if finder.root.starts_with(path) => vec![tree.root()],
            Err(_) => Vec::new(),
        })
        .collect();
    applications.sort_unstable_by_key(|node| node.0);
    applications.dedup();

    let share = share_of(&finder);
    // The one place that marks the scanned folder for what its volume is.
    let cloud_drive = finder
        .found
        .iter()
        .any(|at| !at.folder && at.kind == PlaceKind::Synced);
    missing.extend(finder.missing);
    missing.sort_unstable();
    missing.dedup();
    Ok(Protected {
        places,
        missing,
        applications,
        cloud_drive,
        share,
        in_software: false,
    })
}

/// Whether a place around the root of the tree holds for what is in it.
fn covers_content(finder: &Finder, location: &Location) -> bool {
    match location.kind {
        PlaceKind::OtherProfile | PlaceKind::OwnData | PlaceKind::Synced => true,
        PlaceKind::Locked | PlaceKind::Program => !finder.found.iter().any(|exception| {
            matches!(exception.kind, PlaceKind::FreeInside | PlaceKind::Free)
                && exception.path.starts_with(&location.path)
                && finder.root.starts_with(&exception.path)
        }),
        PlaceKind::RootOnly | PlaceKind::FreeInside | PlaceKind::Free => false,
    }
}

pub(crate) struct Below {
    pub(crate) nodes: Vec<NodeId>,
    /// A name on the way is that of more than one entry, as in a tree read while a folder was
    /// being replaced.
    pub(crate) doubled: bool,
}

pub(crate) fn names_of(below: &Path) -> impl Iterator<Item = &[u8]> {
    below.iter().map(OsStr::as_encoded_bytes)
}

/// The nodes below the root by these names, which are those of the disk, byte for byte.
pub(crate) fn descend<'a>(tree: &Tree, names: impl Iterator<Item = &'a [u8]>) -> Below {
    let orphans = tree.orphans();
    let mut nodes = vec![tree.root()];
    let mut doubled = false;
    for name in names {
        let named = |folder: NodeId| {
            tree.children(folder)
                .filter(|&child| Some(child) != orphans && tree.name(child) == name)
        };
        nodes = nodes.into_iter().flat_map(named).collect();
        doubled |= nodes.len() > 1;
    }
    Below { nodes, doubled }
}
