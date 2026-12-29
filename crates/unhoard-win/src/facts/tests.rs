use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use tempfile::TempDir;
use unhoard_actions::{Place as Guarded, PlaceKind as Guard};
use unhoard_core::scan::{Progress, Scanner};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_rules::{Answer, PlaceKind, Question, RuleId, suggest};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY, FILE_SHARE_DELETE,
    FILE_SHARE_READ, SetFileAttributesW,
};

use super::in_use::{MOST_ENTRIES, in_use};
use super::*;
use crate::junction::junction;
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
            desktop: me.join("Desktop"),
            downloads: me.join("Downloads"),
            // The videos folder is not there.
            personal: ["Documents", "Pictures", "Music", "Videos"].map(|name| me.join(name)),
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

fn set_attributes(path: &Path, attributes: u32) {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is null-terminated.
    assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) }, 0);
}

fn age(path: &Path, days: u64) {
    let then = SystemTime::now() - Duration::from_secs(days * 86_400);
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(then).unwrap();
}

/// A handle that does not let others delete what it holds.
fn hold(path: &Path) -> File {
    let mut options = OpenOptions::new();
    options.read(true).share_mode(FILE_SHARE_READ);
    options.open(path).unwrap()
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
    fs::create_dir_all(sim.at(r"Users\me\AppData\Local\Vendor")).unwrap();
    fs::create_dir_all(sim.at(r"Users\me\AppData\LocalLow")).unwrap();
    let mine = format!(r"$Recycle.Bin\{USER}");
    let theirs = format!(r"$Recycle.Bin\{OTHER_USER}\deep");
    let mine_deep = format!(r"$Recycle.Bin\{USER}\deep");
    for (root, expected) in [
        (r"Users\me\AppData\Local\Temp\job", vec![Temp]),
        (r"Users\me\AppData\Local\Temp", vec![Temp]),
        (r"Users\me\AppData\Local", vec![LocalData]),
        // Below a closed place its own rows would read from the wrong start.
        (r"Users\me\AppData\Local\Vendor", vec![SharedData]),
        (r"Users\me\AppData\LocalLow", vec![SharedData]),
        (r"Users\me\AppData", vec![SharedData]),
        (r"Users\me\.tool\packages", vec![SharedData]),
        (r"Windows.old\Users", vec![SharedData]),
        (r"Windows.old", vec![SharedData]),
        (mine.as_str(), vec![RecycleBin]),
        (mine_deep.as_str(), vec![SharedData]),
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
fn an_old_temporary_file_is_proposed_once_known_to_be_closed() {
    let sim = Sim::new();
    let file = sim.at(r"Users\me\AppData\Local\Temp\old.log");
    fs::write(&file, vec![1; 100_000]).unwrap();
    age(&file, 30);
    let (tree, known) = sim.known("", nothing_protected());
    let target = node(&tree, r"Users\me\AppData\Local\Temp\old.log");

    let asked = known.with_facts(&[], |facts| suggest(&tree, facts));
    assert!(asked.questions.contains(&Question::InUse(target)));
    let answer = known.answer(&tree, &Question::InUse(target)).unwrap();
    assert_eq!(answer, Answer::InUse(target, false));
    let outcome = known.with_facts(&[answer], |facts| suggest(&tree, facts));

    let temp = outcome.suggestions.iter();
    let temp: Vec<_> = temp.filter(|s| s.rule == RuleId::TempFiles).collect();
    assert_eq!(temp[0].nodes, [target]);
}

#[test]
fn git_is_not_answered_yet() {
    let sim = Sim::new();
    let (tree, known) = sim.known("", nothing_protected());
    let question = Question::Versioned(node(&tree, "Windows"));
    assert_eq!(known.answer(&tree, &question), None);
}

#[test]
fn a_node_that_is_not_in_the_tree_gets_no_answer() {
    let sim = Sim::new();
    let (tree, known) = sim.known("", nothing_protected());
    let lost = NodeId(u32::MAX);
    assert_eq!(known.answer(&tree, &Question::InUse(lost)), None);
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

#[test]
fn files_that_nobody_holds_are_not_in_use() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join(r"a\b")).unwrap();
    fs::write(folder.path().join(r"a\b\file"), b"x").unwrap();
    let fixed = folder.path().join(r"a\read-only");
    fs::write(&fixed, b"x").unwrap();
    set_attributes(&fixed, FILE_ATTRIBUTE_READONLY);

    let answer = in_use(folder.path(), MOST_ENTRIES);
    set_attributes(&fixed, FILE_ATTRIBUTE_NORMAL);

    assert_eq!(answer, Some(false));
}

#[test]
fn a_file_held_anywhere_inside_is_in_use() {
    let folder = tempfile::tempdir().unwrap();
    fs::create_dir_all(folder.path().join(r"a\b")).unwrap();
    let file = folder.path().join(r"a\b\file");
    fs::write(&file, b"x").unwrap();
    let held = hold(&file);

    assert_eq!(in_use(folder.path(), MOST_ENTRIES), Some(true));
    assert_eq!(in_use(&file, MOST_ENTRIES), Some(true));
    drop(held);
    assert_eq!(in_use(folder.path(), MOST_ENTRIES), Some(false));
}

#[test]
fn a_program_that_shares_deletion_is_not_seen() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("file");
    fs::write(&file, b"x").unwrap();
    let mut options = OpenOptions::new();
    options.read(true);
    options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    let _held = options.open(&file).unwrap();

    assert_eq!(in_use(folder.path(), MOST_ENTRIES), Some(false));
}

#[test]
fn a_file_that_is_away_is_not_opened_and_leaves_no_answer() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("away");
    fs::write(&file, b"x").unwrap();
    // Held, so that opening it would say that it is in use.
    let held = hold(&file);
    set_attributes(&file, FILE_ATTRIBUTE_OFFLINE);

    let answer = in_use(folder.path(), MOST_ENTRIES);
    set_attributes(&file, FILE_ATTRIBUTE_NORMAL);
    drop(held);

    assert_eq!(answer, None);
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
    let _held = hold(&outside.join("file"));

    assert_eq!(in_use(&inside, MOST_ENTRIES), Some(false));
}

#[test]
fn what_is_gone_or_beyond_the_limit_gets_no_answer() {
    let folder = tempfile::tempdir().unwrap();
    for name in ["one", "two", "three"] {
        fs::write(folder.path().join(name), b"x").unwrap();
    }
    assert_eq!(in_use(&folder.path().join("gone"), MOST_ENTRIES), None);
    // The folder and its three files.
    assert_eq!(in_use(folder.path(), 4), Some(false));
    assert_eq!(in_use(folder.path(), 3), None);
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
    }) = known.answer(&tree, &question)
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
        known.answer(&tree, &whole),
        Some(Answer::ZipRefused(chosen))
    );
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
    assert_eq!(known.answer(&tree, &question), None);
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

const PROBE: &str = "UNHOARD_FACTS_PROBE";

/// The other side of the tests that need a second process: it says that it runs, and waits for
/// its input to end.
#[test]
fn probe_waits_when_asked() {
    if std::env::var_os(PROBE).is_some() {
        println!("running");
        let _ = std::io::stdin().read(&mut [0]);
    }
}

struct Probe(Child);

impl Probe {
    /// A copy of this test program in `folder`, under a name of its own, running in `cwd`.
    fn start(folder: &Path, cwd: &Path) -> (Self, String) {
        let name = format!("unhoard-probe-{}.exe", std::process::id());
        let program = folder.join(&name);
        fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let mut child = Command::new(&program)
            .args(["facts::tests::probe_waits_when_asked", "--exact"])
            .args(["--nocapture", "--quiet"])
            .env(PROBE, "1")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // It may find its output closed when it ends.
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap().ends_with("running")));
        (Self(child), name)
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
fn a_started_program_is_among_those_running_and_holds_its_folder() {
    let folder = tempfile::tempdir().unwrap();
    let programs = folder.path().join("programs");
    let work = folder.path().join("work");
    fs::create_dir_all(&programs).unwrap();
    fs::create_dir_all(work.join("current")).unwrap();
    let (probe, name) = Probe::start(&programs, &work.join("current"));

    let running = running::running().unwrap();
    assert!(running.contains(&name), "{name}");
    assert_eq!(in_use(&work, MOST_ENTRIES), Some(true));
    probe.stop();

    let start = Instant::now();
    while running::running().unwrap().contains(&name) {
        assert!(start.elapsed() < Duration::from_secs(10), "still listed");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(in_use(&work, MOST_ENTRIES), Some(false));
}

/// Not run with the others: it says how long the largest folder that gets an answer takes.
#[test]
#[ignore = "a measure"]
fn measure_the_search_for_open_files() {
    let folder = tempfile::tempdir().unwrap();
    let count = MOST_ENTRIES - 1;
    for number in 0..count {
        fs::write(folder.path().join(number.to_string()), b"x").unwrap();
    }
    for round in ["first", "second"] {
        let start = Instant::now();
        assert_eq!(in_use(folder.path(), MOST_ENTRIES), Some(false));
        println!("{round}: {count} files in {:?}", start.elapsed());
    }
}
