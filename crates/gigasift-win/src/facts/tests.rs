use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use gigasift_actions::{Place as Guarded, PlaceKind as Guard};
use gigasift_core::scan::{Progress, Scanner};
use gigasift_core::tree::{NodeId, Tree};
use gigasift_rules::{Answer, PlaceKind, Question, RuleId, suggest};
use tempfile::TempDir;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
    SetFileAttributesW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
};
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_CLOUD;
use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, FOLDERID_Profile};
use windows_sys::core::GUID;

use super::in_use::Untold;
use super::*;
use crate::junction::junction;
use crate::reparse_point::set_reparse;
use crate::walk::WalkScanner;

const USER: &str = "S-1-5-21-1-2-3-1001";
const OTHER_USER: &str = "S-1-5-21-1-2-3-1002";

/// A volume simulated in a temporary folder, with the folders of one user.
struct Sim {
    temp: TempDir,
}

impl Sim {
    fn new() -> Self {
        let sim = Self {
            temp: tempfile::tempdir().unwrap(),
        };
        for folder in [
            r"Windows\Temp",
            "Program Files",
            r"Program Files (x86)",
            "ProgramData",
            r"Users\me\AppData\Local\Temp",
            r"Users\me\AppData\Roaming",
            r"Users\me\Desktop",
            r"Users\me\Documents",
            r"Users\me\Downloads\sub",
            r"Users\me\Pictures",
            r"Users\me\Music",
            r"Users\me\.tool\packages",
            r"Users\other",
            r"Windows.old\Users",
        ] {
            fs::create_dir_all(sim.at(folder)).unwrap();
        }
        for user in [USER, OTHER_USER] {
            fs::create_dir_all(sim.at(r"$Recycle.Bin").join(user).join("deep")).unwrap();
        }
        sim
    }

    fn at(&self, path: &str) -> PathBuf {
        self.temp.path().join(path)
    }

    fn folders(&self) -> Folders {
        let me = self.at(r"Users\me");
        Folders {
            windows: self.at("Windows"),
            profile: me.clone(),
            local: me.join(r"AppData\Local"),
            roaming: me.join(r"AppData\Roaming"),
            program_data: self.at("ProgramData"),
            program_files: vec![self.at("Program Files"), self.at("Program Files (x86)")],
            desktop: Some(me.join("Desktop")),
            downloads: Some(me.join("Downloads")),
            // The videos folder is not there.
            personal: ["Documents", "Pictures", "Music", "Videos"].map(|name| Some(me.join(name))),
            user: USER.to_string(),
        }
    }

    /// The real position of a folder of the simulation, as a volume root would be.
    fn known(&self, root: &str, protected: Protected) -> (Tree, Known) {
        let root = self.at(root);
        let tree = scan(&root);
        let known = self.gather(&tree, &root, &protected);
        (tree, known)
    }

    fn gather(&self, tree: &Tree, root: &Path, protected: &Protected) -> Known {
        // The simulated volume is the temporary folder.
        let volume = real_of(self.temp.path());
        Known::gather(tree, root, &volume, protected, &[], &self.folders(), None).unwrap()
    }
}

fn real_of(path: &Path) -> PathBuf {
    real(path, true).unwrap_or_else(|| panic!("{} is not there", path.display()))
}

fn nothing_protected() -> Protected {
    Protected {
        places: Vec::new(),
        missing: Vec::new(),
        applications: Vec::new(),
        cloud_drive: false,
        share: Share::No,
        in_software: false,
    }
}

fn scan(root: &Path) -> Tree {
    let scanner = WalkScanner {
        root: root.to_path_buf(),
        threads: 2,
    };
    scanner.scan(&Progress::default()).unwrap().tree
}

fn node(tree: &Tree, path: &str) -> NodeId {
    path.split('\\')
        .filter(|name| !name.is_empty())
        .fold(tree.root(), |folder, name| {
            tree.children(folder)
                .find(|&child| tree.name(child) == name.as_bytes())
                .unwrap_or_else(|| panic!("{name} of {path} is not in the tree"))
        })
}

fn kinds(tree: &Tree, known: &Known, path: &str) -> Vec<PlaceKind> {
    let at = node(tree, path);
    let found = known.places.iter().filter(|place| place.node == at);
    found.map(|place| place.kind).collect()
}

fn make_sparse(path: &Path) {
    let file = OpenOptions::new().write(true).open(path).unwrap();
    let mut written = 0;
    // SAFETY: the handle is open for writing; no input and no output.
    let set = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(set, 0, "{}", std::io::Error::last_os_error());
}

fn set_attributes(path: &Path, attributes: u32) {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is null-terminated.
    assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) }, 0);
}

fn age(path: &Path, days: u64) {
    let then = SystemTime::now() - Duration::from_secs(days * 86_400);
    let mut options = OpenOptions::new();
    options.access_mode(FILE_WRITE_ATTRIBUTES);
    // Folders have dates too.
    options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    options.open(path).unwrap().set_modified(then).unwrap();
}

#[test]
fn the_folders_of_the_user_are_placed_where_they_lie() {
    use PlaceKind::*;
    let sim = Sim::new();
    let (tree, known) = sim.known("", nothing_protected());

    for (path, kind) in [
        (r"Windows", Windows),
        (r"Windows\Temp", Temp),
        (r"Program Files", Programs),
        (r"Program Files (x86)", Programs),
        (r"ProgramData", SharedData),
        (r"Users\me", Profile),
        (r"Users\me\AppData\Local", LocalData),
        (r"Users\me\AppData\Local\Temp", Temp),
        (r"Users\me\AppData\Roaming", RoamingData),
        (r"Users\me\Desktop", Desktop),
        (r"Users\me\Downloads", Downloads),
        (r"Users\me\Documents", Personal),
        (r"Users\me\Pictures", Personal),
        (r"Users\me\Music", Personal),
    ] {
        assert_eq!(kinds(&tree, &known, path), [kind], "{path}");
    }
    let bin = |user: &str| format!(r"$Recycle.Bin\{user}");
    assert_eq!(kinds(&tree, &known, &bin(USER)), [RecycleBin]);
    assert_eq!(kinds(&tree, &known, &bin(OTHER_USER)), [OtherProfile]);
    assert_eq!(kinds(&tree, &known, "$Recycle.Bin"), []);
    assert!(known.whole_volume);
    assert!(!known.cloud_drive);
}

#[test]
fn a_temporary_folder_that_is_a_link_is_not_temporary() {
    let sim = Sim::new();
    let temp = sim.at(r"Users\me\AppData\Local\Temp");
    fs::remove_dir(&temp).unwrap();
    junction(&temp, &sim.at(r"Users\me\Documents"));

    let (tree, known) = sim.known("", nothing_protected());

    assert_eq!(
        kinds(&tree, &known, r"Users\me\Documents"),
        [PlaceKind::Personal]
    );
}

#[test]
fn what_protection_says_of_profiles_and_synced_folders_is_passed_on() {
    let sim = Sim::new();
    let tree = scan(sim.temp.path());
    let mut protected = nothing_protected();
    protected.places = vec![
        Guarded {
            node: node(&tree, r"Users\other"),
            kind: Guard::OtherProfile,
        },
        Guarded {
            node: node(&tree, r"Users\me\Pictures"),
            kind: Guard::Synced,
        },
        Guarded {
            node: node(&tree, r"Windows"),
            kind: Guard::Locked,
        },
    ];
    protected.cloud_drive = true;

    let known = sim.gather(&tree, sim.temp.path(), &protected);

    assert_eq!(
        kinds(&tree, &known, r"Users\other"),
        [PlaceKind::OtherProfile]
    );
    assert_eq!(
        kinds(&tree, &known, r"Users\me\Pictures"),
        [PlaceKind::Personal, PlaceKind::Synced]
    );
    // What only the actions care about says nothing here.
    assert_eq!(kinds(&tree, &known, "Windows"), [PlaceKind::Windows]);
    assert!(known.cloud_drive);
}

#[test]
fn a_scan_inside_a_place_has_its_root_marked() {
    use PlaceKind::*;
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Users\me\AppData\Local\Temp\job\part")).unwrap();
    fs::create_dir_all(sim.at(r"Windows\Temp\job")).unwrap();
    fs::create_dir_all(sim.at(r"Users\me\AppData\Local\Vendor")).unwrap();
    fs::create_dir_all(sim.at(r"Users\me\AppData\LocalLow")).unwrap();
    let mine = format!(r"$Recycle.Bin\{USER}");
    let theirs = format!(r"$Recycle.Bin\{OTHER_USER}\deep");
    let mine_deep = format!(r"$Recycle.Bin\{USER}\deep");
    for (root, expected) in [
        // Only what is at the first level of a temporary folder is judged.
        (r"Users\me\AppData\Local\Temp\job", vec![]),
        (r"Users\me\AppData\Local\Temp\job\part", vec![]),
        (r"Windows\Temp\job", vec![]),
        (r"Users\me\AppData\Local\Temp", vec![Temp]),
        (r"Users\me\AppData\Local", vec![LocalData]),
        // Below a closed place its own rows would read from the wrong start.
        (r"Users\me\AppData\Local\Vendor", vec![OtherProfile]),
        (r"Users\me\AppData\LocalLow", vec![OtherProfile]),
        (r"Users\me\AppData", vec![OtherProfile]),
        (r"Users\me\.tool\packages", vec![OtherProfile]),
        (r"Windows.old\Users", vec![OtherProfile]),
        (r"Windows.old", vec![OtherProfile]),
        (mine.as_str(), vec![RecycleBin]),
        (mine_deep.as_str(), vec![OtherProfile]),
        (theirs.as_str(), vec![OtherProfile]),
        // The first level of Downloads is not found further down.
        (r"Users\me\Downloads\sub", vec![]),
        (r"Users\me\Downloads", vec![Downloads]),
    ] {
        let (tree, known) = sim.known(root, nothing_protected());
        assert_eq!(kinds(&tree, &known, ""), expected, "{root}");
        assert!(!known.whole_volume, "{root}");
    }
}

#[test]
fn nothing_is_proposed_from_a_root_inside_a_closed_place() {
    let sim = Sim::new();
    // Ordinary data under a name that, in the shared data of Windows, holds crash reports.
    let report = r"Users\me\AppData\Local\Vendor\Microsoft\Windows\WER\ReportArchive\AppCrash_x";
    fs::create_dir_all(sim.at(report)).unwrap();
    let file = sim.at(report).join("export");
    fs::write(&file, vec![1; 100_000]).unwrap();
    age(&file, 40);
    age(&sim.at(report), 40);

    let (tree, known) = sim.known(r"Users\me\AppData\Local\Vendor", nothing_protected());
    let outcome = known.with_facts(&[], |facts| suggest(&tree, facts));

    assert!(outcome.suggestions.is_empty(), "{:?}", outcome.suggestions);
    assert!(outcome.questions.is_empty(), "{:?}", outcome.questions);
}

#[test]
fn a_recycle_bin_that_is_a_link_is_none() {
    let sim = Sim::new();
    let exports = sim.at("Exports");
    fs::create_dir_all(exports.join(USER)).unwrap();
    fs::remove_dir_all(sim.at("$Recycle.Bin")).unwrap();
    junction(&sim.at("$Recycle.Bin"), &exports);

    let (tree, known) = sim.known("", nothing_protected());
    assert_eq!(kinds(&tree, &known, &format!(r"Exports\{USER}")), []);
    let (tree, known) = sim.known(&format!(r"Exports\{USER}"), nothing_protected());
    assert_eq!(kinds(&tree, &known, ""), []);
}

#[test]
fn the_folder_of_a_user_in_the_bin_that_is_a_link_is_none() {
    let sim = Sim::new();
    let mine = sim.at("$Recycle.Bin").join(USER);
    fs::remove_dir_all(&mine).unwrap();
    junction(&mine, &sim.at(r"Users\me\Documents"));

    let (tree, known) = sim.known("", nothing_protected());

    assert_eq!(kinds(&tree, &known, &format!(r"$Recycle.Bin\{USER}")), []);
}

#[test]
fn a_folder_that_windows_cannot_name_is_left_out() {
    let sim = Sim::new();
    let me = sim.at(r"Users\me");
    let unnamed =
        |id: &GUID| (id.data1, id.data4) == (FOLDERID_Downloads.data1, FOLDERID_Downloads.data4);
    let found = known_folders(&|id| {
        let profile = (id.data1, id.data4) == (FOLDERID_Profile.data1, FOLDERID_Profile.data4);
        let path = if profile {
            me.clone()
        } else {
            sim.at("elsewhere")
        };
        Ok((!unnamed(id)).then_some(path))
    })
    .unwrap();
    // What protects the places still takes the usual one.
    assert!(found.folders.contains(&me.join("Downloads")));
    let folders = Folders::from(found, USER.to_string());
    let tree = scan(sim.temp.path());
    let volume = real_of(sim.temp.path());
    let known = Known::gather(
        &tree,
        sim.temp.path(),
        &volume,
        &nothing_protected(),
        &[],
        &folders,
        None,
    )
    .unwrap();

    assert_eq!(kinds(&tree, &known, r"Users\me\Downloads"), []);
    let passing = passage(&tree, &volume, &folders);
    assert!(!passing.contains(&node(&tree, r"Users\me\Downloads")));
}

#[test]
fn an_old_temporary_file_is_proposed_once_known_to_be_closed() {
    let sim = Sim::new();
    let file = sim.at(r"Users\me\AppData\Local\Temp\old.log");
    fs::write(&file, vec![1; 100_000]).unwrap();
    age(&file, 30);
    let (tree, known) = sim.known("", nothing_protected());
    let target = node(&tree, r"Users\me\AppData\Local\Temp\old.log");

    let asked = known.with_facts(&[], |facts| suggest(&tree, facts));
    assert!(asked.questions.contains(&Question::InUse(target)));
    let answer = known
        .answer(&tree, &Question::InUse(target), later())
        .unwrap();
    assert_eq!(answer, Answer::InUse(target, false));
    let outcome = known.with_facts(&[answer], |facts| suggest(&tree, facts));

    let temp = outcome.suggestions.iter();
    let temp: Vec<_> = temp.filter(|s| s.rule == RuleId::TempFiles).collect();
    assert_eq!(temp[0].nodes, [target]);
}

#[test]
fn git_tells_what_it_tracks_of_a_scanned_folder() {
    let (temp, repository) = super::git::tests::scene(&["src/main.rs"]);
    for folder in ["src", "built"] {
        fs::create_dir_all(repository.join(folder)).unwrap();
    }
    let sim = Sim::new();
    let tree = scan(temp.path());
    let known = sim.gather(&tree, temp.path(), &nothing_protected());

    for (folder, tracked) in [(r"repo\src", true), (r"repo\built", false)] {
        let node = node(&tree, folder);
        let answer = known.answer(&tree, &Question::Versioned(node), later());
        assert_eq!(answer, Some(Answer::Versioned(node, tracked)), "{folder}");
    }
}

#[test]
fn a_node_that_is_not_in_the_tree_gets_no_answer() {
    let sim = Sim::new();
    let (tree, known) = sim.known("", nothing_protected());
    let lost = NodeId(u32::MAX);
    assert_eq!(known.answer(&tree, &Question::InUse(lost), later()), None);
}

#[test]
fn the_folders_of_passage_are_downloads_desktop_and_temporary_ones() {
    let sim = Sim::new();
    let tree = scan(sim.temp.path());
    let mut expected = [
        r"Users\me\Downloads",
        r"Users\me\Desktop",
        r"Users\me\AppData\Local\Temp",
        r"Windows\Temp",
    ]
    .map(|path| node(&tree, path));
    expected.sort_unstable_by_key(|node| node.0);

    let found = passage(&tree, &real_of(sim.temp.path()), &sim.folders());
    assert_eq!(found, expected);

    // Every file of a scan made inside one is passing through.
    let inside = sim.at(r"Users\me\Downloads\sub");
    let tree = scan(&inside);
    assert_eq!(
        passage(&tree, &real_of(&inside), &sim.folders()),
        [tree.root()]
    );
}

/// Time enough for any question of these tests.
fn later() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

/// What is said of `node` being in use.
fn answered(known: &Known, tree: &Tree, node: NodeId) -> Option<bool> {
    match known.answer(tree, &Question::InUse(node), later()) {
        Some(Answer::InUse(of, open)) => {
            assert_eq!(of, node);
            Some(open)
        }
        None => None,
        other => panic!("{other:?}"),
    }
}

/// A scan of `folder` and what tells of it, ready to be asked.
struct Scanned {
    sim: Sim,
    tree: Tree,
    root: PathBuf,
}

impl Scanned {
    fn of(folder: &Path) -> Self {
        Self {
            sim: Sim::new(),
            tree: scan(folder),
            root: folder.to_path_buf(),
        }
    }

    fn in_use(&self, path: &str) -> Option<bool> {
        let known = self
            .sim
            .gather(&self.tree, &self.root, &nothing_protected());
        answered(&known, &self.tree, node(&self.tree, path))
    }
}

#[test]
fn files_that_nobody_holds_are_not_in_use() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join(r"job\a\b")).unwrap();
    fs::write(folder.path().join(r"job\a\b\file"), b"x").unwrap();
    let fixed = folder.path().join(r"job\fixed");
    fs::write(&fixed, b"x").unwrap();
    set_attributes(&fixed, FILE_ATTRIBUTE_READONLY);

    let scanned = Scanned::of(folder.path());
    let answers = [scanned.in_use("job"), scanned.in_use(r"job\fixed")];
    set_attributes(&fixed, FILE_ATTRIBUTE_NORMAL);

    assert_eq!(answers, [Some(false), Some(false)]);
}

#[test]
fn a_file_held_by_another_program_anywhere_inside_is_in_use() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join(r"job\a\b")).unwrap();
    let file = folder.path().join(r"job\a\b\file");
    fs::write(&file, b"x").unwrap();
    let scanned = Scanned::of(folder.path());

    // As `File::open` shares: others may read, write and delete meanwhile.
    let holder = Probe::holding(&file);
    assert_eq!(scanned.in_use("job"), Some(true));
    assert_eq!(scanned.in_use(r"job\a\b\file"), Some(true));
    holder.stop();
    assert_eq!(scanned.in_use("job"), Some(false));
}

#[test]
fn a_mapped_file_is_in_use_after_its_handle_is_closed() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join("job")).unwrap();
    let file = folder.path().join(r"job\mapped");
    fs::write(&file, b"x").unwrap();
    let scanned = Scanned::of(folder.path());

    let mapper = Probe::mapping(&file);
    assert_eq!(scanned.in_use("job"), Some(true));
    mapper.stop();
}

#[test]
fn what_this_program_holds_does_not_count() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join("job")).unwrap();
    let file = folder.path().join(r"job\file");
    fs::write(&file, b"x").unwrap();
    let scanned = Scanned::of(folder.path());
    let mut options = OpenOptions::new();
    options.read(true).share_mode(FILE_SHARE_READ);
    let _held = options.open(&file).unwrap();

    assert_eq!(scanned.in_use("job"), Some(false));
}

#[test]
fn asking_never_keeps_another_program_out() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join("job")).unwrap();
    let file = folder.path().join(r"job\file");
    fs::write(&file, b"x").unwrap();
    let scanned = Scanned::of(folder.path());
    let known = scanned
        .sim
        .gather(&scanned.tree, &scanned.root, &nothing_protected());
    let job = node(&scanned.tree, "job");
    let stop = AtomicBool::new(false);
    // Lets others read and write, not delete, as programs often do.
    let refused = std::thread::scope(|scope| {
        let other = scope.spawn(|| {
            let mut options = OpenOptions::new();
            options
                .read(true)
                .write(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
            let mut refused = 0;
            while !stop.load(Ordering::Relaxed) {
                let violation = |error: std::io::Error| error.raw_os_error() == Some(32);
                refused += u32::from(options.open(&file).is_err_and(violation));
            }
            refused
        });
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            answered(&known, &scanned.tree, job);
        }
        stop.store(true, Ordering::Relaxed);
        other.join().unwrap()
    });

    assert_eq!(refused, 0);
}

#[test]
fn a_file_that_is_away_is_not_opened_and_leaves_no_answer() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join("job")).unwrap();
    let file = folder.path().join(r"job\away");
    fs::write(&file, b"x").unwrap();
    set_attributes(&file, FILE_ATTRIBUTE_OFFLINE);
    let scanned = Scanned::of(folder.path());

    let answer = scanned.in_use("job");
    set_attributes(&file, FILE_ATTRIBUTE_NORMAL);

    assert_eq!(answer, None);
}

#[test]
fn a_placeholder_that_only_its_tag_tells_is_not_opened() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join("job")).unwrap();
    let file = folder.path().join(r"job\placeholder");
    fs::write(&file, b"x").unwrap();
    make_sparse(&file);
    set_reparse(&file, IO_REPARSE_TAG_CLOUD);
    let scanned = Scanned::of(folder.path());

    assert_eq!(scanned.in_use("job"), None);
}

#[test]
fn links_are_not_followed() {
    let folder = tempfile::tempdir().unwrap();
    let inside = folder.path().join("inside");
    let outside = folder.path().join("outside");
    fs::create_dir_all(&inside).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("file"), b"x").unwrap();
    junction(&inside.join("link"), &outside);
    let scanned = Scanned::of(folder.path());
    let holder = Probe::holding(&outside.join("file"));

    assert_eq!(scanned.in_use("inside"), Some(false));
    holder.stop();
}

#[test]
fn another_item_in_the_place_of_the_scanned_one_gets_no_answer() {
    let folder = tempfile::tempdir().unwrap();
    for name in ["job", "idle"] {
        fs::create_dir_all(folder.path().join(name)).unwrap();
    }
    for name in ["gone", "replaced"] {
        fs::write(folder.path().join(name), b"x").unwrap();
    }
    let scanned = Scanned::of(folder.path());

    fs::remove_file(folder.path().join("gone")).unwrap();
    assert_eq!(scanned.in_use("gone"), None);

    fs::rename(folder.path().join("replaced"), folder.path().join("moved")).unwrap();
    fs::write(folder.path().join("replaced"), b"x").unwrap();
    assert_eq!(scanned.in_use("replaced"), None);

    fs::rename(folder.path().join("job"), folder.path().join("job-old")).unwrap();
    junction(&folder.path().join("job"), &folder.path().join("idle"));
    assert_eq!(scanned.in_use("job"), None);
}

#[test]
fn past_the_time_given_use_is_not_known() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join("job")).unwrap();
    for file in [r"job\file", "single", "gone"] {
        fs::write(folder.path().join(file), b"x").unwrap();
    }
    let scanned = Scanned::of(folder.path());
    let known = scanned
        .sim
        .gather(&scanned.tree, &scanned.root, &nothing_protected());
    fs::remove_file(folder.path().join("gone")).unwrap();
    let asked = |path| {
        let node = node(&scanned.tree, path);
        let question = Question::InUse(node);
        (node, known.answer(&scanned.tree, &question, Instant::now()))
    };

    for path in ["job", "single"] {
        let (node, answer) = asked(path);
        assert_eq!(answer, Some(Answer::InUseUnknown(node)), "{path}");
    }
    // What could not be checked in any time gets no answer.
    assert_eq!(asked("gone").1, None);
}

#[test]
fn a_folder_with_too_many_entries_is_not_known() {
    let folder = tempfile::tempdir().unwrap();
    // Folders count as files do: each is asked about.
    for number in 0..in_use::MOST_ENTRIES {
        fs::create_dir_all(folder.path().join("job").join(number.to_string())).unwrap();
    }

    let scanned = Scanned::of(folder.path());
    let known = scanned
        .sim
        .gather(&scanned.tree, &scanned.root, &nothing_protected());
    let job = node(&scanned.tree, "job");
    assert_eq!(
        known.answer(&scanned.tree, &Question::InUse(job), later()),
        Some(Answer::InUseUnknown(job))
    );
}

#[test]
fn a_zip_is_estimated_without_the_folders_to_be_removed() {
    let folder = tempfile::tempdir().unwrap();
    let project = folder.path().join("project");
    fs::create_dir_all(project.join("built")).unwrap();
    fs::write(project.join("text"), vec![b'a'; 200_000]).unwrap();
    // What does not shrink, and would keep the folder from being archived.
    let kept = project.join(r"built\output");
    fs::write(&kept, b"x").unwrap();
    fs::hard_link(&kept, folder.path().join("second-name")).unwrap();
    let sim = Sim::new();
    let tree = scan(folder.path());
    let known = sim.gather(&tree, folder.path(), &nothing_protected());
    let chosen = node(&tree, "project");

    let without = vec![node(&tree, r"project\built")];
    let question = Question::ZipSaving {
        folder: chosen,
        without,
    };
    let Some(Answer::ZipSaving {
        folder: answered,
        archive_bytes,
    }) = known.answer(&tree, &question, later())
    else {
        panic!("no estimate");
    };
    assert_eq!(answered, chosen);
    assert!(
        (1..20_000).contains(&archive_bytes),
        "{archive_bytes} bytes"
    );

    // A file with two names cannot be archived faithfully.
    let whole = Question::ZipSaving {
        folder: chosen,
        without: Vec::new(),
    };
    assert_eq!(
        known.answer(&tree, &whole, later()),
        Some(Answer::ZipRefused(chosen))
    );
}

#[test]
fn an_estimate_stops_with_the_progress_it_was_given() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join("project")).unwrap();
    fs::write(folder.path().join("project").join("file"), b"x").unwrap();
    let sim = Sim::new();
    let tree = scan(folder.path());
    let stop = Arc::new(Progress::default());
    let known = sim
        .gather(&tree, folder.path(), &nothing_protected())
        .stopping_with(stop.clone());
    let question = Question::ZipSaving {
        folder: node(&tree, "project"),
        without: Vec::new(),
    };
    assert!(known.answer(&tree, &question, later()).is_some());

    stop.cancel();

    assert_eq!(known.answer(&tree, &question, later()), None);
}

#[test]
fn a_file_that_is_only_away_for_now_gets_no_answer_for_its_zip() {
    let folder = tempfile::tempdir().unwrap();
    let project = folder.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let file = project.join("away");
    fs::write(&file, b"x").unwrap();
    set_attributes(&file, FILE_ATTRIBUTE_OFFLINE);
    let sim = Sim::new();
    let tree = scan(folder.path());
    let known = sim.gather(&tree, folder.path(), &nothing_protected());
    let chosen = node(&tree, "project");
    let question = Question::ZipSaving {
        folder: chosen,
        without: Vec::new(),
    };

    let away = known.answer(&tree, &question, later());
    // With something that stays as it is, the folder cannot be archived either way.
    fs::hard_link(&file, folder.path().join("second-name")).unwrap();
    fs::write(project.join("other"), b"x").unwrap();
    fs::hard_link(project.join("other"), folder.path().join("third-name")).unwrap();
    let kept = known.answer(&tree, &question, later());
    set_attributes(&file, FILE_ATTRIBUTE_NORMAL);

    assert_eq!(away, None);
    assert_eq!(kept, Some(Answer::ZipRefused(chosen)));
}

#[test]
fn a_folder_with_a_file_being_written_gets_no_answer_for_its_zip() {
    let folder = tempfile::tempdir().unwrap();
    let project = folder.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("log"), b"x").unwrap();
    let _writer = OpenOptions::new()
        .append(true)
        .open(project.join("log"))
        .unwrap();
    let sim = Sim::new();
    let tree = scan(folder.path());
    let known = sim.gather(&tree, folder.path(), &nothing_protected());

    let question = Question::ZipSaving {
        folder: node(&tree, "project"),
        without: Vec::new(),
    };
    assert_eq!(known.answer(&tree, &question, later()), None);
}

#[test]
fn the_facts_of_this_pc_can_be_read() {
    let folder = tempfile::tempdir().unwrap();
    let tree = scan(folder.path());
    let protected = crate::act::places::protected_places(&tree, folder.path()).unwrap();
    let known = Known::of(&tree, folder.path(), &protected, &[tree.root()]).unwrap();

    assert!(!known.whole_volume);
    known.with_facts(&[], |facts| {
        assert_eq!(facts.unreadable, [tree.root()]);
        let running = facts.running.unwrap();
        let own = std::env::current_exe().unwrap();
        let own = own.file_name().unwrap().to_str().unwrap();
        assert!(running.iter().any(|name| name.eq_ignore_ascii_case(own)));
    });
}

const PROBE: &str = "GIGASIFT_FACTS_PROBE";
const HOLD: &str = "GIGASIFT_FACTS_HOLD";
const MAP: &str = "GIGASIFT_FACTS_MAP";

/// The other side of the tests that need a second process: it opens or maps what it is told,
/// says that it runs, and waits for its input to end.
#[test]
fn probe_waits_when_asked() {
    if std::env::var_os(PROBE).is_none() {
        return;
    }
    let _held = std::env::var_os(HOLD).map(|path| File::open(path).unwrap());
    if let Some(path) = std::env::var_os(MAP) {
        map(Path::new(&path));
    }
    println!("running");
    let _ = std::io::stdin().read(&mut [0]);
}

/// Maps the file for as long as this process lives, and keeps no handle of it.
fn map(path: &Path) {
    let file = File::open(path).unwrap();
    // SAFETY: the handle is open, with no descriptor and no name.
    let mapping = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null(),
            PAGE_READONLY,
            0,
            0,
            std::ptr::null(),
        )
    };
    assert!(!mapping.is_null());
    // SAFETY: the mapping was just made; the view keeps it until the process ends.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0) };
    assert!(!view.Value.is_null());
    // SAFETY: closed once.
    unsafe { CloseHandle(mapping) };
}

struct Probe(Child);

impl Probe {
    /// A copy of this test program in `folder`, under a name of its own, running in `cwd`.
    fn start(folder: &Path, cwd: &Path) -> (Self, String) {
        let name = format!("gigasift-probe-{}.exe", std::process::id());
        let program = folder.join(&name);
        fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let mut command = Command::new(&program);
        command.current_dir(cwd);
        (Self::run(command), name)
    }

    fn holding(path: &Path) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.env(HOLD, path);
        Self::run(command)
    }

    fn mapping(path: &Path) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.env(MAP, path);
        Self::run(command)
    }

    fn run(mut command: Command) -> Self {
        let mut child = command
            .args(["facts::tests::probe_waits_when_asked", "--exact"])
            .args(["--nocapture", "--quiet"])
            .env(PROBE, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // It may find its output closed when it ends.
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap().ends_with("running")));
        Self(child)
    }

    fn stop(mut self) {
        drop(self.0.stdin.take());
        self.0.wait().unwrap();
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        // Already gone after `stop`.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_running_program_is_listed_and_holds_its_file_and_its_folder() {
    let folder = tempfile::tempdir().unwrap();
    let programs = folder.path().join("programs");
    let work = folder.path().join("work");
    fs::create_dir_all(&programs).unwrap();
    fs::create_dir_all(work.join("current")).unwrap();
    let (probe, name) = Probe::start(&programs, &work.join("current"));
    let scanned = Scanned::of(folder.path());

    let running = running::running().unwrap();
    assert!(running.contains(&name), "{name}");
    // It runs from the one, and works in the other.
    assert_eq!(scanned.in_use("programs"), Some(true));
    assert_eq!(scanned.in_use("work"), Some(true));
    probe.stop();

    let start = Instant::now();
    while running::running().unwrap().contains(&name) {
        assert!(start.elapsed() < Duration::from_secs(10), "still listed");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(scanned.in_use("work"), Some(false));
}

/// What is said of one item alone.
fn used(entries: &in_use::Entries, deadline: Instant) -> Result<bool, Untold> {
    let items = [Ok(entries)].into_iter();
    in_use::used_each(items, deadline, &Progress::default())[0]
}

fn open_folder(path: &Path) -> File {
    let mut options = OpenOptions::new();
    options.access_mode(in_use::FOLDER_ACCESS);
    options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    options.open(path).unwrap()
}

#[test]
fn what_vanishes_is_beyond_the_limit_or_takes_too_long_gets_no_answer() {
    let folder = tempfile::tempdir().unwrap();
    for name in ["one", "two", "three"] {
        fs::write(folder.path().join(name), b"x").unwrap();
    }
    let later = Instant::now() + Duration::from_secs(60);
    let listed = |most, deadline| in_use::entries(open_folder(folder.path()), most, deadline);

    // The folder and its three files.
    assert_eq!(listed(3, later).err(), Some(Untold::TooMuch));
    assert_eq!(listed(4, Instant::now()).err(), Some(Untold::TooMuch));
    let entries = listed(4, later).unwrap();
    assert_eq!(used(&entries, later), Ok(false));
    assert_eq!(used(&entries, Instant::now()), Err(Untold::TooMuch));
    fs::remove_file(folder.path().join("two")).unwrap();
    assert_eq!(used(&entries, later), Err(Untold::Doubt));
}

/// Single files of `folder`, then one folder of `inside` files, ready to be asked about.
fn items(folder: &Path, single: usize, inside: usize) -> Vec<Result<in_use::Entries, Untold>> {
    let job = folder.join("job");
    fs::create_dir_all(&job).unwrap();
    for number in 0..inside {
        fs::write(job.join(number.to_string()), b"x").unwrap();
    }
    let mut items = Vec::new();
    for number in 0..single {
        let file = folder.join(number.to_string());
        fs::write(&file, b"x").unwrap();
        items.push(in_use::entries(File::open(file).unwrap(), 1, later()));
    }
    let most = in_use::MOST_ENTRIES;
    items.push(in_use::entries(open_folder(&job), most, later()));
    items
}

#[test]
fn questions_of_several_items_are_under_way_together_and_never_more_than_the_limit() {
    let folder = tempfile::tempdir().unwrap();
    let under_way = AtomicUsize::new(0);
    let most = AtomicUsize::new(0);
    let asked = AtomicUsize::new(0);
    let ask = |_: &File| {
        most.fetch_max(
            under_way.fetch_add(1, Ordering::SeqCst) + 1,
            Ordering::SeqCst,
        );
        std::thread::sleep(Duration::from_millis(30));
        under_way.fetch_sub(1, Ordering::SeqCst);
        asked.fetch_add(1, Ordering::SeqCst);
        Ok(false)
    };
    // Single files only: each of them is one question.
    let mut single = items(folder.path(), 24, 0);
    single.pop();

    let found = in_use::used_each_by(single.into_iter(), later(), &Progress::default(), &ask);

    assert_eq!(found, [Ok(false); 24]);
    assert_eq!(asked.load(Ordering::SeqCst), 24);
    let most_single = most.swap(0, Ordering::SeqCst);
    assert!(
        (2..=in_use::THREADS).contains(&most_single),
        "{most_single}"
    );

    let other = tempfile::tempdir().unwrap();
    let mixed = items(other.path(), 8, 40);
    in_use::used_each_by(mixed.into_iter(), later(), &Progress::default(), &ask);
    let most_mixed = most.load(Ordering::SeqCst);
    assert!(most_mixed <= in_use::THREADS, "{most_mixed}");
}

#[test]
fn what_is_not_asked_to_the_end_is_never_said_to_be_free() {
    let folder = tempfile::tempdir().unwrap();
    let mut all = items(folder.path(), 3, 40);
    // The folder first, so that the others come after the stop.
    all.rotate_right(1);
    let stop = Progress::default();
    let ask = |_: &File| {
        stop.cancel();
        Ok(false)
    };

    let found = in_use::used_each_by(all.into_iter(), later(), &stop, &ask);

    assert_eq!(found, [Err(Untold::TooMuch); 4]);
}

#[test]
fn each_of_several_items_has_its_own_answer() {
    let folder = tempfile::tempdir().unwrap();
    for file in ["held", "free", "gone"] {
        fs::write(folder.path().join(file), b"x").unwrap();
    }
    let scanned = Scanned::of(folder.path());
    let known = scanned
        .sim
        .gather(&scanned.tree, &scanned.root, &nothing_protected());
    let [held, free, gone] = ["held", "free", "gone"].map(|path| node(&scanned.tree, path));
    fs::remove_file(folder.path().join("gone")).unwrap();
    let holder = Probe::holding(&folder.path().join("held"));

    let nodes = [held, gone, free, NodeId(u32::MAX)];
    let told = known.answers_in_use(&scanned.tree, &nodes, later());
    let late = known.answers_in_use(&scanned.tree, &nodes, Instant::now());
    drop(holder);

    assert_eq!(
        told,
        [Answer::InUse(held, true), Answer::InUse(free, false)]
    );
    assert_eq!(
        late,
        [Answer::InUseUnknown(held), Answer::InUseUnknown(free)]
    );
}

#[test]
fn what_is_away_by_the_time_it_is_asked_about_gets_no_answer() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("log");
    fs::write(&file, b"x").unwrap();
    let later = later();
    let listed = |path: File| in_use::entries(path, 10, later).ok().unwrap();
    let whole = listed(open_folder(folder.path()));
    let single = listed(File::open(&file).unwrap());

    set_attributes(&file, FILE_ATTRIBUTE_OFFLINE);
    let answers = [used(&whole, later), used(&single, later)];
    set_attributes(&file, FILE_ATTRIBUTE_NORMAL);

    assert_eq!(answers, [Err(Untold::Doubt); 2]);
}

#[test]
fn a_root_on_a_server_is_not_opened_to_be_asked_about() {
    let folder = tempfile::tempdir().unwrap();
    assert!(local_folder(folder.path()).is_some());
    // A name that no server can have: nothing is to be asked for it.
    for root in [
        r"\\gigasift.invalid\share",
        r"\\?\UNC\gigasift.invalid\share",
    ] {
        assert_eq!(local_folder(Path::new(root)), None, "{root}");
    }
}

/// Not run with the others: it says how long the largest folder that gets an answer takes.
#[test]
#[ignore = "a measure"]
fn measure_the_search_for_open_files() {
    let folder = tempfile::tempdir().unwrap();
    let count = in_use::MOST_ENTRIES - 1;
    for number in 0..count {
        fs::write(folder.path().join(number.to_string()), b"x").unwrap();
    }
    for round in ["first", "second"] {
        let start = Instant::now();
        let later = start + Duration::from_secs(600);
        let entries = in_use::entries(open_folder(folder.path()), in_use::MOST_ENTRIES, later);
        let entries = entries.unwrap_or_else(|untold| panic!("{untold:?}"));
        assert_eq!(used(&entries, later), Ok(false));
        println!("{round}: {count} files in {:?}", start.elapsed());
    }
}

#[test]
fn nothing_the_guard_would_refuse_is_proposed() {
    let sim = Sim::new();
    let temp = r"Users\me\AppData\Local\Temp";
    for name in ["own.log", "held", "free.log"] {
        let path = sim.at(temp).join(name);
        if name == "held" {
            fs::create_dir(&path).unwrap();
            fs::write(path.join("tool.exe"), vec![1; 100_000]).unwrap();
            age(&path.join("tool.exe"), 30);
        } else {
            fs::write(&path, vec![1; 100_000]).unwrap();
        }
        age(&path, 30);
    }
    let root = sim.at("");
    let tree = scan(&root);
    let at = |below: &str| node(&tree, &format!(r"{temp}\{below}"));
    let protected = |node, kind| Guarded { node, kind };
    let mut places = nothing_protected();
    places.places = vec![
        protected(at("own.log"), Guard::OwnData),
        protected(at(r"held\tool.exe"), Guard::Program),
    ];
    let known = sim.gather(&tree, &root, &places);

    let asked = known.with_facts(&[], |facts| suggest(&tree, facts));

    assert_eq!(asked.questions, [Question::InUse(at("free.log"))]);
}

#[test]
fn an_estimate_stops_at_its_time() {
    let sim = Sim::new();
    fs::create_dir(sim.at("still")).unwrap();
    fs::write(sim.at(r"still\a.bin"), vec![1; 100_000]).unwrap();
    let (tree, known) = sim.known("", nothing_protected());
    let question = Question::ZipSaving {
        folder: node(&tree, "still"),
        without: Vec::new(),
    };

    assert_eq!(known.answer(&tree, &question, Instant::now()), None);

    let counted = Arc::new(Progress::default());
    let answer = known.answer_counted(&tree, &question, later(), &counted);
    assert!(
        matches!(answer, Some(Answer::ZipSaving { .. })),
        "{answer:?}"
    );
    // What the line on the screen is told from.
    assert!(counted.items() > 0);
    assert_eq!(counted.bytes_done(), 100_000);
}

/// `zip` makes none on a network drive or on a disk that keeps no time of the last change.
#[test]
fn a_folder_that_no_zip_would_be_made_of_is_refused_before_it_is_read() {
    let sim = Sim::new();
    fs::create_dir(sim.at("still")).unwrap();
    fs::write(sim.at(r"still\a.bin"), vec![1; 100_000]).unwrap();
    let (tree, mut known) = sim.known("", nothing_protected());
    let folder = node(&tree, "still");
    let question = Question::ZipSaving {
        folder,
        without: Vec::new(),
    };
    known.no_zip = |_| true;
    let counted = Progress::default();

    let answer = known.answer_counted(&tree, &question, later(), &counted);

    assert_eq!(answer, Some(Answer::ZipRefused(folder)));
    assert_eq!(counted.items(), 0);
}

/// What `delete` would refuse for its name, or for that of a folder it lies in.
#[test]
fn nothing_by_a_name_that_cannot_be_opened_is_proposed() {
    let sim = Sim::new();
    let full = |below: &str| {
        let temp = sim.at(r"Users\me\AppData\Local\Temp");
        format!(r"\\?\{}\{below}", temp.display())
    };
    fs::create_dir(full("old.")).unwrap();
    for below in [r"old.\inside.log", "dotted.log.", "free.log"] {
        fs::write(full(below), vec![1; 100_000]).unwrap();
        age(Path::new(&full(below)), 30);
    }
    age(Path::new(&full("old.")), 30);

    let (tree, known) = sim.known("", nothing_protected());
    let asked = known.with_facts(&[], |facts| suggest(&tree, facts));
    let free = node(&tree, r"Users\me\AppData\Local\Temp\free.log");
    assert_eq!(asked.questions, [Question::InUse(free)]);

    // Also in all of a scan made inside such a folder.
    let root = PathBuf::from(full("old."));
    let tree = scan(&root);
    let known = sim.gather(&tree, &root, &nothing_protected());
    known.with_facts(&[], |facts| {
        assert!(facts.kept.contains(&node(&tree, "inside.log")));
    });
}
