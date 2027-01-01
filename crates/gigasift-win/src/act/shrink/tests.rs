//! On NTFS, where the temporary folder is: what other file systems answer is for the virtual
//! disks.

use std::fs;
use std::os::windows::fs::MetadataExt;
use std::process::Command;
use std::time::{Duration, SystemTime};

use gigasift_actions::{Action, Ending, Left, LeftFiles, Way, read_journal};
use gigasift_core::scan::{ScanOutcome, Scanner};
use gigasift_core::tree::Tree;
use tempfile::TempDir;

use super::super::item::ask;
use super::*;
use crate::walk::WalkScanner;

const SIZE: usize = 300_000;

fn text(size: usize) -> Vec<u8> {
    let words = (0u32..).flat_map(|n| format!("line {} of many\n", n * 7919 % 1000).into_bytes());
    words.take(size).collect()
}

fn noise(size: usize) -> Vec<u8> {
    let next = |seed: &mut u64| {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        Some((*seed >> 56) as u8)
    };
    std::iter::repeat(())
        .scan(1, |seed, ()| next(seed))
        .take(size)
        .collect()
}

/// A folder with what `make` puts in `all`, scanned.
struct Disk {
    folder: TempDir,
    scan: ScanOutcome,
    platform: WinPlatform,
}

impl Disk {
    fn new(make: impl FnOnce(&Path)) -> Self {
        let folder = TempDir::new().unwrap();
        fs::create_dir(folder.path().join("all")).unwrap();
        make(&folder.path().join("all"));
        let (scan, platform) = look(folder.path());
        assert!(platform.compresses_in_place(), "the test needs NTFS");
        Self {
            folder,
            scan,
            platform,
        }
    }

    fn again(&mut self) {
        (self.scan, self.platform) = look(self.folder.path());
    }

    fn all(&self) -> PathBuf {
        self.folder.path().join("all")
    }

    fn plan(&self, way: Way) -> InPlacePlan<'_> {
        let tree = &self.scan.tree;
        InPlacePlan::new(tree, &[], way, &[find(tree, "all")]).unwrap()
    }

    /// With a log of its own, beside what is acted on.
    fn run(&self, way: Way) -> gigasift_actions::Resized {
        let logs = TempDir::new().unwrap();
        let log = logs.path().join("journal");
        let plan = self.plan(way);
        let outcome = in_place(&self.platform, &plan, &log, &Progress::default()).unwrap();
        assert!(outcome.stopped.is_none(), "{:?}", outcome.stopped);
        let done = outcome.results[0].clone();
        let history = read_journal(&log.join("operations.log")).unwrap();
        let [entry] = &history.operations[..] else {
            panic!("one line for the folder");
        };
        let action = match way {
            Way::Compress => Action::Compress,
            Way::Decompress => Action::Decompress,
        };
        assert_eq!(entry.action, action);
        let Some(Ending::Resized { before, after }) = entry.ending else {
            panic!("{:?}", entry.ending);
        };
        assert_eq!((before, after), (done.before, done.after));
        done
    }
}

fn look(root: &Path) -> (ScanOutcome, WinPlatform) {
    let scanner = WalkScanner {
        root: root.to_path_buf(),
        threads: 1,
    };
    let scan = scanner.scan(&Progress::default()).unwrap();
    let platform = WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method);
    (scan, platform.unwrap())
}

fn find(tree: &Tree, name: &str) -> NodeId {
    let mut nodes = (0..tree.id_limit() as u32).map(NodeId);
    nodes
        .find(|&node| tree.contains(node) && tree.name(node) == name.as_bytes())
        .expect("nothing of this name")
}

fn is_compressed(path: &Path) -> bool {
    compressed_in_place(&File::open(path).unwrap())
}

fn on_disk(path: &Path) -> i64 {
    standard_info(&File::open(path).unwrap())
        .unwrap()
        .AllocationSize
}

#[test]
fn a_file_stays_what_it_was_both_ways() {
    let mut disk = Disk::new(|all| {
        let file = all.join("file.dll");
        fs::write(&file, text(SIZE)).unwrap();
        fs::write(all.join("file.dll:mark"), "kept").unwrap();
        let past = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        let file = File::options().write(true).open(&file).unwrap();
        file.set_modified(past).unwrap();
        let mut rights = file.metadata().unwrap().permissions();
        rights.set_readonly(true);
        file.set_permissions(rights).unwrap();
    });
    let file = disk.all().join("file.dll");
    let look = || {
        let about = fs::metadata(&file).unwrap();
        let id = ask(&File::open(&file).unwrap()).unwrap().identity;
        (
            fs::read(&file).unwrap(),
            about.last_write_time(),
            about.creation_time(),
            about.file_attributes(),
            about.len(),
            id,
            fs::read(disk.folder.path().join(r"all\file.dll:mark")).unwrap(),
        )
    };
    let before = look();
    let done = disk.run(Way::Compress);
    assert_eq!((done.files, done.before > 2 * done.after), (1, true));
    assert!(is_compressed(&file) && look() == before);
    assert_eq!(on_disk(&file) as u64, done.after);

    disk.again();
    let tree = &disk.scan.tree;
    assert_eq!(tree.own(find(tree, "file.dll")).allocated, done.after);
    let file = disk.all().join("file.dll");
    let back = disk.run(Way::Decompress);
    assert_eq!((back.before, back.after), (done.after, done.before));
    assert_eq!(on_disk(&file) as u64, done.before);
    assert!(!is_compressed(&file));
    assert_eq!(fs::read(&file).unwrap(), before.0);
    let mut rights = fs::metadata(&file).unwrap().permissions();
    #[expect(clippy::permissions_set_readonly_false, reason = "to delete it")]
    rights.set_readonly(false);
    fs::set_permissions(&file, rights).unwrap();
}

#[test]
fn a_file_open_for_writing_is_skipped() {
    let disk = Disk::new(|all| {
        for name in ["written", "read", "free"] {
            fs::write(all.join(name), text(SIZE)).unwrap();
        }
    });
    let all = disk.all();
    let writer = File::options().write(true).open(all.join("written"));
    let reader = File::open(all.join("read")).unwrap();
    let done = disk.run(Way::Compress);
    drop((writer, reader));
    assert_eq!(done.files, 2);
    assert_eq!(done.left, LeftFiles::from([(Left::InUse, 1)]));
    assert!(!is_compressed(&all.join("written")));
    assert!(is_compressed(&all.join("read")));
}

#[test]
fn a_file_that_does_not_shrink_stays_as_it_was() {
    let disk = Disk::new(|all| fs::write(all.join("photo"), noise(SIZE)).unwrap());
    let done = disk.run(Way::Compress);
    assert_eq!(done.left, LeftFiles::from([(Left::NotSmaller, 1)]));
    assert_eq!(done.before, done.after);
    assert!(!is_compressed(&disk.all().join("photo")));
}

#[test]
fn without_the_right_to_write_it_stays() {
    let disk = Disk::new(|all| fs::write(all.join("file"), text(SIZE)).unwrap());
    let file = disk.all().join("file");
    let rights = |what: &[&str]| {
        let done = Command::new("icacls").arg(&file).args(what).output();
        assert!(done.unwrap().status.success());
    };
    // Everyone, by number: the name depends on the language.
    rights(&["/deny", "*S-1-1-0:(WD,AD,WEA,WA)"]);
    let done = disk.run(Way::Compress);
    rights(&["/remove:d", "*S-1-1-0"]);
    assert_eq!(done.left, LeftFiles::from([(Left::Denied, 1)]));
    assert!(!is_compressed(&file));
}

#[test]
fn what_ntfs_compressed_itself_stays_so() {
    let disk = Disk::new(|all| {
        let file = all.join("old");
        fs::write(&file, text(SIZE)).unwrap();
        let done = Command::new("compact").arg("/c").arg(&file).output();
        assert!(done.unwrap().status.success());
    });
    for way in [Way::Compress, Way::Decompress] {
        let done = disk.run(way);
        assert_eq!(done.left, LeftFiles::from([(Left::Already, 1)]));
    }
    let about = fs::metadata(disk.all().join("old")).unwrap();
    assert!(about.file_attributes() & FILE_ATTRIBUTE_COMPRESSED != 0);
}

#[test]
fn a_long_path_and_two_names_are_no_obstacle() {
    let disk = Disk::new(|all| {
        let mut folder = crate::walk::verbatim(all);
        for _ in 0..8 {
            folder.push(r"\");
            folder.push("n".repeat(50));
            fs::create_dir(&folder).unwrap();
        }
        fs::write(Path::new(&folder).join("deep"), text(SIZE)).unwrap();
        fs::hard_link(Path::new(&folder).join("deep"), all.join("also")).unwrap();
    });
    let done = disk.run(Way::Compress);
    assert_eq!((done.files, done.left), (1, LeftFiles::new()));
    assert!(is_compressed(&disk.all().join("also")));
}

#[test]
fn a_write_brings_a_file_back_and_nothing_else() {
    let mut disk = Disk::new(|all| {
        fs::write(all.join("one"), text(SIZE)).unwrap();
        fs::write(all.join("two"), text(SIZE)).unwrap();
    });
    disk.run(Way::Compress);
    let one = disk.all().join("one");
    drop(File::options().append(true).open(&one).unwrap());
    assert!(!is_compressed(&one));
    disk.again();
    let done = disk.run(Way::Compress);
    assert_eq!((done.files, done.left[&Left::Already]), (1, 1));
}

#[test]
fn the_estimate_is_close_to_the_truth_and_not_too_good() {
    let disk = Disk::new(|all| {
        // What programs are made of, without any program of this PC.
        let own = fs::read(std::env::current_exe().unwrap()).unwrap();
        fs::write(all.join("own.exe"), &own[..own.len().min(20 << 20)]).unwrap();
        fs::write(all.join("text"), text(3 << 20)).unwrap();
        fs::write(all.join("photo"), noise(5 << 20)).unwrap();
    });
    let plan = disk.plan(Way::Compress);
    let item = &plan.items()[0];
    let guess = estimate_item(&plan, item, &Progress::default()).unwrap();
    let truth = disk.run(Way::Compress).after;
    let share = |bytes: u64| bytes as f64 / item.logical as f64;
    let error = share(guess) - share(truth);
    assert!((-0.05..0.10).contains(&error), "{error}");
}

#[test]
fn another_scan_is_refused() {
    let disk = Disk::new(|all| fs::write(all.join("file"), text(SIZE)).unwrap());
    let (_, other) = look(disk.folder.path());
    let plan = disk.plan(Way::Compress);
    let error = operate_in_place(&other, &plan, &Progress::default()).unwrap_err();
    assert!(matches!(NotBegun::of(&error), Some(NotBegun::OtherScan)));
    assert!(other.lasting_id(1));
    assert!(!is_compressed(&disk.all().join("file")));
}
