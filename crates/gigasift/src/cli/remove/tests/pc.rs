//! A PC in memory: disks with a Bin, a log and a person who answers. What checks and acts is the
//! real `gigasift-actions`, so that an outcome here is one that can really be.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::error::Error;
use std::io::{self, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use gigasift_actions::{
    Action, Binned, Deletion, Ending, Entry, Failure, FinalPlan, Guard, InBin, Intent, Irrevocable,
    Item, Kind, Ledger, NoBin, Outcome, Place, PlaceKind, Plan, Platform, Prepared, RecycleError,
    Size, State, Ticket,
};
use gigasift_app::removal::{Released, RemovalConsent, RemovalEngine};
use gigasift_archive::ErrorKind;
use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::{Method, Progress, ScanError, ScanOutcome};
use gigasift_core::snapshot::SnapshotMeta;
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};
use gigasift_dupes::Group;
use gigasift_win::act::places::{PlacesError, Protected, Share};
use gigasift_win::act::{Altered, LostCopies, NoArchive, NotBegun, Unkept, Withheld};
use gigasift_win::locate::{Located, Refusal, node};
use gigasift_win::scanner::{Target, method_for};
use gigasift_win::store::{Opened, Stages};
use gigasift_win::volume::{DriveKind, Volume};

use crate::cli::remove::engine::{Engine, Windows};
use crate::terminal::{Interrupts, Talk};

type Entries = BTreeMap<String, State>;

#[derive(Default)]
pub struct Disk {
    /// What files take on the disk, where that is not what they hold.
    pub allocated: HashMap<String, u64>,
    pub entries: Entries,
    /// By the receipt: where it was, and the entries with their old paths.
    pub bin: BTreeMap<u64, (String, Entries)>,
    /// The paths of what no longer exists anywhere.
    pub gone: Vec<String>,
    next: u64,
}

impl Disk {
    fn add(&mut self, path: &str, kind: Kind, logical: u64) {
        if let Some((folder, _)) = path.trim_end_matches('\\').rsplit_once('\\')
            && !self.entries.contains_key(folder)
            && !folder.ends_with(':')
        {
            self.add(folder, Kind::Directory, 0);
        }
        self.next += 1;
        let state = State {
            file_id: 100 + self.next,
            kind,
            logical,
            modified: 1,
            cloud: false,
        };
        self.entries.insert(path.to_owned(), state);
    }

    pub fn file(&mut self, path: &str, size: u64) {
        self.add(path, Kind::File, size);
    }

    pub fn link(&mut self, path: &str) {
        self.add(path, Kind::Link, 0);
    }

    /// A further name of a file.
    pub fn name(&mut self, of: &str, path: &str) {
        self.add(path, Kind::File, 0);
        let state = self.entries[of];
        self.entries.insert(path.to_owned(), state);
    }

    fn take(&mut self, top: &str) -> Entries {
        let inside = |path: &str| path == top || is_below(path, top);
        let all = std::mem::take(&mut self.entries);
        let (taken, left) = all.into_iter().partition(|(path, _)| inside(path));
        self.entries = left;
        taken
    }

    fn put(&mut self, path: &str, taken: Entries) -> u64 {
        self.next += 1;
        self.bin.insert(self.next, (path.to_owned(), taken));
        self.next
    }

    pub fn is_in_bin(&self, path: &str) -> bool {
        self.bin.values().any(|(was, _)| was == path)
    }
}

fn is_below(path: &str, top: &str) -> bool {
    let rest = path.strip_prefix(top);
    rest.is_some_and(|rest| top.ends_with('\\') || rest.starts_with('\\'))
}

type Hook = Box<dyn FnOnce(&Pc)>;

/// Everything is noted in `log` as it happens: `scan C:\a`, `recycle C:\a\b`, `ask <question>`,
/// `answer yes`, `out <text>`, `err <text>` and so on.
#[derive(Default)]
pub struct Pc {
    pub disk: RefCell<Disk>,
    pub log: RefCell<Vec<String>>,
    /// Run once, right after an event that starts like this is noted.
    hooks: RefCell<Vec<(String, Hook)>>,
    pub interrupts: Interrupts,

    pub elevated: bool,
    pub save_due: bool,
    pub no_index: bool,
    /// The one volume whose index cannot be used.
    pub no_index_of: Option<&'static str>,
    pub save_fails: bool,
    /// Entries that no scan can read.
    pub unreadable: u64,
    pub unscannable: RefCell<HashSet<String>>,
    pub places: RefCell<Vec<(String, PlaceKind)>>,
    pub no_bin: HashMap<String, NoBin>,
    pub no_receipt: HashSet<String>,
    pub fails: RefCell<HashMap<String, Failure>>,
    /// What only part of is deleted, with how much is left.
    pub partial: HashMap<String, u64>,
    /// The volumes on which no operation begins.
    pub log_locked: HashSet<String>,
    /// How many entries the log takes until the disk is full.
    pub log_room: Cell<Option<usize>>,
    /// The log takes no ending any more.
    pub log_broken: Cell<bool>,
    /// What cannot be opened in the Bin.
    pub bin_fails: HashMap<String, Failure>,
    pub lost_copies: Vec<Vec<Vec<u8>>>,
    /// A group with this member loses its last copy by any plan with items.
    pub loses: Option<&'static str>,
    /// The members of the groups that the last operation was given.
    noted: RefCell<Vec<Vec<String>>>,

    /// Drives that have no Bin at all.
    pub no_bins: HashSet<String>,
    /// Folders whose zip fails its check once written: `true` where Ctrl+C cut the check short.
    pub zip_fails: HashMap<String, bool>,
    /// Drives of which nothing is found again in the Bin, and those that take no zip.
    pub no_finding: HashSet<String>,
    pub no_zips: HashMap<String, NoArchive>,
    /// Drives with another free space than the rest.
    pub free_on: HashMap<String, u64>,
    /// What the Bin turns out not to take only when it is moved.
    pub late_no_bin: HashMap<String, NoBin>,
    /// Its zips are told with the prefix that keeps a long path as it is.
    pub verbatim_archive: bool,
    /// Folders whose zip no estimate can be made of.
    pub untold: HashSet<String>,
    /// Folders that hold what a zip would not keep, as only reading them tells.
    pub unfit: HashSet<String>,
    /// Folders whose zip leaves an unfinished file behind.
    pub unfinished: HashSet<String>,
    /// Folders in the Bin of which something turns out not to be in the zip.
    pub lacking: HashSet<String>,
    /// The free space of each drive, if not half of it.
    pub free_space: Option<u64>,

    pub out_closed: Cell<bool>,
    pub err_closed: Cell<bool>,
    /// The terminal is gone when a question is to be written.
    pub question_fails: Cell<bool>,
}

impl Pc {
    pub fn new(build: impl FnOnce(&mut Disk)) -> Self {
        let pc = Self::default();
        build(&mut pc.disk.borrow_mut());
        pc
    }

    pub fn on(&self, event: &str, hook: impl FnOnce(&Pc) + 'static) {
        let hook: Hook = Box::new(hook);
        self.hooks.borrow_mut().push((event.to_owned(), hook));
    }

    /// Ctrl+C.
    pub fn press(&self) {
        self.interrupts.pressed();
    }

    fn note(&self, event: String) {
        let mut hooks = self.hooks.borrow_mut();
        let at = hooks.iter().position(|(on, _)| event.starts_with(on));
        let hook = at.map(|at| hooks.remove(at).1);
        drop(hooks);
        self.log.borrow_mut().push(event);
        if let Some(hook) = hook {
            hook(self);
        }
    }

    /// The events that start like this, without that.
    pub fn events(&self, start: &str) -> Vec<String> {
        let log = self.log.borrow();
        let found = log.iter().filter_map(|event| event.strip_prefix(start));
        found.map(str::to_owned).collect()
    }

    pub fn place_of(&self, start: &str) -> Option<usize> {
        let log = self.log.borrow();
        log.iter().position(|event| event.starts_with(start))
    }

    fn tree(&self, root: &str) -> Tree {
        let disk = self.disk.borrow();
        let id = disk.entries.get(root).map_or(1, |state| state.file_id);
        let mut builder = TreeBuilder::new(id, root.as_bytes());
        let mut ids = HashMap::from([(root.trim_end_matches('\\'), id)]);
        for (path, state) in disk.entries.iter().filter(|(path, _)| is_below(path, root)) {
            let (folder, name) = path.rsplit_once('\\').unwrap();
            ids.insert(path, state.file_id);
            let allocated = disk.allocated.get(path).copied();
            builder.add(&Record {
                file_id: state.file_id,
                links: &[Link {
                    parent_id: ids[folder],
                    name: name.as_bytes(),
                }],
                logical: state.logical,
                allocated: allocated.unwrap_or(state.logical),
                modified: state.modified,
                flags: match state.kind {
                    Kind::File => Flags::default(),
                    Kind::Directory => Flags::DIRECTORY,
                    Kind::Link => Flags::LINK,
                },
            });
        }
        builder.finish()
    }

    /// All the files below a folder.
    fn holds(&self, folder: &str) -> u64 {
        let disk = self.disk.borrow();
        let below = disk.entries.iter().filter(|(at, _)| is_below(at, folder));
        below.map(|(_, state)| state.logical).sum()
    }

    fn begins(&self, plan_root: &str) -> io::Result<()> {
        let volume = plan_root.get(..3).unwrap_or_default();
        if !self.log_locked.contains(volume) {
            return Ok(());
        }
        let kind = io::ErrorKind::WouldBlock;
        Err(io::Error::new(kind, NotBegun::Log(kind.into())))
    }
}

struct Paper<'a>(&'a Pc);

impl Ledger for Paper<'_> {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        match self.0.log_room.get() {
            Some(0) => return Err(io::Error::other("the disk is full")),
            Some(room) => self.0.log_room.set(Some(room - 1)),
            None => {}
        }
        Ok(Ticket(0))
    }

    fn settle(&mut self, _: Ticket, _: &Ending) -> io::Result<()> {
        if self.0.log_broken.get() {
            return Err(io::Error::other("the disk is full"));
        }
        Ok(())
    }
}

pub struct Held {
    path: String,
    receipt: Option<u64>,
}

/// The names of a path of a tree as one path.
fn path(names: &[&[u8]]) -> String {
    crate::show::joined(names.iter().copied())
}

/// The disk that a scan was made of.
#[derive(Clone, Copy)]
pub struct Mounted<'a>(
    &'a Pc,
    /// Whether what goes to the Bin is found there again.
    bool,
    /// Whether the disk has no Bin.
    bool,
);

impl Mounted<'_> {
    fn entries(&self, held: &Held) -> Entries {
        let disk = self.0.disk.borrow();
        match held.receipt {
            Some(receipt) => disk.bin[&receipt].1.clone(),
            None => disk.entries.clone(),
        }
    }

    fn visit(&self, held: &Held, mut visit: impl FnMut(&Entry<'_>) -> bool) {
        let entries = self.entries(held);
        let mut numbers = HashMap::from([(held.path.as_str(), 0)]);
        let below = entries.iter().filter(|(at, _)| is_below(at, &held.path));
        for (number, (at, state)) in (1..).zip(below) {
            let (folder, name) = at.rsplit_once('\\').unwrap();
            numbers.insert(at, number);
            let entry = Entry {
                folder: numbers[folder],
                name: name.as_bytes(),
                state: *state,
            };
            if !visit(&entry) {
                return;
            }
        }
    }
}

impl Platform for Mounted<'_> {
    type Held = Held;
    type Receipt = u64;

    fn lasting_id(&self, _: u64) -> bool {
        true
    }

    fn open(&self, names: &[&[u8]]) -> Result<Held, Failure> {
        let path = path(names);
        match self.0.disk.borrow().entries.contains_key(&path) {
            true => Ok(Held {
                path,
                receipt: None,
            }),
            false => Err(Failure::Missing),
        }
    }

    fn state(&self, held: &Held) -> Result<State, Failure> {
        let entries = self.entries(held);
        entries.get(&held.path).copied().ok_or(Failure::Missing)
    }

    fn contents(
        &self,
        held: &Held,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        self.visit(held, |entry| visit(entry).is_continue());
        Ok(())
    }

    fn bin_accepts(&self, held: &Held, _: &Size) -> Result<(), NoBin> {
        if self.0.no_bins.contains(&drive(Path::new(&held.path))) {
            return Err(NoBin::Unsupported);
        }
        self.0
            .no_bin
            .get(&held.path)
            .map_or(Ok(()), |&why| Err(why))
    }

    fn recycle(&self, held: Held) -> Result<Option<u64>, RecycleError> {
        if let Some(&why) = self.0.late_no_bin.get(&held.path) {
            return Err(RecycleError::NoBin(why));
        }
        if let Some(why) = self.0.fails.borrow_mut().remove(&held.path) {
            return Err(RecycleError::Failed(why));
        }
        let mut disk = self.0.disk.borrow_mut();
        let taken = disk.take(&held.path);
        let receipt = disk.put(&held.path, taken);
        drop(disk);
        self.0.note(format!("recycle {}", held.path));
        let found = self.1 && !self.0.no_receipt.contains(&held.path);
        Ok(found.then_some(receipt))
    }

    fn open_recycled(&self, receipt: &u64) -> Result<Held, Failure> {
        let disk = self.0.disk.borrow();
        let (path, _) = disk.bin.get(receipt).ok_or(Failure::Missing)?;
        if let Some(why) = self.0.bin_fails.get(path) {
            return Err(why.clone());
        }
        Ok(Held {
            path: path.clone(),
            receipt: Some(*receipt),
        })
    }

    fn delete(
        &self,
        held: Held,
        approve: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        if let Some(why) = self.0.fails.borrow_mut().remove(&held.path) {
            return Err(why);
        }
        if let Some(&left) = self.0.partial.get(&held.path) {
            return Ok(Deletion::Partial { left });
        }
        let mut all = true;
        self.visit(&held, |entry| {
            all &= approve(entry);
            true
        });
        assert!(all, "changed between the check and the deletion");
        let mut disk = self.0.disk.borrow_mut();
        let taken = match held.receipt {
            Some(receipt) => disk.bin.remove(&receipt).unwrap().1,
            None => disk.take(&held.path),
        };
        disk.gone.extend(taken.into_keys());
        drop(disk);
        let from = match held.receipt {
            Some(_) => "empty",
            None => "delete",
        };
        self.0.note(format!("{from} {}", held.path));
        Ok(Deletion::Whole)
    }
}

pub struct Operated {
    outcome: Outcome<u64>,
    root: String,
    /// By the folder, where its zip is.
    zips: HashMap<String, String>,
}

fn pass<T>(_: &T) -> Result<Prepared, Box<dyn Error + Send + Sync>> {
    Ok(Prepared::default())
}

fn space(bin: &Binned<u64>) -> u64 {
    let shared = bin.shared().iter().map(|group| group.allocated);
    bin.items()
        .iter()
        .map(|item| item.space())
        .chain(shared)
        .sum()
}

impl Pc {
    /// As `gigasift-win` does: the groups that the items take from, of which no other member is
    /// as the scan of the operation had it.
    fn lost_since(&self, second: &FinalPlan<'_>) -> Vec<LostCopies> {
        let tree = second.tree();
        let items = second.items().iter();
        let paths: Vec<_> = items.map(|item| tree.path(item.node)).collect();
        let disk = self.disk.borrow();
        let noted = self.noted.borrow();
        let groups = noted.iter().enumerate().filter_map(|(group, members)| {
            let taken = |member: &String| {
                paths
                    .iter()
                    .any(|path| crate::show::joined(path.clone()) == *member)
            };
            let stays = |member: &String| {
                let now = disk.entries.get(member);
                !taken(member) && now.is_some_and(|state| state.modified == 1)
            };
            if !members.iter().any(taken) || members.iter().any(stays) {
                return None;
            }
            let owned = |path: &Vec<&[u8]>| path.iter().map(|name| name.to_vec()).collect();
            let items = paths.iter().filter(|path| {
                let path = crate::show::joined((*path).clone());
                members.contains(&path)
            });
            Some(LostCopies {
                group,
                items: items.map(owned).collect(),
                members: Vec::new(),
            })
        });
        groups.collect()
    }
}

impl<'a> Engine for &'a Pc {
    /// One for each drive, with the folder around the items.
    fn roots(&self, paths: &[PathBuf]) -> (Vec<Located>, Vec<(PathBuf, io::Error)>) {
        let mut drives: Vec<Located> = Vec::new();
        let mut failed = Vec::new();
        for typed in paths {
            let text = typed.to_str().unwrap();
            let why = if text.contains(['*', '?']) {
                Refusal::Wildcard
            } else if text.len() == 3 {
                Refusal::Root
            } else if !self.disk.borrow().entries.contains_key(text) {
                Refusal::Nothing
            } else {
                let folder = typed.parent().unwrap();
                let same = drives
                    .iter_mut()
                    .find(|drive| drive.root.to_str().unwrap()[..3] == text[..3]);
                match same {
                    Some(drive) => {
                        let around = drive.root.ancestors();
                        let around = around.filter(|above| folder.starts_with(above));
                        drive.root = around
                            .max_by_key(|above| above.as_os_str().len())
                            .unwrap()
                            .to_owned();
                        drive.items.push(typed.clone());
                    }
                    None => drives.push(Located {
                        root: folder.to_owned(),
                        items: vec![typed.clone()],
                    }),
                }
                continue;
            };
            failed.push((typed.clone(), io::Error::from(why)));
        }
        (drives, failed)
    }

    fn volume_of(&self, path: &Path) -> Result<Volume, ScanError> {
        let root = path.to_str().unwrap()[..3].to_owned();
        let free = self.free_on.get(&root).copied().or(self.free_space);
        Ok(Volume {
            root,
            label: String::new(),
            file_system: "NTFS".to_owned(),
            volume_id: 7,
            total: 1 << 40,
            free: free.unwrap_or(1 << 39),
            kind: DriveKind::Fixed,
            rotational: None,
        })
    }

    fn method_for(&self, target: &Target) -> Method {
        method_for(target, self.elevated)
    }

    fn open_unsaved(
        &self,
        target: &Target,
        progress: &Progress,
        on_fallback: impl Fn(&ScanError) + Send + Sync + 'static,
    ) -> Result<Opened, ScanError> {
        let root = match target {
            Target::Volume(volume) => volume.root.clone(),
            Target::Folder(folder) => folder.to_str().unwrap().to_owned(),
        };
        let broken = self.no_index || self.no_index_of.is_some_and(|of| root.starts_with(of));
        let falls_back = broken && self.method_for(target) == Method::FileIndex;
        if falls_back {
            on_fallback(&ScanError::AccessDenied);
            // The folders of the volume are walked through instead, unless it is cancelled.
            if progress.is_cancelled() {
                return Err(ScanError::Cancelled);
            }
            self.note(format!("walk {root}"));
        } else {
            self.note(format!("scan {root}"));
        }
        if progress.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        if self.unscannable.borrow().contains(&root) {
            return Err(ScanError::AccessDenied);
        }
        Ok(Opened {
            outcome: ScanOutcome {
                tree: self.tree(&root),
                meta: SnapshotMeta {
                    volume_id: 7,
                    taken_at: 1,
                    cursor: Vec::new(),
                },
                method: match falls_back {
                    true => Method::Walk,
                    false => self.method_for(target),
                },
                unreadable: self.unreadable,
                unreadable_folders: Vec::new(),
            },
            full_scan_reason: None,
            seconds: Stages::default(),
            save_due: self.save_due,
            save_error: None,
        })
    }

    fn save(&self, tree: &Tree, _: &SnapshotMeta) -> io::Result<()> {
        let root = String::from_utf8_lossy(tree.name(tree.root())).into_owned();
        self.note(format!("save {root}"));
        match self.save_fails {
            true => Err(io::Error::other("the disk is full")),
            false => Ok(()),
        }
    }

    fn protected_places(&self, tree: &Tree, _: &Path) -> Result<Protected, PlacesError> {
        let places = self.places.borrow();
        let places = places.iter().filter_map(|(path, kind)| {
            let node = node(tree, Path::new(path))?;
            Some(Place { node, kind: *kind })
        });
        Ok(Protected {
            places: places.collect(),
            missing: Vec::new(),
            applications: Vec::new(),
            share: Share::No,
            cloud_drive: false,
            in_software: false,
        })
    }

    fn platform(&self, root: &Path, _: &ScanOutcome) -> io::Result<Mounted<'a>> {
        let none = self.no_bins.contains(&drive(root));
        Ok(Mounted(self, !self.no_finding.contains(&drive(root)), none))
    }
}

impl<'a> RemovalEngine for &'a Pc {
    type Platform = Mounted<'a>;
    type Receipt = u64;
    type Operated = Operated;
    type Second<'t> = FinalPlan<'t>;

    fn unopenable(&self, tree: &Tree, node: NodeId) -> Option<String> {
        Windows.unopenable(tree, node)
    }

    fn disk_path(&self, tree: &Tree, node: NodeId) -> PathBuf {
        path(&tree.path(node)).into()
    }

    fn zip_name_key(&self, name: &[u8]) -> String {
        Windows.zip_name_key(name)
    }

    fn zip_exists(&self, destination: &Path) -> bool {
        let destination = destination.to_str().unwrap();
        let disk = self.disk.borrow();
        disk.entries
            .keys()
            .any(|at| at.eq_ignore_ascii_case(destination))
    }

    fn no_archive(&self, folder: &Path) -> Option<NoArchive> {
        self.no_zips.get(&drive(folder)).copied()
    }

    fn zip_volume(&self, folder: &Path) -> Option<(String, u64)> {
        let volume = self.volume_of(folder).ok()?;
        Some((volume.root, volume.free))
    }

    /// Half of what the folder holds.
    fn estimate(&self, folder: &Path, progress: &Progress) -> Result<u64, gigasift_archive::Error> {
        let folder = folder.to_str().unwrap();
        self.note(format!("estimate {folder}"));
        if progress.is_cancelled() {
            return Err(ErrorKind::Cancelled.into());
        }
        if self.unfit.contains(folder) {
            return Err(ErrorKind::Refused(Default::default()).into());
        }
        if self.untold.contains(folder) {
            return Err(ErrorKind::InUse(folder.into()).into());
        }
        Ok(self.holds(folder) / 2)
    }

    fn left_without_copy_by(
        &self,
        _: &Mounted<'a>,
        plan: &Plan<'_>,
        groups: &[Group],
    ) -> io::Result<Vec<usize>> {
        let tree = plan.tree();
        let holds = |group: &Group| {
            let mut members = group.members.iter();
            members.any(|&node| Some(crate::show::joined(tree.path(node)).as_str()) == self.loses)
        };
        let groups = groups.iter().enumerate();
        let takes = |group: &Group| {
            let mut items = plan.items().iter();
            items.any(|item| group.members.contains(&item.node))
        };
        let lost = groups.filter(|(_, group)| takes(group) && holds(group));
        Ok(lost.map(|(at, _)| at).collect())
    }

    fn finds_again(&self, platform: &Mounted<'a>) -> bool {
        platform.1
    }

    fn has_bin(&self, platform: &Mounted<'a>) -> bool {
        !platform.2
    }

    fn archive(&self, operated: &Operated, item: &[&[u8]]) -> Option<PathBuf> {
        let zip = operated.zips.get(&path(item))?;
        let prefix = if self.verbatim_archive { r"\\?\" } else { "" };
        Some(format!("{prefix}{zip}").into())
    }

    /// As `gigasift-win` does: an item of a group goes only while a copy that the plan leaves
    /// is as the scan has it.
    fn operate(
        &self,
        platform: &Mounted<'a>,
        plan: &Plan<'_>,
        kept_copies: &[Group],
        _consent: RemovalConsent,
        progress: &Progress,
    ) -> io::Result<Operated> {
        let root = plan.tree().name(plan.tree().root());
        let root = String::from_utf8_lossy(root).into_owned();
        self.note(format!("operate {root}"));
        self.begins(&root)?;
        let ledger = &mut Paper(self);
        let tree = plan.tree();
        self.note(format!("groups {}", kept_copies.len()));
        let members = |group: &Group| {
            let paths = group.members.iter();
            paths
                .map(|&node| crate::show::joined(tree.path(node)))
                .collect()
        };
        *self.noted.borrow_mut() = kept_copies.iter().map(members).collect();
        let chosen: Vec<_> = plan.items().iter().map(|item| item.node).collect();
        let unchanged = |node| {
            let disk = self.disk.borrow();
            let now = disk.entries.get(&crate::show::joined(tree.path(node)));
            now.is_some_and(|state| state.modified == 1)
        };
        let mut zips = HashMap::new();
        let mut zip = |item: &Item| {
            if !matches!(item.action, Action::Zip { .. }) {
                return Ok(Prepared::default());
            }
            let folder = path(&tree.path(item.node));
            let zip = format!("{folder}.zip");
            if self.unfinished.contains(&folder) {
                self.note(format!("unfinished {folder}"));
                return Err(Withheld::Partial {
                    file: format!("{zip}.part").into(),
                    why: Box::new(Withheld::Panicked("boom".to_owned())),
                }
                .into());
            }
            let written = self.holds(&folder) / 2;
            self.disk.borrow_mut().file(&zip, written);
            zips.insert(folder.clone(), zip.clone());
            self.note(format!("zipped {folder}"));
            if let Some(&cancelled) = self.zip_fails.get(&folder) {
                let why = match cancelled {
                    true => Withheld::Zip(ErrorKind::Cancelled.into()),
                    false => Withheld::NotHeld("in use".to_owned()),
                };
                return Err(Withheld::ArchiveStays {
                    archive: zip.into(),
                    why: Box::new(why),
                }
                .into());
            }
            Ok(Prepared { written })
        };
        let mut check = |item: &Item| -> Result<Prepared, Box<dyn Error + Send + Sync>> {
            let lacks = kept_copies.iter().any(|group| {
                let mut staying = group.members.iter().filter(|node| !chosen.contains(node));
                group.members.contains(&item.node) && !staying.any(|&node| unchanged(node))
            });
            match lacks {
                true => Err(Box::new(Withheld::CopyGone)),
                false => zip(item),
            }
        };
        let outcome = gigasift_actions::run(plan, platform, &mut check, ledger, progress);
        Ok(Operated {
            outcome,
            root,
            zips,
        })
    }

    fn outcome<'o>(&self, operated: &'o Operated) -> &'o Outcome<u64> {
        &operated.outcome
    }

    fn free(
        &self,
        platform: &Mounted<'a>,
        operated: Operated,
        consent: Irrevocable,
        progress: &Progress,
    ) -> Released<Operated> {
        self.note(format!("free {}", operated.root));
        let Operated {
            outcome,
            root,
            zips,
        } = operated;
        let mut lacking = Vec::new();
        // As the library does: only while the zip that stands for it is there.
        let mut check = |item: &InBin<u64>| {
            let names: Vec<&[u8]> = item.path().iter().map(Vec::as_slice).collect();
            let folder = path(&names);
            let Some(zip) = zips.get(&folder) else {
                return Ok(());
            };
            if self.lacking.contains(&folder) {
                lacking.push((item.path().to_vec(), format!("{folder} got a link")));
            }
            match self.disk.borrow().entries.contains_key(zip) {
                true => Ok(()),
                false => Err(Unkept::Archive {
                    path: zip.into(),
                    why: Altered::Missing,
                }
                .into()),
            }
        };
        let freed = gigasift_actions::free_now(
            outcome.bin,
            consent,
            platform,
            &mut check,
            &mut Paper(self),
            progress,
        );
        Released {
            rescan: Vec::new(),
            lacking,
            results: freed.results,
            freed: freed.freed,
            stopped: freed.stopped,
            left: Operated {
                outcome: Outcome {
                    in_bin: space(&freed.bin),
                    bin: freed.bin,
                    ..outcome
                },
                root,
                zips,
            },
        }
    }

    fn review_again<'t>(
        &self,
        operated: &Operated,
        guard: &Guard<'t>,
        platform: &Mounted<'a>,
        chosen: &[usize],
        _: &Progress,
    ) -> io::Result<FinalPlan<'t>> {
        let all = &operated.outcome.set_aside;
        let items: Vec<_> = chosen.iter().map(|&at| all[at].clone()).collect();
        Ok(gigasift_actions::review_set_aside(guard, &items, platform))
    }

    fn plan<'s, 't>(&self, second: &'s Self::Second<'t>) -> &'s FinalPlan<'t> {
        second
    }

    fn left_without_copy(&self, second: &FinalPlan<'_>) -> Vec<LostCopies> {
        if self.lost_copies.is_empty() {
            return self.lost_since(second);
        }
        vec![LostCopies {
            group: 0,
            items: Vec::new(),
            members: vec![self.lost_copies.concat()],
        }]
    }

    fn delete_for_good(
        &self,
        platform: &Mounted<'a>,
        second: FinalPlan<'_>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> io::Result<Outcome<u64>> {
        let root = second.tree().name(second.tree().root());
        self.note(format!("for good {}", String::from_utf8_lossy(root)));
        let ledger = &mut Paper(self);
        Ok(gigasift_actions::delete_for_good(
            second, consent, platform, &mut pass, ledger, progress,
        ))
    }
}

/// Gives its answers one by one. `None` is nobody at a terminal.
pub struct Person<'a> {
    pub pc: &'a Pc,
    pub answers: Option<VecDeque<&'static str>>,
}

impl Talk for Person<'_> {
    fn ask(&mut self, question: &str) -> io::Result<Option<String>> {
        // Something is at stake while a question waits, so that Ctrl+C is taken.
        let waiting = self.pc.interrupts.progress();
        self.pc.note(format!("ask {question}"));
        if self.pc.question_fails.get() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let Some(answers) = &mut self.answers else {
            return Ok(None);
        };
        let answer = answers.pop_front();
        let answer = answer.expect("a question that the test does not know");
        // As the terminal does: whoever has pressed Ctrl+C has said no.
        if waiting.is_cancelled() {
            return Ok(None);
        }
        self.pc.note(format!("answer {answer}"));
        Ok(Some(answer.to_owned()))
    }

    fn is_interactive(&self) -> bool {
        self.answers.is_some()
    }
}

pub struct Screen<'a> {
    pub pc: &'a Pc,
    /// `out` or `err`.
    pub name: &'static str,
}

impl Write for Screen<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let closed = match self.name {
            "out" => &self.pc.out_closed,
            _ => &self.pc.err_closed,
        };
        if closed.get() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        self.pc.note(format!("{} {text}", self.name));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// As `C:\`.
fn drive(path: &Path) -> String {
    let path = path.to_str().unwrap();
    path.get(..3).unwrap_or(path).to_owned()
}
