use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;
use unhoard_actions::{Guard, PlaceKind, Refusal, Verdict, Warning};
use unhoard_core::scan::{Progress, Scanner};
use unhoard_core::tree::{NodeId, Tree};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_SYSTEM, GetShortPathNameW, SetFileAttributesW,
};

use super::{Pc, PlacesError, Protected, Source, protect, protected_places};
use crate::walk::WalkScanner;

/// A PC simulated in a temporary folder, which stands for the system volume.
struct Sim {
    _temp: TempDir,
    root: PathBuf,
}

impl Source for Sim {
    fn pc(&self, _root: &Path) -> io::Result<Pc> {
        Ok(self.pc_value())
    }
}

struct Simulated(Box<dyn Fn() -> Pc>);

impl Source for Simulated {
    fn pc(&self, _root: &Path) -> io::Result<Pc> {
        Ok((self.0)())
    }
}

const FOLDERS: [&str; 24] = [
    r"Windows\Temp\old",
    r"Windows\Minidump",
    r"Windows\LiveKernelReports",
    r"Windows\System32",
    r"$Recycle.Bin",
    r"System Volume Information",
    r"WindowsApps",
    r"Program Files\WindowsApps",
    r"Program Files\App\bin",
    r"Program Files\Vendor\Tool",
    r"Program Files (x86)\Old App",
    r"ProgramData",
    r"Users\me\AppData\Local\Unhoard\scans",
    r"Users\me\AppData\LocalLow",
    r"Users\me\AppData\Roaming",
    r"Users\me\Desktop",
    r"Users\me\Documents",
    r"Users\me\Downloads\stuff",
    r"Users\me\Pictures",
    r"Users\me\Music",
    r"Users\me\Videos",
    r"Users\me\OneDrive\notes",
    r"Users\other\Desktop",
    r"Tools\unhoard",
];

impl Sim {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        for folder in FOLDERS {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::write(root.join("pagefile.sys"), b"x").unwrap();
        set_system(&root.join("pagefile.sys"));
        fs::write(root.join(r"Program Files\App\app.exe"), b"x").unwrap();
        fs::write(root.join(r"Tools\unhoard\unhoard.exe"), b"x").unwrap();
        Self { _temp: temp, root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn pc_value(&self) -> Pc {
        let at = |path: &str| self.at(path);
        Pc {
            windows: at("Windows"),
            volume_root: self.root.clone(),
            cloud_volume: false,
            program_files: vec![at("Program Files"), at("Program Files (x86)")],
            folders: [
                "Users",
                "ProgramData",
                r"Users\me\AppData",
                r"Users\me\AppData\Local",
                r"Users\me\AppData\LocalLow",
                r"Users\me\AppData\Roaming",
                r"Users\me\Desktop",
                r"Users\me\Documents",
                r"Users\me\Downloads",
                r"Users\me\Pictures",
                r"Users\me\Music",
                r"Users\me\Videos",
            ]
            .map(at)
            .to_vec(),
            profile: at(r"Users\me"),
            profiles: vec![at(r"Users\me").into(), at(r"Users\other").into()],
            installs: vec![at(r"Program Files\App").into()],
            synced: vec![at(r"Users\me\OneDrive").into()],
            data: vec![at(r"Users\me\AppData\Local\Unhoard")],
            program: Some(at(r"Tools\unhoard\unhoard.exe")),
        }
    }

    fn scan(&self, path: &str) -> Tree {
        scan(&self.at(path))
    }

    fn with(&self, change: impl Fn(&mut Pc)) -> (Tree, Result<Protected, PlacesError>) {
        let mut pc = self.pc_value();
        change(&mut pc);
        let tree = scan(&self.root);
        let result = protect(&tree, &self.root, &once(pc));
        (tree, result)
    }
}

fn once(pc: Pc) -> Simulated {
    let pc = std::cell::RefCell::new(Some(pc));
    Simulated(Box::new(move || pc.borrow_mut().take().unwrap()))
}

fn scan(root: &Path) -> Tree {
    let scanner = WalkScanner {
        root: root.to_path_buf(),
        threads: 2,
    };
    scanner.scan(&Progress::default()).unwrap().tree
}

fn set_system(path: &Path) {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is null-terminated.
    assert_ne!(
        unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_SYSTEM) },
        0
    );
}

fn junction(link: &Path, target: &Path) {
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(made.status.success(), "mklink failed");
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

/// The kinds set on a node, in a fixed order.
fn kinds(tree: &Tree, protected: &Protected, path: &str) -> Vec<PlaceKind> {
    let at = node(tree, path);
    let mut kinds: Vec<_> = protected
        .places
        .iter()
        .filter(|place| place.node == at)
        .map(|place| place.kind)
        .collect();
    kinds.sort_by_key(|&kind| kind as u8);
    kinds
}

fn verdict(tree: &Tree, protected: &Protected, path: &str) -> Verdict {
    Guard::new(tree, &protected.places)
        .unwrap()
        .verdict(node(tree, path))
}

fn refused_as(tree: &Tree, protected: &Protected, path: &str) -> PlaceKind {
    match verdict(tree, protected, path) {
        Verdict::Refused(Refusal::Protected(place)) => place.kind,
        other => panic!("{path}: {other:?}"),
    }
}

#[test]
fn every_kind_of_place_is_found() {
    use PlaceKind::{FreeInside, Locked, OtherProfile, OwnData, Program, RootOnly, Synced};

    let sim = Sim::new();
    let (tree, result) = sim.with(|_| {});
    let protected = result.unwrap();
    for (path, expected) in [
        ("Windows", vec![Locked]),
        (r"Windows\Temp", vec![FreeInside]),
        (r"Windows\Minidump", vec![FreeInside]),
        (r"Windows\LiveKernelReports", vec![FreeInside]),
        (r"Windows\System32", vec![]),
        ("pagefile.sys", vec![Locked]),
        ("$Recycle.Bin", vec![Locked]),
        ("System Volume Information", vec![Locked]),
        ("WindowsApps", vec![Locked]),
        (r"Program Files\WindowsApps", vec![Locked]),
        ("Program Files", vec![RootOnly]),
        ("Program Files (x86)", vec![RootOnly]),
        ("ProgramData", vec![RootOnly]),
        ("Users", vec![RootOnly]),
        (r"Users\me", vec![RootOnly]),
        (r"Users\me\AppData", vec![RootOnly]),
        (r"Users\me\AppData\Local", vec![RootOnly]),
        (r"Users\me\AppData\LocalLow", vec![RootOnly]),
        (r"Users\me\AppData\Roaming", vec![RootOnly]),
        (r"Users\me\Desktop", vec![RootOnly]),
        (r"Users\me\Documents", vec![RootOnly]),
        (r"Users\me\Downloads", vec![RootOnly]),
        (r"Users\me\Pictures", vec![RootOnly]),
        (r"Users\me\Music", vec![RootOnly]),
        (r"Users\me\Videos", vec![RootOnly]),
        (r"Program Files\App", vec![Program]),
        (r"Users\other", vec![OtherProfile]),
        (r"Users\me\OneDrive", vec![Synced]),
        (r"Users\me\AppData\Local\Unhoard", vec![OwnData]),
        (r"Tools\unhoard\unhoard.exe", vec![OwnData]),
        (r"Tools\unhoard", vec![]),
        ("Tools", vec![]),
    ] {
        assert_eq!(kinds(&tree, &protected, path), expected, "{path}");
    }
    assert!(protected.missing.is_empty(), "{:?}", protected.missing);

    assert_eq!(refused_as(&tree, &protected, r"Windows\System32"), Locked);
    assert_eq!(refused_as(&tree, &protected, r"Windows\Temp"), FreeInside);
    assert_eq!(
        verdict(&tree, &protected, r"Windows\Temp\old"),
        Verdict::Allowed
    );
    assert_eq!(
        verdict(&tree, &protected, r"Users\me\Downloads\stuff"),
        Verdict::Allowed
    );
    let synced = node(&tree, r"Users\me\OneDrive");
    assert_eq!(
        verdict(&tree, &protected, r"Users\me\OneDrive\notes"),
        Verdict::Warned(Warning::InSynced(synced))
    );
}

#[test]
fn this_pc_names_the_executable_and_not_its_folder() {
    let pc = super::system::Windows.pc(&std::env::temp_dir()).unwrap();
    assert_eq!(pc.program, Some(std::env::current_exe().unwrap()));
}

#[test]
fn what_lies_beside_the_program_stays_free() {
    let sim = Sim::new();
    let program = sim.at(r"Users\me\Downloads\stuff\unhoard.exe");
    fs::write(&program, b"x").unwrap();
    fs::write(sim.at(r"Users\me\Downloads\stuff\movie.mkv"), b"x").unwrap();
    let (tree, result) = sim.with(|pc| pc.program = Some(program.clone()));
    let protected = result.unwrap();
    assert_eq!(
        verdict(&tree, &protected, r"Users\me\Downloads\stuff\movie.mkv"),
        Verdict::Allowed
    );
    assert_eq!(
        refused_as(&tree, &protected, r"Users\me\Downloads\stuff\unhoard.exe"),
        PlaceKind::OwnData
    );
    assert_eq!(
        refused_as(&tree, &protected, r"Users\me\Downloads"),
        PlaceKind::RootOnly
    );
    let holding = verdict(&tree, &protected, r"Users\me\Downloads\stuff");
    assert!(
        matches!(
            holding,
            Verdict::Refused(Refusal::Holds(place)) if place.kind == PlaceKind::OwnData
        ),
        "{holding:?}"
    );
}

#[test]
fn a_file_of_windows_that_a_rule_proposes_is_free_and_no_other() {
    let sim = Sim::new();
    for file in [
        r"Windows\MEMORY.DMP",
        r"Windows\other.dmp",
        r"Windows\System32\MEMORY.DMP",
        r"Windows\Minidump\one.dmp",
    ] {
        fs::write(sim.at(file), b"x").unwrap();
    }
    let (tree, result) = sim.with(|_| {});
    let protected = result.unwrap();
    assert_eq!(
        kinds(&tree, &protected, r"Windows\MEMORY.DMP"),
        [PlaceKind::Free]
    );
    for path in [r"Windows\MEMORY.DMP", r"Windows\Minidump\one.dmp"] {
        assert_eq!(verdict(&tree, &protected, path), Verdict::Allowed, "{path}");
    }
    for path in [r"Windows\other.dmp", r"Windows\System32\MEMORY.DMP"] {
        assert_eq!(
            refused_as(&tree, &protected, path),
            PlaceKind::Locked,
            "{path}"
        );
    }
    assert_eq!(refused_as(&tree, &protected, "Windows"), PlaceKind::Locked);

    // A folder of that name is not the file a rule proposes.
    let sim = Sim::new();
    fs::create_dir(sim.at(r"Windows\MEMORY.DMP")).unwrap();
    let (tree, result) = sim.with(|_| {});
    assert!(kinds(&tree, &result.unwrap(), r"Windows\MEMORY.DMP").is_empty());
}

#[test]
fn own_data_made_after_the_scan_is_told_as_missing() {
    let sim = Sim::new();
    fs::remove_dir_all(sim.at(r"Users\me\AppData\Local\Unhoard")).unwrap();
    let tree = scan(&sim.root);
    fs::create_dir_all(sim.at(r"Users\me\AppData\Local\Unhoard\scans")).unwrap();
    let protected = protect(&tree, &sim.root, &sim).unwrap();
    assert_eq!(
        protected.missing,
        [sim.at(r"Users\me\AppData\Local\Unhoard")]
    );
    assert!(Guard::new(&tree, &protected.places).is_ok());
    assert_eq!(
        refused_as(&tree, &protected, r"Tools\unhoard\unhoard.exe"),
        PlaceKind::OwnData
    );
}

#[test]
fn a_moved_known_folder_is_protected_where_it_is_now() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Data\Papers")).unwrap();
    let (tree, result) = sim.with(|pc| {
        pc.folders = vec![sim.at(r"Data\Papers")];
    });
    let protected = result.unwrap();
    assert_eq!(
        kinds(&tree, &protected, r"Data\Papers"),
        [PlaceKind::RootOnly]
    );
    assert!(kinds(&tree, &protected, r"Users\me\Documents").is_empty());
}

#[test]
fn a_place_behind_a_junction_protects_the_link_and_the_real_folder() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Data\Docs")).unwrap();
    fs::remove_dir(sim.at(r"Users\me\Documents")).unwrap();
    // Through two junctions.
    junction(&sim.at(r"Data\Middle"), &sim.at(r"Data\Docs"));
    junction(&sim.at(r"Users\me\Documents"), &sim.at(r"Data\Middle"));
    let (tree, result) = sim.with(|_| {});
    let protected = result.unwrap();
    for path in [r"Users\me\Documents", r"Data\Middle", r"Data\Docs"] {
        assert_eq!(
            kinds(&tree, &protected, path),
            [PlaceKind::RootOnly],
            "{path}"
        );
    }
}

#[test]
fn an_exception_does_not_leave_windows_through_a_junction() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Data\Temp")).unwrap();
    fs::remove_dir_all(sim.at(r"Windows\Temp")).unwrap();
    junction(&sim.at(r"Windows\Temp"), &sim.at(r"Data\Temp"));
    let (tree, result) = sim.with(|_| {});
    let protected = result.unwrap();
    assert!(kinds(&tree, &protected, r"Data\Temp").is_empty());
    assert!(kinds(&tree, &protected, r"Windows\Temp").is_empty());
}

#[test]
fn how_the_registry_spells_a_path_does_not_matter() {
    let sim = Sim::new();
    let app = sim.at(r"Program Files\App");
    let text = app.to_str().unwrap().to_string();
    let spellings = [
        text.to_uppercase(),
        text.to_lowercase(),
        format!("\"{text}\""),
        format!("\"{text}\\\" -uninstall"),
        format!("  {text}\\\\  "),
        text.replace('\\', "/"),
        format!("{text}\\bin\\.."),
        format!("{text}."),
        format!("{text}\0junk"),
        // The executable instead of the folder.
        format!("{text}\\app.exe"),
    ];
    for spelling in spellings {
        let (tree, result) = sim.with(|pc| pc.installs = vec![spelling.clone().into()]);
        let protected = result.unwrap();
        assert_eq!(
            kinds(&tree, &protected, r"Program Files\App"),
            [PlaceKind::Program],
            "{spelling}"
        );
    }
}

#[test]
fn environment_variables_are_expanded() {
    let windows = std::env::var_os("SystemRoot").unwrap();
    let cleaned = super::system::cleaned(OsStr::new(r"%SystemRoot%\Temp\")).unwrap();
    assert_eq!(cleaned, Path::new(&windows).join("Temp"));
}

#[test]
fn what_does_not_name_one_place_is_not_taken() {
    for raw in [
        "",
        "   ",
        "\"\"",
        r"App",
        r"Program Files\App",
        r"\App",
        "C:",
        r"C:App",
        r"\\.\PhysicalDrive0",
        "MsiExec.exe /X{0}",
    ] {
        assert_eq!(super::system::cleaned(OsStr::new(raw)), None, "{raw:?}");
    }
    let lone = OsString::from_wide(&[0x43, 0x3a, 0x5c, 0xd800]);
    assert_eq!(
        super::system::cleaned(&lone),
        Some(PathBuf::from(lone.clone()))
    );
}

#[test]
fn a_short_name_finds_the_folder() {
    let sim = Sim::new();
    let long: Vec<u16> = sim
        .at(r"Program Files (x86)\Old App")
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut short = [0u16; 512];
    // SAFETY: `long` is null-terminated and `short` is writable for the length passed.
    let length = unsafe { GetShortPathNameW(long.as_ptr(), short.as_mut_ptr(), 512) } as usize;
    let short = OsString::from_wide(&short[..length]);
    // Volumes may be set not to make short names.
    if !short.to_string_lossy().contains('~') {
        return;
    }
    let (tree, result) = sim.with(|pc| pc.installs = vec![short.clone()]);
    assert_eq!(
        kinds(&tree, &result.unwrap(), r"Program Files (x86)\Old App"),
        [PlaceKind::Program]
    );
}

#[test]
fn a_generic_install_folder_does_not_make_a_program() {
    let sim = Sim::new();
    let volume = sim.root.clone();
    fs::create_dir_all(sim.at(r"Elsewhere\Game")).unwrap();
    for install in [
        OsString::new(),
        "\"\"".into(),
        volume.clone().into(),
        volume.parent().unwrap().into(),
        sim.at("Program Files").into(),
        sim.at(r"Program Files (x86)\").into(),
        sim.at("Users").into(),
        sim.at("Windows").into(),
        sim.at(r"Elsewhere\Game").into(),
    ] {
        let (tree, result) = sim.with(|pc| pc.installs = vec![install.clone()]);
        let protected = result.unwrap();
        assert!(
            !protected
                .places
                .iter()
                .any(|place| place.kind == PlaceKind::Program),
            "{install:?}"
        );
        assert_eq!(
            verdict(&tree, &protected, r"Users\me\Downloads\stuff"),
            Verdict::Allowed
        );
    }
}

#[test]
fn a_folder_around_another_place_is_no_program() {
    let sim = Sim::new();
    let (tree, result) = sim.with(|pc| {
        pc.installs = vec![sim.at(r"Program Files\Vendor").into()];
        pc.synced = vec![sim.at(r"Program Files\Vendor\Tool").into()];
    });
    assert!(kinds(&tree, &result.unwrap(), r"Program Files\Vendor").is_empty());

    // Another program is no reason to leave the outer one open.
    let (tree, result) = sim.with(|pc| {
        pc.installs = vec![
            sim.at(r"Program Files\Vendor").into(),
            sim.at(r"Program Files\Vendor\Tool").into(),
        ];
    });
    let protected = result.unwrap();
    for path in [r"Program Files\Vendor", r"Program Files\Vendor\Tool"] {
        assert_eq!(kinds(&tree, &protected, path), [PlaceKind::Program]);
    }
}

#[test]
fn a_place_that_is_not_on_this_pc_is_told_as_missing() {
    let sim = Sim::new();
    let gone = sim.at(r"Users\me\Dropbox");
    let program = sim.at(r"Program Files\Gone");
    let (_, result) = sim.with(|pc| {
        pc.synced = vec![gone.clone().into()];
        pc.installs = vec![program.clone().into()];
    });
    let protected = result.unwrap();
    let mut expected = vec![gone, program];
    expected.sort_unstable();
    assert_eq!(protected.missing, expected);
}

#[test]
fn a_server_is_not_asked_about_a_local_scan() {
    let sim = Sim::new();
    let share = PathBuf::from(r"\\server.invalid\share\folder");
    let (_, result) = sim.with(|pc| pc.synced = vec![share.clone().into()]);
    assert_eq!(result.unwrap().missing, [share]);
}

#[test]
fn a_place_on_the_disk_and_not_in_the_tree_is_an_error() {
    let sim = Sim::new();
    let tree = scan(&sim.root);
    let new = sim.at(r"Users\me\New Sync");
    fs::create_dir(&new).unwrap();
    let mut pc = sim.pc_value();
    pc.synced = vec![new.into()];
    let result = protect(&tree, &sim.root, &once(pc));
    match result {
        Err(PlacesError::NotInTree(path)) => assert!(path.ends_with(r"Users\me\New Sync")),
        _ => panic!("not refused"),
    }
}

#[test]
fn a_place_is_covered_only_by_one_that_the_tree_has() {
    // A profile made after the scan is not excused by being a profile.
    let sim = Sim::new();
    let tree = scan(&sim.root);
    let new = sim.at(r"Users\late");
    fs::create_dir(&new).unwrap();
    let mut pc = sim.pc_value();
    pc.profiles.push(new.into());
    let result = protect(&tree, &sim.root, &once(pc));
    assert!(
        matches!(result, Err(PlacesError::NotInTree(_))),
        "not refused"
    );

    // Inside one that the tree has, everything is refused anyway.
    let later = sim.at(r"Users\other\later");
    let tree = scan(&sim.root);
    fs::create_dir(&later).unwrap();
    let mut pc = sim.pc_value();
    pc.synced = vec![later.into()];
    let protected = protect(&tree, &sim.root, &once(pc)).unwrap();
    assert_eq!(
        refused_as(&tree, &protected, r"Users\other"),
        PlaceKind::OtherProfile
    );
}

#[test]
fn places_outside_the_scanned_folder_are_left_out() {
    let sim = Sim::new();
    let tree = sim.scan(r"Users\me\Downloads");
    let protected = protect(&tree, &sim.at(r"Users\me\Downloads"), &sim).unwrap();
    // The folder itself, and nothing that lies elsewhere.
    assert_eq!(protected.places.len(), 1);
    assert_eq!(protected.places[0].node, tree.root());
    assert_eq!(protected.places[0].kind, PlaceKind::RootOnly);
    assert_eq!(verdict(&tree, &protected, "stuff"), Verdict::Allowed);
}

#[test]
fn a_scan_inside_a_protected_folder_stays_protected() {
    let sim = Sim::new();
    for (scanned, child, kind) in [
        (r"Windows", "System32", PlaceKind::Locked),
        (r"Users\other", "Desktop", PlaceKind::OtherProfile),
        (r"Program Files\App", "bin", PlaceKind::Program),
    ] {
        let tree = sim.scan(scanned);
        let protected = protect(&tree, &sim.at(scanned), &sim).unwrap();
        assert_eq!(refused_as(&tree, &protected, child), kind, "{scanned}");
    }

    let tree = sim.scan(r"Windows\Temp");
    let protected = protect(&tree, &sim.at(r"Windows\Temp"), &sim).unwrap();
    assert_eq!(verdict(&tree, &protected, "old"), Verdict::Allowed);

    let tree = sim.scan(r"Users\me\OneDrive");
    let protected = protect(&tree, &sim.at(r"Users\me\OneDrive"), &sim).unwrap();
    assert_eq!(
        verdict(&tree, &protected, "notes"),
        Verdict::Warned(Warning::InSynced(tree.root()))
    );
}

#[test]
fn a_root_given_through_a_junction_or_in_another_case_is_the_same() {
    let sim = Sim::new();
    let tree = sim.scan("Users");
    junction(&sim.at("People"), &sim.at("Users"));
    let upper = PathBuf::from(sim.at("Users").to_str().unwrap().to_uppercase());
    for root in [sim.at("People"), upper] {
        let protected = protect(&tree, &root, &sim).unwrap();
        assert_eq!(kinds(&tree, &protected, "other"), [PlaceKind::OtherProfile]);
    }
}

#[test]
fn a_cloud_drive_is_synced_as_a_whole() {
    let sim = Sim::new();
    let (tree, result) = sim.with(|pc| pc.cloud_volume = true);
    let protected = result.unwrap();
    assert_eq!(
        verdict(&tree, &protected, r"Users\me\Downloads\stuff"),
        Verdict::Warned(Warning::InSynced(tree.root()))
    );
}

#[test]
fn system_entries_count_only_at_the_root_of_a_volume() {
    let sim = Sim::new();
    fs::write(sim.at(r"Users\me\hidden.sys"), b"x").unwrap();
    set_system(&sim.at(r"Users\me\hidden.sys"));
    let tree = sim.scan(r"Users\me");
    let protected = protect(&tree, &sim.at(r"Users\me"), &sim).unwrap();
    assert!(kinds(&tree, &protected, "hidden.sys").is_empty());
}

/// Takes away the right to read a folder and to list the one around it.
struct Closed {
    folder: PathBuf,
}

impl Closed {
    fn new(folder: PathBuf) -> Self {
        let user = std::env::var("USERNAME").unwrap();
        icacls(
            folder.parent().unwrap(),
            &["/deny", &format!("{user}:(RD)")],
        );
        icacls(&folder, &["/deny", &format!("{user}:(F)")]);
        Self { folder }
    }
}

impl Drop for Closed {
    fn drop(&mut self) {
        let user = std::env::var("USERNAME").unwrap();
        icacls(self.folder.parent().unwrap(), &["/remove:d", &user]);
        icacls(&self.folder, &["/remove:d", &user]);
    }
}

fn icacls(path: &Path, arguments: &[&str]) {
    let done = Command::new("icacls")
        .arg(path)
        .args(arguments)
        .output()
        .unwrap();
    assert!(done.status.success(), "icacls failed");
}

#[test]
fn a_place_that_cannot_be_looked_at_is_an_error_unless_all_there_is_refused() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Data\closed\secret")).unwrap();
    fs::create_dir_all(sim.at(r"Users\other\closed\secret")).unwrap();
    let tree = scan(&sim.root);

    let _shut = Closed::new(sim.at(r"Data\closed\secret"));
    // A process with the backup privilege turned on, as under an elevated Git
    // Bash, is not stopped by permissions.
    if fs::read_dir(sim.at(r"Data\closed")).is_ok() {
        return;
    }
    let mut pc = sim.pc_value();
    pc.synced = vec![sim.at(r"Data\closed\secret").into()];
    let result = protect(&tree, &sim.root, &once(pc));
    assert!(
        matches!(result, Err(PlacesError::Unreadable(_))),
        "not refused"
    );

    let _also_shut = Closed::new(sim.at(r"Users\other\closed\secret"));
    let mut pc = sim.pc_value();
    pc.synced = vec![sim.at(r"Users\other\closed\secret").into()];
    assert!(protect(&tree, &sim.root, &once(pc)).is_ok());
}

/// Only reads, and prints numbers alone: the paths of a PC are private.
#[test]
fn the_places_of_this_pc_are_found() {
    let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let volume = windows.ancestors().last().unwrap().to_path_buf();

    // A tree of the folders the places lie in, not of the whole volume.
    let pc = super::system::Windows.pc(&volume).unwrap();
    let mut paths = vec![pc.windows.clone(), pc.profile.clone()];
    let free = super::FREE_FOLDERS_IN_WINDOWS
        .iter()
        .chain(&super::FREE_FILES_IN_WINDOWS);
    paths.extend(free.map(|name| pc.windows.join(name)));
    paths.extend(pc.program_files.iter().cloned());
    paths.extend(pc.folders.iter().cloned());
    paths.extend(pc.data.iter().cloned());
    paths.extend(pc.program.clone());
    for raw in pc.profiles.iter().chain(&pc.installs).chain(&pc.synced) {
        paths.extend(super::system::cleaned(raw));
    }
    let tree = listed_tree(&volume, &paths);

    let protected = match protected_places(&tree, &volume) {
        Ok(protected) => protected,
        Err(error) => {
            let variant = match error {
                PlacesError::Root(_) => "root",
                PlacesError::System(_) => "system",
                PlacesError::Unreadable(_) => "unreadable",
                PlacesError::NotInTree(_) => "not in tree",
            };
            panic!("refused: {variant}");
        }
    };
    let count = |kind| protected.places.iter().filter(|p| p.kind == kind).count();
    println!(
        "nodes {}, missing {}, installs {}, profiles {}, synced {}",
        tree.len(),
        protected.missing.len(),
        pc.installs.len(),
        pc.profiles.len(),
        pc.synced.len()
    );
    for kind in [
        PlaceKind::Locked,
        PlaceKind::RootOnly,
        PlaceKind::Program,
        PlaceKind::OtherProfile,
        PlaceKind::OwnData,
        PlaceKind::Synced,
        PlaceKind::FreeInside,
        PlaceKind::Free,
    ] {
        println!("{kind:?} {}", count(kind));
    }
    assert!(count(PlaceKind::Locked) > 0);
    assert!(count(PlaceKind::RootOnly) >= 8);
    assert!(count(PlaceKind::FreeInside) >= 1);
    assert!(Guard::new(&tree, &protected.places).is_ok());
}

/// The root of a volume with the entries of every folder on the way to the
/// paths, and nothing below them.
fn listed_tree(volume: &Path, paths: &[PathBuf]) -> Tree {
    use std::collections::{BTreeSet, HashMap};
    use std::os::windows::fs::MetadataExt;
    use unhoard_core::record::{Flags, Link, Record};
    use unhoard_core::tree::TreeBuilder;

    let mut folders: BTreeSet<PathBuf> = BTreeSet::from([volume.to_path_buf()]);
    for path in paths {
        if let super::Looked::Found { .. } = super::locate(path) {
            // The real names, to list what is really on the way.
            let real = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            for spelled in [path.as_path(), real.as_path()] {
                folders.extend(spelled.ancestors().skip(1).map(Path::to_path_buf));
            }
        }
    }
    let mut builder = TreeBuilder::new(1, b"volume");
    let mut ids: HashMap<String, u64> = HashMap::new();
    let key = |path: &Path| {
        let text = path.to_string_lossy().to_lowercase();
        let text = text.trim_start_matches(r"\\?\");
        text.trim_end_matches('\\').to_string()
    };
    ids.insert(key(volume), 1);
    let mut next = 2;
    // Outer folders come first, as they are a start of the inner ones.
    for folder in folders {
        let (Some(&parent), Ok(entries)) = (ids.get(&key(&folder)), fs::read_dir(&folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = folder.join(entry.file_name());
            if ids.contains_key(&key(&path)) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let attributes = metadata.file_attributes();
            let mut flags = Flags::default();
            if attributes & 0x10 != 0 {
                flags = flags | Flags::DIRECTORY;
            }
            if attributes & 0x4 != 0 {
                flags = flags | Flags::SYSTEM;
            }
            if metadata.file_type().is_symlink() {
                flags = flags | Flags::LINK;
            }
            builder.add(&Record {
                file_id: next,
                links: &[Link {
                    parent_id: parent,
                    name: entry.file_name().as_encoded_bytes(),
                }],
                logical: 0,
                allocated: 0,
                modified: 0,
                flags,
            });
            ids.insert(key(&path), next);
            next += 1;
        }
    }
    builder.finish()
}
