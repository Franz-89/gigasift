use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use gigasift_actions::{Guard, PlaceKind, Refusal, Verdict, Warning};
use gigasift_core::scan::{Progress, Scanner};
use gigasift_core::tree::{NodeId, Tree};
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_SYSTEM, GetShortPathNameW, SetFileAttributesW,
};

use super::{Mount, Pc, PlacesError, Protected, Source, Written, protect, protected_places};
use crate::act::{ChosenFolder, LeftOut, excluded_from_chosen_folder, excluded_from_duplicates};
use crate::junction::junction;
use crate::walk::WalkScanner;

/// A PC simulated in a temporary folder, which stands for the system volume.
struct Sim {
    _temp: TempDir,
    root: PathBuf,
}

impl Source for Sim {
    fn pc(&self, _hops: &[PathBuf]) -> io::Result<Pc> {
        Ok(self.pc_value())
    }
}

struct Simulated(Box<dyn Fn() -> Pc>);

impl Source for Simulated {
    fn pc(&self, _hops: &[PathBuf]) -> io::Result<Pc> {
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
    r"Users\me\AppData\Local\Gigasift\scans",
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
    r"Tools\gigasift",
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
        fs::write(root.join(r"Tools\gigasift\gigasift.exe"), b"x").unwrap();
        Self { _temp: temp, root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn pc_value(&self) -> Pc {
        let at = |path: &str| self.at(path);
        Pc {
            windows: at("Windows"),
            volumes: vec![mount(self.root.clone())],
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
            app_data: [
                "ProgramData",
                r"Users\me\AppData",
                r"Users\me\AppData\Local",
                r"Users\me\AppData\LocalLow",
                r"Users\me\AppData\Roaming",
            ]
            .map(at)
            .to_vec(),
            profile: at(r"Users\me"),
            profiles: vec![plain(at(r"Users\me")), plain(at(r"Users\other"))],
            installs: vec![at(r"Program Files\App").into()],
            synced: vec![plain(at(r"Users\me\OneDrive"))],
            data: vec![at(r"Users\me\AppData\Local\Gigasift")],
            program: Some(at(r"Tools\gigasift\gigasift.exe")),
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

fn mount(root: PathBuf) -> Mount {
    Mount { root, cloud: false }
}

/// A value of the registry that is taken as written.
fn plain(text: impl Into<OsString>) -> Written {
    Written {
        text: text.into(),
        expands: false,
    }
}

/// A value of the registry whose variables are to be expanded.
fn expanding(text: impl Into<OsString>) -> Written {
    Written {
        text: text.into(),
        expands: true,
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
        (r"Users\me\AppData\Local\Gigasift", vec![OwnData]),
        (r"Tools\gigasift\gigasift.exe", vec![OwnData]),
        (r"Tools\gigasift", vec![]),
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

/// The paths of the folders the duplicate search would leave out, sorted.
fn left_out(tree: &Tree, protected: &Protected) -> Vec<String> {
    let mut paths: Vec<String> = excluded_from_duplicates(tree, protected)
        .into_iter()
        .map(|node| {
            let below = tree.path(node).split_off(1);
            let names: Vec<_> = below
                .iter()
                .map(|name| String::from_utf8_lossy(name))
                .collect();
            names.join("\\")
        })
        .collect();
    paths.sort_unstable();
    paths
}

#[test]
fn duplicates_are_not_searched_in_windows_programs_app_data_and_other_profiles() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Elsewhere\Game")).unwrap();
    let (tree, result) = sim.with(|pc| pc.installs.push(sim.at(r"Elsewhere\Game").into()));
    assert_eq!(
        left_out(&tree, &result.unwrap()),
        [
            "$Recycle.Bin",
            r"Elsewhere\Game",
            "Program Files",
            "Program Files (x86)",
            r"Program Files\App",
            r"Program Files\WindowsApps",
            "ProgramData",
            "System Volume Information",
            r"Tools\gigasift\gigasift.exe",
            r"Users\me\AppData",
            r"Users\me\AppData\Local",
            r"Users\me\AppData\LocalLow",
            r"Users\me\AppData\Local\Gigasift",
            r"Users\me\AppData\Roaming",
            r"Users\other",
            "Windows",
            "WindowsApps",
            "pagefile.sys",
        ]
    );
}

#[test]
fn an_install_entry_around_the_files_of_the_user_leaves_nothing_out() {
    let sim = Sim::new();
    let without = |installs: Vec<OsString>| -> Vec<String> {
        let (tree, result) = sim.with(|pc| pc.installs = installs.clone());
        left_out(&tree, &result.unwrap())
    };
    let nothing = without(Vec::new());
    let installs: [OsString; 4] = [
        sim.root.clone().into(),
        sim.at("Users").into(),
        sim.at(r"Users\me").into(),
        sim.at(r"Users\me\Documents").into(),
    ];
    for install in installs {
        assert_eq!(without(vec![install.clone()]), nothing, "{install:?}");
    }
}

#[test]
fn a_scan_inside_app_data_windows_or_a_program_leaves_all_of_it_out() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Windows\Temp\old")).unwrap();
    fs::create_dir_all(sim.at(r"Users\me\AppData\Local\Some")).unwrap();
    let excluded = |folder: &str| {
        let tree = sim.scan(folder);
        let protected = protect(&tree, &sim.at(folder), &once(sim.pc_value())).unwrap();
        (excluded_from_duplicates(&tree, &protected), tree.root())
    };
    for folder in [
        r"Windows\Temp\old",
        r"Users\me\AppData\Local\Some",
        r"Program Files\App",
    ] {
        let (found, root) = excluded(folder);
        assert_eq!(found, [root], "{folder}");
    }
    assert!(excluded(r"Users\me\Documents").0.is_empty());
}

/// What a search of the folder `chosen` leaves out, on a PC with a program installed in
/// `Elsewhere` and another among the app data.
fn chosen(sim: &Sim, chosen: &str) -> (Tree, Result<ChosenFolder, LeftOut>) {
    let mut pc = sim.pc_value();
    pc.installs.push(sim.at(r"Elsewhere\Game").into());
    pc.installs
        .push(sim.at(r"Users\me\AppData\Local\Programs\Editor").into());
    let tree = sim.scan(chosen);
    let protected = protect(&tree, &sim.at(chosen), &once(pc)).unwrap();
    let found = excluded_from_chosen_folder(&tree, &protected);
    (tree, found)
}

fn sim_with_more_programs() -> Sim {
    let sim = Sim::new();
    for folder in [
        r"Elsewhere\Game\data",
        r"Users\me\AppData\Local\Programs\Editor\bin",
        r"Users\me\AppData\Local\Some\cache",
    ] {
        fs::create_dir_all(sim.at(folder)).unwrap();
    }
    sim
}

#[test]
fn a_chosen_folder_of_app_data_is_searched_and_said_to_be_left_out_otherwise() {
    let sim = sim_with_more_programs();
    for folder in [
        r"Users\me\AppData\Local\Some",
        r"Users\me\AppData\Roaming",
        r"ProgramData",
        r"Users\me\AppData\Local\Gigasift\scans",
    ] {
        let (_, found) = chosen(&sim, folder);
        let nothing_left_out = ChosenFolder {
            excluded: Vec::new(),
            left_out_place: true,
        };
        assert_eq!(found, Ok(nothing_left_out), "{folder}");
    }
    let (_, found) = chosen(&sim, r"Users\me\Documents");
    let usual = ChosenFolder {
        excluded: Vec::new(),
        left_out_place: false,
    };
    assert_eq!(found, Ok(usual));
}

#[test]
fn what_is_left_out_below_a_chosen_folder_stays_left_out() {
    let sim = sim_with_more_programs();

    let (tree, found) = chosen(&sim, r"Users\me\AppData\Local");

    let found = found.unwrap();
    assert!(found.left_out_place);
    assert!(!found.excluded.contains(&tree.root()));
    let editor = node(&tree, r"Programs\Editor");
    let own = node(&tree, "Gigasift");
    assert!(found.excluded.contains(&editor) && found.excluded.contains(&own));
}

#[test]
fn a_chosen_folder_above_protected_places_leaves_them_out_and_is_no_such_place() {
    let sim = sim_with_more_programs();
    let (tree, result) = sim.with(|_| {});
    let mut protected = result.unwrap();

    let found = excluded_from_chosen_folder(&tree, &protected).unwrap();

    assert!(!found.left_out_place);
    assert_eq!(found.excluded, excluded_from_duplicates(&tree, &protected));
    for below in [
        "Windows",
        r"Program Files\App",
        r"Users\other",
        r"$Recycle.Bin",
        r"Users\me\AppData\Local",
    ] {
        assert!(found.excluded.contains(&node(&tree, below)), "{below}");
    }
    // The same on a share, and nothing at all in a Bin of one.
    protected.share = super::Share::Yes;
    let shared = excluded_from_chosen_folder(&tree, &protected).unwrap();
    assert!(!shared.left_out_place);
    assert!(shared.excluded.contains(&node(&tree, "$Recycle.Bin")));
    protected.share = super::Share::InABin;
    assert_eq!(
        excluded_from_chosen_folder(&tree, &protected),
        Err(LeftOut::System)
    );
}

#[test]
fn a_chosen_folder_of_windows_a_program_another_profile_or_a_bin_is_not_searched() {
    let sim = sim_with_more_programs();
    for (folder, why) in [
        (r"Windows", LeftOut::Software),
        (r"Windows\Temp\old", LeftOut::Software),
        (r"Program Files", LeftOut::Software),
        (r"Program Files\App\bin", LeftOut::Software),
        (r"Program Files\Vendor\Tool", LeftOut::Software),
        (r"Elsewhere\Game\data", LeftOut::Software),
        (
            r"Users\me\AppData\Local\Programs\Editor\bin",
            LeftOut::Software,
        ),
        (r"Users\other\Desktop", LeftOut::OtherProfile),
        (r"$Recycle.Bin", LeftOut::System),
        (r"System Volume Information", LeftOut::System),
    ] {
        assert_eq!(chosen(&sim, folder).1, Err(why), "{folder}");
    }
}

#[test]
fn this_pc_names_the_executable_and_not_its_folder() {
    let pc = super::system::Windows.pc(&[std::env::temp_dir()]).unwrap();
    assert!(
        pc.program == Some(std::env::current_exe().unwrap()),
        "not the executable"
    );
}

#[test]
fn what_lies_beside_the_program_stays_free() {
    let sim = Sim::new();
    let program = sim.at(r"Users\me\Downloads\stuff\gigasift.exe");
    fs::write(&program, b"x").unwrap();
    fs::write(sim.at(r"Users\me\Downloads\stuff\movie.mkv"), b"x").unwrap();
    let (tree, result) = sim.with(|pc| pc.program = Some(program.clone()));
    let protected = result.unwrap();
    assert_eq!(
        verdict(&tree, &protected, r"Users\me\Downloads\stuff\movie.mkv"),
        Verdict::Allowed
    );
    assert_eq!(
        refused_as(&tree, &protected, r"Users\me\Downloads\stuff\gigasift.exe"),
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
    fs::remove_dir_all(sim.at(r"Users\me\AppData\Local\Gigasift")).unwrap();
    let tree = scan(&sim.root);
    fs::create_dir_all(sim.at(r"Users\me\AppData\Local\Gigasift\scans")).unwrap();
    let protected = protect(&tree, &sim.root, &sim).unwrap();
    assert_eq!(
        protected.missing,
        [sim.at(r"Users\me\AppData\Local\Gigasift")]
    );
    assert!(Guard::new(&tree, &protected.places).is_ok());
    assert_eq!(
        refused_as(&tree, &protected, r"Tools\gigasift\gigasift.exe"),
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
    let cleaned = super::system::cleaned(OsStr::new(r"%SystemRoot%\Temp\"), true).unwrap();
    assert_eq!(cleaned.unwrap(), Path::new(&windows).join("Temp"));
}

#[test]
fn what_does_not_name_one_place_is_not_taken() {
    let taken = |raw: &str| super::system::cleaned(OsStr::new(raw), true);
    // Nothing, or no path at all.
    for raw in [
        "",
        "   ",
        "\"\"",
        r"App",
        r"Program Files\App",
        "MsiExec.exe /X{0}",
    ] {
        assert_eq!(taken(raw), Ok(None), "{raw:?}");
    }
    // It may be somewhere on this PC, but it cannot be told where.
    for raw in [r"\App", "C:", r"C:App", r"\\.\PhysicalDrive0"] {
        assert_eq!(taken(raw), Err(()), "{raw:?}");
    }
    let lone = OsString::from_wide(&[0x43, 0x3a, 0x5c, 0xd800]);
    assert_eq!(
        super::system::cleaned(&lone, true),
        Ok(Some(PathBuf::from(lone.clone())))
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
fn what_an_uninstall_leaves_can_go_once_no_program_has_it() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Program Files\Kite")).unwrap();
    let verdict_with = |installs: Vec<OsString>| {
        let (tree, result) = sim.with(|pc| pc.installs = installs.clone());
        verdict(&tree, &result.unwrap(), r"Program Files\Kite")
    };
    let kite = sim.at(r"Program Files\Kite").into();
    assert_ne!(verdict_with(vec![kite]), Verdict::Allowed);
    assert_eq!(verdict_with(vec![]), Verdict::Allowed);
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
        pc.synced = vec![plain(sim.at(r"Program Files\Vendor\Tool"))];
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
        pc.synced = vec![plain(gone.clone())];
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
    let (_, result) = sim.with(|pc| pc.synced = vec![plain(share.clone())]);
    assert_eq!(result.unwrap().missing, [share]);
}

#[test]
fn a_place_on_the_disk_and_not_in_the_tree_is_an_error() {
    let sim = Sim::new();
    let tree = scan(&sim.root);
    let new = sim.at(r"Users\me\New Sync");
    fs::create_dir(&new).unwrap();
    let mut pc = sim.pc_value();
    pc.synced = vec![plain(new)];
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
    pc.profiles.push(plain(new));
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
    pc.synced = vec![plain(later)];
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
    let (tree, result) = sim.with(|pc| pc.volumes[0].cloud = true);
    let protected = result.unwrap();
    assert!(protected.cloud_drive);
    assert_eq!(
        verdict(&tree, &protected, r"Users\me\Downloads\stuff"),
        Verdict::Warned(Warning::InSynced(tree.root()))
    );
}

#[test]
fn system_entries_count_only_at_the_root_of_a_volume() {
    let sim = Sim::new();
    let (_, result) = sim.with(|_| ());
    assert!(!result.unwrap().cloud_drive);
    fs::write(sim.at(r"Users\me\hidden.sys"), b"x").unwrap();
    set_system(&sim.at(r"Users\me\hidden.sys"));
    let tree = sim.scan(r"Users\me");
    let protected = protect(&tree, &sim.at(r"Users\me"), &sim).unwrap();
    assert!(kinds(&tree, &protected, "hidden.sys").is_empty());
}

/// Rights taken from a folder or a link, until dropped.
struct Closed {
    denied: Vec<(PathBuf, bool)>,
}

impl Closed {
    /// Nothing can open the folder or list the one around it. `None` if the
    /// process is not stopped by rights.
    fn new(folder: PathBuf) -> Option<Self> {
        let around = folder.parent().unwrap().to_path_buf();
        Self::deny(
            vec![(around, "(RD)", false), (folder.clone(), "(F)", false)],
            || fs::metadata(&folder).is_err(),
        )
    }

    /// Neither the folder nor the one inside it can be opened or listed, though
    /// the folders around them can.
    fn unopened(folder: PathBuf, inside: PathBuf) -> Option<Self> {
        let held = folder.clone();
        Self::deny(
            vec![(inside, "(S)", false), (folder, "(S)", false)],
            move || fs::read_dir(&held).is_err(),
        )
    }

    /// Where the link leads cannot be read.
    fn link(link: PathBuf) -> Option<Self> {
        let around = link.parent().unwrap().to_path_buf();
        // Listing stays: it is what tells that there is a link.
        Self::deny(vec![(link.clone(), "(S,RA)", true)], || {
            fs::read_link(&link).is_err() && fs::read_dir(&around).is_ok()
        })
    }

    fn deny(rights: Vec<(PathBuf, &str, bool)>, held: impl Fn() -> bool) -> Option<Self> {
        let user = std::env::var("USERNAME").unwrap();
        let mut closed = Self { denied: Vec::new() };
        for (path, right, link) in rights {
            icacls(&path, &["/deny", &format!("{user}:{right}")], link);
            closed.denied.push((path, link));
        }
        if held() {
            return Some(closed);
        }
        // A process with the backup privilege turned on, as under an elevated
        // Git Bash, is not stopped. In CI the test must run.
        assert!(
            std::env::var_os("GITHUB_ACTIONS").is_none(),
            "rights were not enforced"
        );
        let _ = writeln!(io::stderr(), "skipped: rights do not stop this process");
        None
    }
}

impl Drop for Closed {
    fn drop(&mut self) {
        let user = std::env::var("USERNAME").unwrap();
        // In the order they were denied: the one around must allow listing again first.
        for (path, link) in &self.denied {
            icacls(path, &["/remove:d", &user], *link);
        }
    }
}

fn icacls(path: &Path, arguments: &[&str], link: bool) {
    let mut command = Command::new("icacls");
    command.arg(path).args(arguments);
    if link {
        command.arg("/L");
    }
    let done = command.output().unwrap();
    // A second panic while unwinding would end the whole run.
    if !std::thread::panicking() {
        assert!(done.status.success(), "icacls failed");
    }
}

#[test]
fn a_place_that_cannot_be_looked_at_is_an_error() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Data\closed\secret")).unwrap();
    fs::create_dir_all(sim.at(r"Users\other\closed\secret")).unwrap();
    let tree = scan(&sim.root);

    let Some(_shut) = Closed::new(sim.at(r"Data\closed\secret")) else {
        return;
    };
    let mut pc = sim.pc_value();
    pc.synced = vec![plain(sim.at(r"Data\closed\secret"))];
    let result = protect(&tree, &sim.root, &once(pc));
    assert!(
        matches!(result, Err(PlacesError::Unreadable(_))),
        "not refused"
    );

    // Nor does a protection at the point where the way is lost excuse it.
    let _also_shut = Closed::new(sim.at(r"Users\other\closed\secret")).unwrap();
    let mut pc = sim.pc_value();
    pc.synced = vec![plain(sim.at(r"Users\other\closed\secret"))];
    let result = protect(&tree, &sim.root, &once(pc));
    assert!(
        matches!(result, Err(PlacesError::Unreadable(_))),
        "not refused"
    );
}

fn symlink_dir(link: &Path, target: &Path) {
    // Needs administrator rights or developer mode, which the runners have.
    std::os::windows::fs::symlink_dir(target, link).unwrap();
}

/// The root handed to the source of places.
struct Asked<'a> {
    sim: &'a Sim,
    hops: std::cell::RefCell<Vec<PathBuf>>,
}

impl Source for Asked<'_> {
    fn pc(&self, hops: &[PathBuf]) -> io::Result<Pc> {
        *self.hops.borrow_mut() = hops.to_vec();
        self.sim.pc(hops)
    }
}

#[test]
fn the_source_is_asked_about_the_folder_that_is_really_scanned() {
    let sim = Sim::new();
    let tree = sim.scan("Users");
    junction(&sim.at("People"), &sim.at("Users"));
    let asked = Asked {
        sim: &sim,
        hops: Default::default(),
    };
    protect(&tree, &sim.at("People"), &asked).unwrap();
    let root = asked.hops.take().pop().unwrap();
    assert!(root.as_os_str().as_encoded_bytes().starts_with(br"\\?\"));
    assert!(root.ends_with("Users"), "not the folder behind the link");
}

/// A drive letter standing for a folder, removed when dropped.
struct Substituted(String);

impl Substituted {
    fn new(folder: &Path) -> Self {
        let drive = (b'H'..=b'Z')
            .rev()
            .map(|letter| format!("{}:", letter as char))
            .find(|drive| !Path::new(&format!("{drive}\\")).exists())
            .unwrap();
        let made = Command::new("subst").arg(&drive).arg(folder).output();
        assert!(made.unwrap().status.success(), "subst failed");
        Self(drive)
    }
}

impl Drop for Substituted {
    fn drop(&mut self) {
        let _ = Command::new("subst").args([&self.0, "/D"]).output();
    }
}

#[test]
fn a_substituted_drive_is_the_folder_it_stands_for() {
    // A drive letter is seen by the whole session of whoever runs the tests, and
    // stays if the run is ended: only a runner of CI is given one.
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        let _ = writeln!(io::stderr(), "skipped: makes a drive letter, only in CI");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("child")).unwrap();
    let drive = Substituted::new(temp.path());
    let root = PathBuf::from(format!("{}\\", drive.0));
    let tree = scan(&root);
    let result = protected_places(&tree, &root);
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|e| e.to_string().len())
    );
}

#[test]
fn a_link_inside_windows_frees_nothing() {
    let sim = Sim::new();
    fs::write(sim.at(r"Windows\explorer.exe"), b"x").unwrap();
    fs::write(sim.at(r"Windows\System32\kernel32.dll"), b"x").unwrap();
    fs::remove_dir_all(sim.at(r"Windows\Temp")).unwrap();
    junction(&sim.at(r"Windows\Temp"), &sim.at(r"Windows\System32"));
    std::os::windows::fs::symlink_file(
        sim.at(r"Windows\explorer.exe"),
        sim.at(r"Windows\MEMORY.DMP"),
    )
    .unwrap();
    let (tree, result) = sim.with(|_| {});
    let protected = result.unwrap();
    for path in [r"Windows\System32\kernel32.dll", r"Windows\explorer.exe"] {
        assert_eq!(
            refused_as(&tree, &protected, path),
            PlaceKind::Locked,
            "{path}"
        );
    }
}

#[test]
fn a_system_folder_of_the_volume_stays_locked_when_scanned_alone() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Config.Msi\Logs\old")).unwrap();
    set_system(&sim.at("Config.Msi"));
    for (scanned, child) in [("Config.Msi", "Logs"), (r"Config.Msi\Logs", "old")] {
        let tree = sim.scan(scanned);
        let protected = protect(&tree, &sim.at(scanned), &sim).unwrap();
        assert_eq!(
            refused_as(&tree, &protected, child),
            PlaceKind::Locked,
            "{scanned}"
        );
    }
}

#[test]
fn a_blocked_place_of_unknown_position_is_never_dropped() {
    let sim = Sim::new();
    let tree = sim.scan(r"Windows\System32");
    let root = match super::resolve(&sim.at(r"Windows\System32"), true).looked {
        super::Looked::Found { real, .. } => real,
        _ => panic!("not found"),
    };
    let finder = super::Finder {
        root,
        local_only: true,
        found: Vec::new(),
        hidden: vec![super::Hidden {
            spelled: PathBuf::from(r"C:\Windows"),
            above: None,
            way: Vec::new(),
            excusable: false,
        }],
        missing: Vec::new(),
        applications: Vec::new(),
    };
    let result = super::map(&tree, finder, false);
    assert!(
        matches!(result, Err(PlacesError::Unreadable(_))),
        "not refused"
    );
}

#[test]
fn links_in_a_circle_are_never_covered() {
    let sim = Sim::new();
    fs::create_dir(sim.at(r"Data")).unwrap();
    fs::create_dir(sim.at(r"Data\b")).unwrap();
    junction(&sim.at(r"Data\a"), &sim.at(r"Data\b"));
    fs::remove_dir(sim.at(r"Data\b")).unwrap();
    junction(&sim.at(r"Data\b"), &sim.at(r"Data\a"));
    let tree = sim.scan("Windows");
    let mut pc = sim.pc_value();
    pc.synced = vec![plain(sim.at(r"Data\a"))];
    let result = protect(&tree, &sim.at("Windows"), &once(pc));
    assert!(
        matches!(result, Err(PlacesError::Unreadable(_))),
        "not refused"
    );
}

#[test]
fn a_blocked_place_under_an_exception_is_not_covered_by_what_it_lifts() {
    let sim = Sim::new();
    fs::create_dir(sim.at(r"Windows\Temp\secret")).unwrap();
    let tree = scan(&sim.root);
    let Some(_shut) = Closed::new(sim.at(r"Windows\Temp\secret")) else {
        return;
    };
    let mut pc = sim.pc_value();
    pc.synced = vec![plain(sim.at(r"Windows\Temp\secret"))];
    let result = protect(&tree, &sim.root, &once(pc));
    assert!(
        matches!(result, Err(PlacesError::Unreadable(_))),
        "not refused"
    );
}

#[test]
fn a_folder_windows_does_not_name_is_an_error_or_its_usual_one() {
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::core::GUID;

    let same = |a: &GUID, b: &GUID| {
        (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
    };
    let without = |lacked: GUID| {
        super::system::known_folders(&|id| {
            Ok((!same(id, &lacked)).then(|| {
                if same(id, &FOLDERID_Profile) {
                    PathBuf::from(r"C:\Users\me")
                } else {
                    PathBuf::from(format!(r"C:\known\{:x}", id.data1))
                }
            }))
        })
    };
    for id in [
        FOLDERID_ProgramData,
        FOLDERID_RoamingAppData,
        FOLDERID_LocalAppDataLow,
        FOLDERID_ProgramFilesX86,
    ] {
        assert!(without(id).is_err(), "{:x}", id.data1);
    }
    for (id, name) in [
        (FOLDERID_Desktop, "Desktop"),
        (FOLDERID_Documents, "Documents"),
        (FOLDERID_Downloads, "Downloads"),
        (FOLDERID_Pictures, "Pictures"),
        (FOLDERID_Music, "Music"),
        (FOLDERID_Videos, "Videos"),
    ] {
        let usual = PathBuf::from(r"C:\Users\me").join(name);
        assert!(without(id).unwrap().folders.contains(&usual), "{name}");
    }
    assert!(without(FOLDERID_ProgramFilesX64).is_ok());
}

#[test]
fn own_data_spelled_with_forward_slashes_is_found() {
    let sim = Sim::new();
    let data = sim.at(r"Users\me\AppData\Local\Gigasift");
    let spelled = data.to_str().unwrap().replace('\\', "/");
    let (tree, result) = sim.with(|pc| pc.data = vec![PathBuf::from(&spelled)]);
    assert_eq!(
        kinds(&tree, &result.unwrap(), r"Users\me\AppData\Local\Gigasift"),
        [PlaceKind::OwnData]
    );
}

#[test]
fn every_link_of_a_chain_is_protected() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Data\RealDocs")).unwrap();
    fs::remove_dir(sim.at(r"Users\me\Documents")).unwrap();
    junction(&sim.at(r"Data\Mid2"), &sim.at(r"Data\RealDocs"));
    symlink_dir(&sim.at(r"Data\Mid1"), Path::new(r"..\Data\Mid2"));
    junction(&sim.at(r"Users\me\Documents"), &sim.at(r"Data\Mid1"));
    let (tree, result) = sim.with(|_| {});
    let protected = result.unwrap();
    for path in [
        r"Users\me\Documents",
        r"Data\Mid1",
        r"Data\Mid2",
        r"Data\RealDocs",
    ] {
        assert_eq!(
            kinds(&tree, &protected, path),
            [PlaceKind::RootOnly],
            "{path}"
        );
    }
}

#[test]
fn a_link_deeper_than_the_old_limit_of_paths_is_followed() {
    let sim = Sim::new();
    let deep = format!(r"Data\{}\{}", "a".repeat(150), "b".repeat(150));
    fs::create_dir_all(sim.at(&deep)).unwrap();
    fs::create_dir_all(sim.at(r"Data\target")).unwrap();
    let link = format!(r"{deep}\link");
    symlink_dir(&sim.at(&link), &sim.at(r"Data\target"));
    let (tree, result) = sim.with(|pc| pc.synced = vec![plain(sim.at(&link))]);
    let protected = result.unwrap();
    for path in [link.as_str(), r"Data\target"] {
        assert_eq!(
            kinds(&tree, &protected, path),
            [PlaceKind::Synced],
            "{path}"
        );
    }
}

#[test]
fn a_blocked_place_behind_a_link_is_looked_for_where_the_link_leads() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Area\Target\Sub")).unwrap();
    fs::create_dir(sim.at("Data")).unwrap();
    junction(&sim.at(r"Data\Link"), &sim.at(r"Area\Target"));
    let tree = sim.scan("Area");
    let Some(_shut) = Closed::unopened(sim.at(r"Area\Target"), sim.at(r"Area\Target\Sub")) else {
        return;
    };
    let mut pc = sim.pc_value();
    pc.synced = vec![plain(sim.at(r"Data\Link\Sub"))];
    let result = protect(&tree, &sim.at("Area"), &once(pc));
    assert!(
        matches!(result, Err(PlacesError::Unreadable(_))),
        "not refused"
    );
}

#[test]
fn a_link_that_cannot_be_read_is_not_taken_for_its_target() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Data\shut")).unwrap();
    fs::create_dir_all(sim.at("Target")).unwrap();
    let link = sim.at(r"Data\shut\Link");
    junction(&link, &sim.at("Target"));
    let tree = scan(&sim.root);
    let Some(_shut) = Closed::link(link.clone()) else {
        return;
    };
    let mut pc = sim.pc_value();
    pc.synced = vec![plain(link)];
    let result = protect(&tree, &sim.root, &once(pc));
    assert!(
        matches!(result, Err(PlacesError::Unreadable(_))),
        "not refused"
    );
}

#[test]
fn a_link_to_a_server_is_not_followed() {
    let sim = Sim::new();
    let link = sim.at(r"Users\me\RemoteLink");
    // A name no server can have.
    symlink_dir(&link, Path::new(r"\\server.invalid\share\folder"));
    let tree = scan(&sim.root);
    let mut pc = sim.pc_value();
    pc.synced = vec![plain(link)];
    let protected = protect(&tree, &sim.root, &once(pc)).unwrap();
    assert_eq!(
        kinds(&tree, &protected, r"Users\me\RemoteLink"),
        [PlaceKind::Synced]
    );
}

/// Two folders of the simulation that stand for two volumes, the first one with
/// Windows.
fn two_volumes(sim: &Sim) -> Pc {
    fs::create_dir_all(sim.at("C")).unwrap();
    fs::create_dir_all(sim.at("D")).unwrap();
    let mut pc = sim.pc_value();
    pc.volumes = vec![mount(sim.at("C")), mount(sim.at("D"))];
    pc
}

/// What a scan of `scanned` says of the folder `child` in it.
fn scanned_alone(sim: &Sim, pc: Pc, scanned: &str, child: &str) -> Verdict {
    let tree = sim.scan(scanned);
    let protected = protect(&tree, &sim.at(scanned), &once(pc)).unwrap();
    verdict(&tree, &protected, child)
}

fn assert_locked(verdict: Verdict, what: &str) {
    assert!(
        matches!(
            verdict,
            Verdict::Refused(Refusal::Protected(place)) if place.kind == PlaceKind::Locked
        ),
        "{what}: {verdict:?}"
    );
}

#[test]
fn a_volume_folder_that_is_a_link_is_locked_on_both_volumes() {
    let sim = Sim::new();
    two_volumes(&sim);
    fs::create_dir_all(sim.at(r"D\Vault\old")).unwrap();
    junction(&sim.at(r"C\RECOVERY"), &sim.at(r"D\Vault"));
    for scanned in [r"C\RECOVERY", r"D\Vault"] {
        let found = scanned_alone(&sim, two_volumes(&sim), scanned, "old");
        assert_locked(found, scanned);
    }
}

#[test]
fn a_link_followed_out_of_a_volume_folder_locks_what_it_leads_to() {
    let sim = Sim::new();
    two_volumes(&sim);
    for (folder, target) in [("Recovery", "one"), ("Config.Msi", "two")] {
        fs::create_dir_all(sim.at(&format!(r"D\{target}\old"))).unwrap();
        fs::create_dir_all(sim.at(&format!(r"C\{folder}"))).unwrap();
        junction(
            &sim.at(&format!(r"C\{folder}\Link")),
            &sim.at(&format!(r"D\{target}")),
        );
    }
    set_system(&sim.at(r"C\Config.Msi"));
    for scanned in [r"C\Recovery\Link", r"C\Config.Msi\Link"] {
        let found = scanned_alone(&sim, two_volumes(&sim), scanned, "old");
        assert_locked(found, scanned);
    }
}

#[test]
fn a_cloud_volume_on_the_way_is_synced_as_a_whole() {
    let sim = Sim::new();
    two_volumes(&sim);
    fs::create_dir_all(sim.at(r"D\Vault\old")).unwrap();
    junction(&sim.at(r"C\Link"), &sim.at(r"D\Vault"));
    let mut pc = two_volumes(&sim);
    pc.volumes[0].cloud = true;
    let tree = sim.scan(r"C\Link");
    let protected = protect(&tree, &sim.at(r"C\Link"), &once(pc)).unwrap();
    assert_eq!(kinds(&tree, &protected, ""), [PlaceKind::Synced]);
}

#[test]
fn the_volumes_asked_about_are_those_on_the_way_and_the_one_of_windows() {
    let hops = [r"C:\link", r"D:\a\link", r"D:\folder"].map(PathBuf::from);
    let found = super::system::mounts(&hops, Path::new(r"E:\Windows"));
    assert_eq!(found, [r"C:\", r"D:\", r"E:\"].map(PathBuf::from));
}

#[test]
fn nothing_is_free_in_a_windows_reached_through_a_link() {
    let sim = Sim::new();
    fs::rename(sim.at("Windows"), sim.at("OS")).unwrap();
    junction(&sim.at("Windows"), &sim.at("OS"));
    let (tree, result) = sim.with(|_| {});
    let protected = result.unwrap();
    assert_eq!(
        refused_as(&tree, &protected, r"OS\Temp\old"),
        PlaceKind::Locked
    );
}

#[test]
fn the_names_looked_up_are_those_of_the_disk() {
    let sim = Sim::new();
    for (from, to) in [
        (r"Windows\Temp", r"Windows\TEMP"),
        (r"Windows\Minidump", r"Windows\MINIDUMP"),
        ("$Recycle.Bin", "$RECYCLE.BIN"),
        (r"Program Files\WindowsApps", r"Program Files\WINDOWSAPPS"),
    ] {
        fs::rename(sim.at(from), sim.at(to)).unwrap();
    }
    fs::write(sim.at(r"Windows\memory.dmp"), b"x").unwrap();
    let (tree, result) = sim.with(|_| {});
    let protected = result.unwrap();
    for (path, kind) in [
        (r"Windows\TEMP", PlaceKind::FreeInside),
        (r"Windows\MINIDUMP", PlaceKind::FreeInside),
        (r"Windows\memory.dmp", PlaceKind::Free),
        ("$RECYCLE.BIN", PlaceKind::Locked),
        (r"Program Files\WINDOWSAPPS", PlaceKind::Locked),
    ] {
        assert_eq!(kinds(&tree, &protected, path), [kind], "{path}");
    }
    assert_eq!(
        verdict(&tree, &protected, r"Windows\TEMP\old"),
        Verdict::Allowed
    );
}

#[test]
fn a_way_lost_elsewhere_is_an_error_for_every_scan() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Users\other\closed\secret")).unwrap();
    let tree = sim.scan("Windows");
    let Some(_shut) = Closed::new(sim.at(r"Users\other\closed\secret")) else {
        return;
    };
    let hidden = sim.at(r"Users\other\closed\secret");
    let changes: [&dyn Fn(&mut Pc); 4] = [
        &|pc| pc.synced = vec![plain(hidden.clone())],
        &|pc| pc.profiles = vec![plain(hidden.clone())],
        &|pc| pc.data = vec![hidden.clone()],
        &|pc| pc.folders.push(hidden.clone()),
    ];
    for (number, change) in changes.iter().enumerate() {
        let mut pc = sim.pc_value();
        change(&mut pc);
        let result = protect(&tree, &sim.at("Windows"), &once(pc));
        assert!(
            matches!(result, Err(PlacesError::Unreadable(_))),
            "not refused: {number}"
        );
    }
}

/// Windows names the profiles of its own accounts, and the one of the system is
/// in a folder that only administrators may list.
#[test]
fn a_profile_lost_inside_windows_stops_no_scan() {
    let sim = Sim::new();
    let profile = sim.at(r"Windows\System32\config\systemprofile");
    let free = sim.at(r"Windows\Temp\closed\secret");
    fs::create_dir_all(&profile).unwrap();
    fs::create_dir_all(&free).unwrap();
    let whole = scan(&sim.root);
    let other = sim.scan("Users");
    let Some(_shut) = Closed::unopened(sim.at(r"Windows\System32\config"), profile.clone()) else {
        return;
    };
    let _also = Closed::unopened(sim.at(r"Windows\Temp\closed"), free.clone()).unwrap();

    for (tree, scanned) in [(&whole, ""), (&other, "Users")] {
        let mut pc = sim.pc_value();
        pc.profiles.push(plain(profile.clone()));
        let result = protect(tree, &sim.at(scanned), &once(pc));
        assert!(result.is_ok(), "refused: {scanned:?}");
    }
    // Where something may be freed, and for what is not a profile, it stays an
    // error.
    let changes: [&dyn Fn(&mut Pc); 3] = [
        &|pc| pc.profiles.push(plain(free.clone())),
        &|pc| pc.synced.push(plain(profile.clone())),
        &|pc| pc.data.push(profile.clone()),
    ];
    for (number, change) in changes.iter().enumerate() {
        let mut pc = sim.pc_value();
        change(&mut pc);
        let result = protect(&whole, &sim.root, &once(pc));
        assert!(
            matches!(result, Err(PlacesError::Unreadable(_))),
            "not refused: {number}"
        );
    }
}

#[test]
fn a_program_whose_way_is_lost_needs_a_certain_protection_there() {
    let sim = Sim::new();
    fs::create_dir_all(sim.at(r"Program Files\WindowsApps\closed\secret")).unwrap();
    fs::create_dir_all(sim.at(r"Program Files\Vendor\closed\secret")).unwrap();
    let tree = scan(&sim.root);
    let locked = sim.at(r"Program Files\WindowsApps\closed\secret");
    let open = sim.at(r"Program Files\Vendor\closed\secret");
    let Some(_first) = Closed::new(locked.clone()) else {
        return;
    };
    let _second = Closed::new(open.clone()).unwrap();
    let mut pc = sim.pc_value();
    pc.installs = vec![locked.into()];
    assert!(protect(&tree, &sim.root, &once(pc)).is_ok());
    let mut pc = sim.pc_value();
    pc.installs = vec![open.into()];
    let result = protect(&tree, &sim.root, &once(pc));
    assert!(
        matches!(result, Err(PlacesError::Unreadable(_))),
        "not refused"
    );

    // Elsewhere in Program Files the lost way may still lead to what is
    // scanned; outside of it no program counts.
    for (scanned, refused) in [(r"Program Files\App", true), ("Windows", false)] {
        let tree = sim.scan(scanned);
        let mut pc = sim.pc_value();
        pc.installs = vec![sim.at(r"Program Files\Vendor\closed\secret").into()];
        let result = protect(&tree, &sim.at(scanned), &once(pc));
        assert_eq!(result.is_err(), refused, "{scanned}");
        let mut pc = sim.pc_value();
        pc.installs = vec![sim.at(r"Program Files\WindowsApps\closed\secret").into()];
        assert!(
            protect(&tree, &sim.at(scanned), &once(pc)).is_ok(),
            "{scanned}"
        );
    }
}

#[test]
fn a_folder_written_with_the_name_of_its_volume_is_found() {
    let sim = Sim::new();
    let real = match super::resolve(&sim.at(r"Users\other"), true).looked {
        super::Looked::Found { real, .. } => real,
        _ => panic!("not found"),
    };
    assert!(
        real.as_os_str()
            .as_encoded_bytes()
            .starts_with(br"\\?\Volume{")
    );
    let (tree, result) = sim.with(|pc| pc.profiles = vec![plain(real.clone())]);
    assert_eq!(
        kinds(&tree, &result.unwrap(), r"Users\other"),
        [PlaceKind::OtherProfile]
    );
}

#[test]
fn a_folder_the_registry_names_and_that_cannot_be_followed_is_an_error() {
    let sim = Sim::new();
    for raw in [
        r"\Users\other",
        "C:other",
        r"\\.\C:\Users",
        r"\\?\GLOBALROOT\Device\x",
        r"%GIGASIFT_NOT_SET%\x",
    ] {
        for synced in [false, true] {
            let (_, result) = sim.with(|pc| {
                let list = if synced {
                    &mut pc.synced
                } else {
                    &mut pc.profiles
                };
                list.push(expanding(raw));
            });
            assert!(
                matches!(result, Err(PlacesError::Unreadable(_))),
                "not refused: {raw}"
            );
        }
    }
    for raw in ["", "   ", "\"\"", r"relative\path", "https://host/folder"] {
        let (_, result) = sim.with(|pc| {
            pc.profiles.push(plain(raw));
            pc.synced.push(plain(raw));
        });
        assert!(result.is_ok(), "refused: {raw}");
    }
    // A program counts only inside Program Files, and one entry of the registry
    // that no one can follow must not stop every scan.
    let (_, result) = sim.with(|pc| pc.installs.push(r"\Users\other".into()));
    assert!(result.is_ok());
}

#[test]
fn a_value_of_the_registry_that_is_not_text_is_not_silence() {
    use windows_sys::Win32::System::Registry::{REG_BINARY, REG_EXPAND_SZ, REG_SZ};
    let data: Vec<u16> = "C:\\x\0".encode_utf16().collect();
    assert_eq!(
        crate::registry::value_text(REG_SZ, &data),
        Ok(Some(plain(r"C:\x")))
    );
    assert_eq!(
        crate::registry::value_text(REG_EXPAND_SZ, &data),
        Ok(Some(expanding(r"C:\x")))
    );
    assert_eq!(crate::registry::value_text(REG_BINARY, &data), Err(()));
    assert_eq!(crate::registry::value_text(REG_BINARY, &[]), Ok(None));
}

#[test]
fn a_path_that_cannot_be_made_whole_is_not_taken_for_absent() {
    let looked = super::resolve(Path::new(""), true).looked;
    assert!(matches!(looked, super::Looked::Blocked { above: None }));
}

#[test]
fn a_cloud_volume_takes_no_program_away() {
    let sim = Sim::new();
    fs::write(sim.at(r"Program Files\App\bin\tool.dll"), b"x").unwrap();
    let scanned = r"Program Files\App\bin";
    let mut pc = sim.pc_value();
    pc.volumes[0].cloud = true;
    let tree = sim.scan(scanned);
    let protected = protect(&tree, &sim.at(scanned), &once(pc)).unwrap();
    assert_eq!(
        kinds(&tree, &protected, ""),
        [PlaceKind::Program, PlaceKind::Synced]
    );
    assert_eq!(
        refused_as(&tree, &protected, "tool.dll"),
        PlaceKind::Program
    );
}

#[test]
fn a_lock_from_the_way_takes_no_program_away() {
    let sim = Sim::new();
    fs::create_dir(sim.at("Recovery")).unwrap();
    junction(&sim.at(r"Recovery\Link"), &sim.at(r"Program Files\App\bin"));
    let tree = sim.scan(r"Recovery\Link");
    let protected = protect(&tree, &sim.at(r"Recovery\Link"), &sim).unwrap();
    assert_eq!(
        kinds(&tree, &protected, ""),
        [PlaceKind::Locked, PlaceKind::Program]
    );
}

#[test]
fn prefixes_are_read_in_any_case() {
    let sim = Sim::new();
    let real = match super::resolve(&sim.at(r"Users\other"), true).looked {
        super::Looked::Found { real, .. } => real,
        _ => panic!("not found"),
    };
    let lower = real.to_str().unwrap().replacen("Volume{", "volume{", 1);
    assert_ne!(Path::new(&lower), real);
    assert!(matches!(
        super::resolve(Path::new(&lower), true).looked,
        super::Looked::Found { .. }
    ));
    let (tree, result) = sim.with(|pc| pc.profiles = vec![plain(lower.clone())]);
    assert_eq!(
        kinds(&tree, &result.expect("refused"), r"Users\other"),
        [PlaceKind::OtherProfile]
    );
    // A name no server can have: it is not asked either way.
    let share = r"\\?\unc\server.invalid\share\folder";
    assert!(matches!(
        super::resolve(Path::new(share), true).looked,
        super::Looked::Remote
    ));
    let (_, result) = sim.with(|pc| pc.synced.push(plain(share)));
    assert!(result.is_ok(), "refused");
}

#[test]
fn a_variable_that_is_not_set_leaves_a_place_untold() {
    let sim = Sim::new();
    let unset = sim.at(r"Users\%GIGASIFT_NOT_SET%\Alice");
    // Also when a folder has that very name: the variable may be the way to
    // another one, for whoever has it set.
    for exists in [false, true] {
        if exists {
            fs::create_dir_all(&unset).unwrap();
        }
        for synced in [false, true] {
            let (_, result) = sim.with(|pc| {
                let list = if synced {
                    &mut pc.synced
                } else {
                    &mut pc.profiles
                };
                list.push(expanding(unset.clone()));
            });
            assert!(
                matches!(result, Err(PlacesError::Unreadable(_))),
                "not refused: {exists} {synced}"
            );
        }
    }
}

#[test]
fn a_text_that_is_not_to_be_expanded_is_the_name_of_a_folder() {
    let sim = Sim::new();
    // The variable is set, and is part of the name all the same.
    assert!(std::env::var_os("SystemRoot").is_some());
    let name = r"Users\%SystemRoot%\Alice";
    fs::create_dir_all(sim.at(name)).unwrap();
    let (tree, result) = sim.with(|pc| pc.profiles.push(plain(sim.at(name))));
    assert_eq!(
        kinds(&tree, &result.expect("refused"), name),
        [PlaceKind::OtherProfile]
    );
}

#[test]
fn a_folder_with_percent_signs_that_is_not_there_is_only_missing() {
    let sim = Sim::new();
    let gone = sim.at(r"Sync\%USERNAME%\%GIGASIFT_NOT_SET%");
    let (_, result) = sim.with(|pc| pc.synced.push(plain(gone.clone())));
    let protected = result.expect("refused");
    assert!(
        protected.missing.contains(&gone),
        "not told as missing under its own name"
    );
}

#[test]
fn a_folder_windows_names_itself_is_not_expanded() {
    let folder = PathBuf::from(r"C:\Users\%USERNAME%\OneDrive");
    assert_eq!(
        super::system::synced_folders(Vec::new(), Some(folder.clone())),
        [plain(folder)]
    );
}

/// Only reads, and prints numbers alone: the paths of a PC are private.
#[test]
fn the_places_of_this_pc_are_found() {
    let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let volume = windows.ancestors().last().unwrap().to_path_buf();

    // A tree of the folders the places lie in, not of the whole volume.
    let pc = super::system::Windows
        .pc(std::slice::from_ref(&volume))
        .unwrap();
    let mut paths = vec![pc.windows.clone(), pc.profile.clone()];
    let free = super::FREE_FOLDERS_IN_WINDOWS
        .iter()
        .chain(&super::FREE_FILES_IN_WINDOWS);
    paths.extend(free.map(|name| pc.windows.join(name)));
    paths.extend(pc.program_files.iter().cloned());
    paths.extend(pc.folders.iter().cloned());
    paths.extend(pc.data.iter().cloned());
    paths.extend(pc.program.clone());
    for value in pc.profiles.iter().chain(&pc.synced) {
        paths.extend(super::system::located(value).ok().flatten());
    }
    for raw in &pc.installs {
        paths.extend(super::system::cleaned(raw, true).ok().flatten());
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
    // Nothing is free in a Windows folder that a link leads to.
    if super::resolve(&pc.windows, true).links.is_empty() {
        assert!(count(PlaceKind::FreeInside) >= 1);
    }
    assert!(Guard::new(&tree, &protected.places).is_ok());
}

/// The root of a volume with the entries of every folder on the way to the
/// paths, and nothing below them.
fn listed_tree(volume: &Path, paths: &[PathBuf]) -> Tree {
    use gigasift_core::record::{Flags, Link, Record};
    use gigasift_core::tree::TreeBuilder;
    use std::collections::{BTreeSet, HashMap};
    use std::os::windows::fs::MetadataExt;

    let mut folders: BTreeSet<PathBuf> = BTreeSet::from([volume.to_path_buf()]);
    for path in paths {
        if let super::Looked::Found { .. } = super::resolve(path, true).looked {
            // The real names, to list what is really on the way.
            let real = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            for spelled in [path.as_path(), real.as_path()] {
                // The folders themselves too, for what a rule keeps inside them.
                folders.extend(spelled.ancestors().map(Path::to_path_buf));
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

/// The known folders of a PC whose profile is `C:\Users\me` and whose local application data
/// is at `local`.
fn known_with_local_at(local: &str) -> super::system::KnownFolders {
    use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Profile};

    super::system::known_folders(&|id| {
        let is = |one: windows_sys::core::GUID| (id.data1, id.data4) == (one.data1, one.data4);
        let path = if is(FOLDERID_LocalAppData) {
            local
        } else if is(FOLDERID_Profile) {
            r"C:\Users\me"
        } else {
            r"C:\known"
        };
        Ok(Some(PathBuf::from(path)))
    })
    .unwrap()
}

#[test]
fn the_appdata_of_the_profile_is_the_one_where_it_is_and_not_by_its_name() {
    let around = PathBuf::from(r"C:\Users\me\AppData");
    for local in [
        r"C:\Users\me\AppData\Local",
        r"D:\Local",
        r"D:\Work\AppData\Local",
    ] {
        let known = known_with_local_at(local);
        for folders in [&known.folders, &known.app_data] {
            assert!(folders.contains(&PathBuf::from(local)), "{local}");
            assert!(folders.contains(&around), "{local}");
            // What is around a folder that was moved is of nobody.
            for free in [r"D:\", r"D:\Work", r"D:\Work\AppData"] {
                assert!(!folders.contains(&PathBuf::from(free)), "{local}: {free}");
            }
        }
    }
}

#[test]
fn a_profile_lost_inside_windows_stops_no_scan_of_what_is_free_there() {
    let sim = Sim::new();
    let profile = sim.at(r"Windows\System32\config\systemprofile");
    fs::create_dir_all(&profile).unwrap();
    let scans = [
        r"Windows\Temp",
        r"Windows\Minidump",
        r"Windows\LiveKernelReports",
    ]
    .map(|scanned| (scanned, sim.scan(scanned)));
    let Some(_shut) = Closed::unopened(sim.at(r"Windows\System32\config"), profile.clone()) else {
        return;
    };
    for (scanned, tree) in &scans {
        let mut pc = sim.pc_value();
        pc.profiles.push(plain(profile.clone()));
        let result = protect(tree, &sim.at(scanned), &once(pc));
        assert!(result.is_ok(), "refused: {scanned:?}");
    }
}

/// A registered program counts only where the registered path is inside `Program Files`.
#[test]
fn a_program_registered_elsewhere_that_cannot_be_followed_stops_nothing() {
    let sim = Sim::new();
    let circle = sim.at(r"Tools\circle");
    junction(&circle, &circle);
    let inner = sim.at(r"Program Files\circle");
    // Made before what it leads to goes round.
    let alias = sim.at(r"Tools\alias");
    junction(&alias, &inner);
    junction(&inner, &inner);
    let tree = scan(&sim.root);
    let protect_with = |install: PathBuf| {
        let mut pc = sim.pc_value();
        pc.installs = vec![install.into()];
        protect(&tree, &sim.root, &once(pc)).map(|_| ())
    };

    let elsewhere = protect_with(circle.join("App"));
    assert!(elsewhere.is_ok(), "{elsewhere:?}");
    for install in [inner.join("App"), sim.at(r"PROGRAM FILES\circle\App")] {
        let result = protect_with(install);
        assert!(
            matches!(result, Err(PlacesError::Unreadable(_))),
            "not refused: {result:?}"
        );
    }

    // A registration that leads into `Program Files`, or is spelled another way, counts too.
    let mut verbatim = OsString::from(r"\\?\");
    verbatim.push(inner.join("App"));
    for install in [alias.join("App"), PathBuf::from(verbatim)] {
        let result = protect_with(install.clone());
        assert!(
            matches!(result, Err(PlacesError::Unreadable(_))),
            "not refused: {install:?}, {result:?}"
        );
    }

    // Lost at the root of the volume, which is around `Program Files`.
    fs::create_dir_all(sim.at(r"Shut\App")).unwrap();
    let tree = scan(&sim.root);
    let Some(_shut) = Closed::new(sim.at("Shut")) else {
        return;
    };
    let mut pc = sim.pc_value();
    pc.installs = vec![sim.at(r"Shut\App").into()];
    let result = protect(&tree, &sim.root, &once(pc)).map(|_| ());
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn what_is_registered_may_be_in_a_folder_however_it_is_spelled() {
    let within = |path: &str| super::may_be_within(Path::new(path), Path::new(r"C:\Program Files"));
    for path in [
        r"c:\PROGRAM FILES\App",
        r"\\?\C:\Program Files\App",
        r"\\?\C:\Tools\..\Program Files\App",
        // A short name can stand for any.
        r"C:\PROGRA~1\App",
    ] {
        assert!(within(path), "{path}");
    }
    for path in [
        r"C:\Tools\App",
        r"D:\Program Files\App",
        r"C:\Users\LONGNA~1\Program Files",
        r"C:\Program~Files\App",
    ] {
        assert!(!within(path), "{path}");
    }
}

/// The tree of everything below `root`, and further entries, each by the folder it is in.
fn built(root: &Path, extra: &[(&str, &str, bool)]) -> Tree {
    use gigasift_core::record::{Flags, Link, Record};
    use gigasift_core::tree::TreeBuilder;
    use std::collections::HashMap;

    let mut builder = TreeBuilder::new(1, b"volume");
    let mut ids = HashMap::from([(PathBuf::new(), 1u64)]);
    let mut next = 2;
    let mut add = |builder: &mut TreeBuilder, parent: u64, name: &OsStr, folder: bool| {
        builder.add(&Record {
            file_id: next,
            links: &[Link {
                parent_id: parent,
                name: name.as_encoded_bytes(),
            }],
            logical: 0,
            allocated: 0,
            modified: 0,
            flags: if folder {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
        });
        next += 1;
        next - 1
    };
    let mut pending = vec![PathBuf::new()];
    while let Some(below) = pending.pop() {
        for entry in fs::read_dir(root.join(&below)).unwrap() {
            let entry = entry.unwrap();
            let folder = entry.file_type().unwrap().is_dir();
            let path = below.join(entry.file_name());
            let id = add(&mut builder, ids[&below], &entry.file_name(), folder);
            if folder {
                ids.insert(path.clone(), id);
                pending.push(path);
            }
        }
    }
    for &(parent, name, folder) in extra {
        add(&mut builder, ids[Path::new(parent)], name.as_ref(), folder);
    }
    builder.finish()
}

fn nodes(tree: &Tree, path: &str) -> Vec<NodeId> {
    path.split('\\').fold(vec![tree.root()], |folders, name| {
        folders
            .into_iter()
            .flat_map(|folder| tree.children(folder))
            .filter(|&child| tree.name(child) == name.as_bytes())
            .collect()
    })
}

/// A scan made while a folder was being replaced can give its name to two nodes.
#[test]
fn every_node_that_has_the_name_of_a_place_is_protected() {
    use PlaceKind::{FreeInside, Locked, OtherProfile, Synced};

    let sim = Sim::new();
    let tree = built(
        &sim.root,
        &[
            ("Users", "other", true),
            (r"Users\me", "OneDrive", true),
            ("", "Windows", true),
            (r"Windows", "Minidump", true),
        ],
    );
    let protected = protect(&tree, &sim.root, &once(sim.pc_value())).unwrap();
    let kinds_of = |node| -> Vec<PlaceKind> {
        let places = protected.places.iter().filter(|place| place.node == node);
        places.map(|place| place.kind).collect()
    };
    for (path, kind) in [
        (r"Users\other", OtherProfile),
        (r"Users\me\OneDrive", Synced),
        ("Windows", Locked),
    ] {
        let found = nodes(&tree, path);
        assert_eq!(found.len(), 2, "{path}");
        for node in found {
            assert_eq!(kinds_of(node), [kind], "{path}");
        }
    }
    // What frees something needs one place to free.
    for path in [r"Windows\Temp", r"Windows\Minidump"] {
        for node in nodes(&tree, path) {
            assert!(!kinds_of(node).contains(&FreeInside), "{path}");
        }
    }
    let left_out = excluded_from_duplicates(&tree, &protected);
    for node in nodes(&tree, r"Users\other") {
        assert!(left_out.contains(&node));
    }
}

#[test]
fn an_entry_without_a_reparse_point_is_not_asked_for_its_tag() {
    let sim = Sim::new();
    // As a file system without reparse points answers.
    let refuses = |_: &std::os::windows::io::OwnedHandle| -> io::Result<
        windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TAG_INFO,
    > { Err(io::ErrorKind::Unsupported.into()) };
    let entry = super::system::opened_asking(&sim.at("Tools"), &refuses).unwrap();
    assert_eq!(entry.name, "Tools");
    assert!(!entry.link);
    junction(&sim.at("Link"), &sim.at("Tools"));
    assert!(super::system::opened_asking(&sim.at("Link"), &refuses).is_err());
}

/// A place on another server can lead back into the scanned share through a link there, so a
/// scan of a share asks every server, at the price of waiting for one that is off.
#[test]
fn a_scan_of_a_share_asks_the_other_servers_too() {
    let root = PathBuf::from(r"\\?\UNC\nas.invalid\share\folder");
    let mut finder = super::Finder {
        local_only: false,
        root,
        found: Vec::new(),
        hidden: Vec::new(),
        missing: Vec::new(),
        applications: Vec::new(),
    };
    // A share that answers, and not with "there is nothing here".
    finder.place(Path::new(r"\\localhost\IPC$\x"), PlaceKind::Synced);
    assert!(!finder.hidden.is_empty(), "the other server was not asked");
}

/// What `map` finds in a tree of these folders, as a scan of a share or of this computer.
fn bins_left_out(folders: &[&str], below: &str, local_only: bool) -> Vec<String> {
    let temp = tempfile::tempdir().unwrap();
    for folder in folders {
        fs::create_dir_all(temp.path().join(folder)).unwrap();
    }
    let root = temp.path().join(below);
    let tree = scan(&root);
    let finder = super::Finder {
        local_only,
        root,
        found: Vec::new(),
        hidden: Vec::new(),
        missing: Vec::new(),
        applications: Vec::new(),
    };
    let protected = super::map(&tree, finder, false).unwrap();
    // To be scanned, chosen and deleted as any other folder.
    assert!(protected.places.is_empty() && protected.applications.is_empty());
    left_out(&tree, &protected)
}

const WITH_BINS: [&str; 7] = [
    r"#recycle\#recycle",
    r"$RECYCLE.BIN\S-1",
    r"team\@Recycle",
    r"team\docs\.recycle",
    r"old\trashbox",
    r"team\recycle",
    r"team\Recycle Bin",
];

#[test]
fn on_a_share_the_search_for_copies_leaves_the_bins_out() {
    assert_eq!(
        bins_left_out(&WITH_BINS, "", false),
        [
            "#recycle",
            "$RECYCLE.BIN",
            r"old\trashbox",
            r"team\@Recycle",
            r"team\docs\.recycle",
        ]
    );
}

#[test]
fn a_scan_inside_a_bin_of_a_share_leaves_all_of_it_out() {
    assert_eq!(
        bins_left_out(&[r"#recycle\a\b"], r"#recycle\a", false),
        [""]
    );
}

/// The folders of this computer with these names are what somebody made. The Bin of a volume is
/// among the places of Windows.
#[test]
fn on_this_computer_a_folder_of_a_network_disk_is_an_ordinary_one() {
    assert!(bins_left_out(&WITH_BINS, "", true).is_empty());
    assert!(bins_left_out(&[r"#recycle\a"], r"#recycle\a", true).is_empty());
}

/// The kinds of a share a scan can be of, without asking any server.
fn left_out_of_the_share(real_root: &str) -> Vec<String> {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("sub")).unwrap();
    let tree = scan(temp.path());
    let finder = super::Finder {
        local_only: false,
        root: PathBuf::from(real_root),
        found: Vec::new(),
        hidden: Vec::new(),
        missing: Vec::new(),
        applications: Vec::new(),
    };
    left_out(&tree, &super::map(&tree, finder, false).unwrap())
}

/// The path of a mapped drive is told by Windows in the same form.
#[test]
fn the_name_of_a_share_counts_as_that_of_a_folder() {
    for root in [
        r"\\?\UNC\nas.invalid\@Recycle",
        r"\\?\UNC\nas.invalid\#recycle\sub",
        r"\\nas.invalid\trashbox\sub",
    ] {
        assert_eq!(left_out_of_the_share(root), [""], "{root}");
    }
    // The name of a server is that of no folder.
    for root in [r"\\?\UNC\trashbox\work", r"\\trashbox\work\sub"] {
        assert!(left_out_of_the_share(root).is_empty(), "{root}");
    }
}

/// The guard asks for the places each time it is made, and needs no walk through the tree for it.
#[test]
fn the_bins_of_a_share_are_looked_for_when_the_search_asks() {
    let temp = tempfile::tempdir().unwrap();
    let finder = super::Finder {
        local_only: false,
        root: temp.path().to_path_buf(),
        found: Vec::new(),
        hidden: Vec::new(),
        missing: Vec::new(),
        applications: Vec::new(),
    };
    let protected = super::map(&scan(temp.path()), finder, false).unwrap();
    fs::create_dir(temp.path().join("#recycle")).unwrap();

    assert_eq!(left_out(&scan(temp.path()), &protected), ["#recycle"]);
}
