//! The archives and the duplicate search on real files in temporary folders, which these tests
//! expect to be on NTFS.

#![cfg(windows)]

#[path = "support/reparse.rs"]
mod reparse;

use std::ffi::OsString;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::num::NonZeroUsize;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use unhoard_archive::{
    ErrorKind, Facts, Options as ArchiveOptions, Platform, Reason, check_unchanged, create,
    estimate, survey,
};
use unhoard_core::record::Flags;
use unhoard_core::scan::{Progress, Scanner};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{
    Kind, Mismatch, Options, Report, Source, Stamp, UnreadCause, VerifyError, find, verify,
};
use unhoard_win::act::{ArchivePlatform, DupeSource, Step, WinPlatform, at, list_as};
use unhoard_win::volume::volume_of;
use unhoard_win::walk::WalkScanner;
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, EncryptFileW, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_GENERIC_READ, GetCompressedFileSizeW, SetFileAttributesW,
};
use windows_sys::Win32::System::SystemServices::{
    IO_REPARSE_TAG_AF_UNIX, IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_DEDUP,
};

use crate::reparse::set_reparse;

/// Longer than the 260 characters of the old limit.
fn deep(root: &Path) -> PathBuf {
    let mut path = root.to_path_buf();
    for _ in 0..6 {
        path.push("a folder with quite a long name to pass the limit");
    }
    assert!(path.as_os_str().len() > 260);
    fs::create_dir_all(&path).unwrap();
    path
}

/// A name with half of a pair of UTF-16 units, which is no Unicode text.
fn not_unicode() -> OsString {
    OsString::from_wide(&[u16::from(b'a'), 0xD800, u16::from(b'z')])
}

fn stream(file: &Path, name: &str) -> PathBuf {
    let mut path = file.as_os_str().to_os_string();
    path.push(":");
    path.push(name);
    PathBuf::from(path)
}

/// Changes the content and puts the date back, as a program may.
fn rewrite_keeping_date(path: &Path, content: &[u8]) {
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.write_all(content).unwrap();
    file.set_times(FileTimes::new().set_modified(modified))
        .unwrap();
}

fn facts(path: &Path) -> unhoard_archive::Facts {
    let metadata = fs::symlink_metadata(path).unwrap();
    ArchivePlatform.facts(path, &metadata).unwrap()
}

/// `folder` to archive inside a temporary one.
fn to_archive() -> (TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("folder");
    fs::create_dir_all(folder.join("inner")).unwrap();
    fs::write(folder.join("notes.txt"), "some text ".repeat(500)).unwrap();
    fs::write(folder.join(r"inner\more.txt"), "more text").unwrap();
    (temp, folder)
}

fn refusals(folder: &Path) -> Vec<(PathBuf, Reason)> {
    let error = survey(folder, &ArchivePlatform, &Progress::default()).unwrap_err();
    let ErrorKind::Refused(refusals) = error.kind else {
        panic!("{error}");
    };
    refusals
        .listed()
        .iter()
        .map(|refusal| (refusal.path.clone(), refusal.reason))
        .collect()
}

#[test]
fn names_and_streams_are_told_of_files_and_folders() {
    let (temp, folder) = to_archive();
    let file = folder.join("notes.txt");
    for path in [&file, &folder] {
        let told = facts(path);
        assert_eq!(
            (
                told.names,
                told.link,
                told.encrypted,
                told.cloud,
                told.extra_streams
            ),
            (1, false, false, false, false),
            "{path:?}"
        );
    }
    fs::write(stream(&file, "Zone.Identifier"), "[ZoneTransfer]").unwrap();
    assert!(!facts(&file).extra_streams);
    fs::write(stream(&file, "hidden"), "data").unwrap();
    assert!(facts(&file).extra_streams);
    fs::write(stream(&folder.join("inner"), "hidden"), "").unwrap();
    assert!(facts(&folder.join("inner")).extra_streams);
    fs::hard_link(&file, temp.path().join("other name")).unwrap();
    assert_eq!(facts(&file).names, 2);

    assert_eq!(
        refusals(&folder),
        [
            (folder.join("inner"), Reason::ExtraStreams),
            (file.clone(), Reason::ExtraStreams),
        ]
    );
    fs::remove_file(stream(&file, "hidden")).unwrap();
    fs::remove_file(stream(&folder.join("inner"), "hidden")).unwrap();
    assert_eq!(refusals(&folder), [(file, Reason::SeveralNames)]);
}

#[test]
fn a_junction_is_a_link() {
    let (temp, folder) = to_archive();
    let link = folder.join("link");
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([&link, &temp.path().to_path_buf()])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    assert!(facts(&link).link);
    assert_eq!(refusals(&folder), [(link, Reason::Link)]);
}

/// Encrypting makes a key for the user where there is none, which only a throwaway machine may.
#[test]
fn an_encrypted_file_is_told_as_such() {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        eprintln!("skipped: encryption is only tried on GitHub's machines");
        return;
    }
    let (_temp, folder) = to_archive();
    let file = folder.join("notes.txt");
    let name: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `name` is null-terminated.
    if unsafe { EncryptFileW(name.as_ptr()) } == 0 {
        eprintln!("skipped: {}", io::Error::last_os_error());
        return;
    }
    assert!(facts(&file).encrypted);
    assert_eq!(refusals(&folder), [(file, Reason::Encrypted)]);
}

/// Opened with the right to delete, as the archive is.
fn to_rename(path: &Path) -> File {
    OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .open(path)
        .unwrap()
}

#[test]
fn a_new_name_is_never_taken_from_another_entry() {
    let temp = tempfile::tempdir().unwrap();
    let folder = deep(temp.path());
    let (from, to) = (folder.join("from"), folder.join(not_unicode()));
    fs::write(&from, "new").unwrap();
    fs::write(&to, "old").unwrap();
    let file = to_rename(&from);
    let taken = ArchivePlatform.rename_new(&file, &from, &to).unwrap_err();
    assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&from).unwrap(), b"new");
    assert_eq!(fs::read(&to).unwrap(), b"old");

    let inner = folder.join("inner");
    fs::create_dir(&inner).unwrap();
    let taken = ArchivePlatform
        .rename_new(&file, &from, &inner)
        .unwrap_err();
    assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);

    let free = folder.join("free");
    ArchivePlatform.rename_new(&file, &from, &free).unwrap();
    assert_eq!(fs::read(free).unwrap(), b"new");
    assert!(!from.exists());
    let relative = ArchivePlatform.rename_new(&file, &from, Path::new("from"));
    assert_eq!(relative.unwrap_err().kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn free_space_is_that_of_the_volume_of_the_folder() {
    let temp = tempfile::tempdir().unwrap();
    let folder = deep(temp.path());
    let free = ArchivePlatform.free_space(&folder).unwrap();
    let volume = volume_of(temp.path()).unwrap();
    // Without quotas on this PC, apart from what others write meanwhile.
    assert!(free.abs_diff(volume.free) < 1 << 30, "{free} {volume:?}");
    assert!(ArchivePlatform.free_space(&folder.join("gone")).is_err());
}

#[test]
fn a_folder_is_archived_and_checked_again_below_long_and_odd_paths() {
    let temp = tempfile::tempdir().unwrap();
    let parent = deep(temp.path()).join(not_unicode());
    let folder = parent.join("folder");
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("notes.txt");
    fs::write(&file, "some text ".repeat(500)).unwrap();
    fs::write(stream(&file, "Zone.Identifier"), "[ZoneTransfer]").unwrap();

    let survey = survey(&folder, &ArchivePlatform, &Progress::default()).unwrap();
    let expected = estimate(&survey, &Progress::default()).unwrap();
    let options = ArchiveOptions {
        keep_free: 0,
        ..ArchiveOptions::default()
    };
    let progress = Progress::default();
    let archive = create(&survey, &expected, &options, &ArchivePlatform, &progress).unwrap();
    assert_eq!(archive.path, parent.join("folder.zip"));
    assert_eq!(archive.files, 1);
    let unchanged = || check_unchanged(&survey, &ArchivePlatform, &Progress::default());
    unchanged().unwrap();

    let changed = |path: &Path| {
        let error = unchanged().unwrap_err();
        assert!(
            matches!(&error.kind, ErrorKind::Changed(found) if found == path),
            "{error}"
        );
    };
    // The same size and date: only the system's own record tells.
    std::thread::sleep(Duration::from_millis(50));
    rewrite_keeping_date(&file, "SOME TEXT ".repeat(500).as_bytes());
    changed(&file);
    fs::write(stream(&file, "hidden"), "data").unwrap();
    changed(&file);

    let again = create(
        &survey,
        &expected,
        &options,
        &ArchivePlatform,
        &Progress::default(),
    );
    assert!(again.is_err());
}

type OnPartial<'a> = Box<dyn Fn(&Path) + Sync + 'a>;

/// Windows, with something done to the unfinished archive on the way.
struct Meddling<'a> {
    partial: PathBuf,
    /// When the folder is looked at again, for each entry.
    checked: OnPartial<'a>,
    /// Right before it gets its name.
    named: OnPartial<'a>,
}

impl Platform for Meddling<'_> {
    fn facts(&self, path: &Path, metadata: &fs::Metadata) -> io::Result<Facts> {
        if self.partial.exists() {
            (self.checked)(&self.partial);
        }
        ArchivePlatform.facts(path, metadata)
    }

    fn free_space(&self, folder: &Path) -> io::Result<u64> {
        ArchivePlatform.free_space(folder)
    }

    fn utc_offset(&self, unix_seconds: i64) -> i32 {
        ArchivePlatform.utc_offset(unix_seconds)
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        (self.named)(&self.partial);
        ArchivePlatform.rename_new(file, from, to)
    }

    fn remove(&self, file: &File, path: &Path) -> io::Result<()> {
        ArchivePlatform.remove(file, path)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        ArchivePlatform.lasting_id(file)
    }
}

/// Puts a file of somebody else where the unfinished archive is, once.
fn exchange(partial: &Path) {
    let aside = partial.with_extension("aside");
    if !aside.exists() {
        fs::rename(partial, aside).unwrap();
        fs::write(partial, "theirs").unwrap();
    }
}

#[test]
fn only_the_archive_itself_is_removed() {
    let (_temp, folder) = to_archive();
    let partial = folder.with_extension("zip.0.unhoard-partial");
    let progress = Progress::default();
    let survey = survey(&folder, &ArchivePlatform, &progress).unwrap();
    let expected = estimate(&survey, &progress).unwrap();
    let platform = Meddling {
        partial: partial.clone(),
        checked: Box::new(|partial| {
            exchange(partial);
            progress.cancel();
        }),
        named: Box::new(|_| {}),
    };
    let options = ArchiveOptions::default();

    let error = create(&survey, &expected, &options, &platform, &progress).unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Cancelled), "{error}");
    assert_eq!(fs::read_to_string(&partial).unwrap(), "theirs");
    assert!(!partial.with_extension("aside").exists());
}

#[test]
fn only_the_archive_itself_gets_its_name() {
    let (_temp, folder) = to_archive();
    let partial = folder.with_extension("zip.0.unhoard-partial");
    let progress = Progress::default();
    let survey = survey(&folder, &ArchivePlatform, &progress).unwrap();
    let expected = estimate(&survey, &progress).unwrap();
    let platform = Meddling {
        partial: partial.clone(),
        checked: Box::new(|_| {}),
        named: Box::new(exchange),
    };
    let options = ArchiveOptions::default();

    let made = create(&survey, &expected, &options, &platform, &progress).unwrap();

    assert_eq!(fs::read_to_string(&partial).unwrap(), "theirs");
    let start = fs::read(&made.path).unwrap();
    assert!(start.starts_with(b"PK"), "{start:?}");
    assert_eq!(start.len() as u64, made.bytes);
}

/// What was scanned and what acts on it.
struct Scanned {
    root: PathBuf,
    tree: Tree,
    platform: WinPlatform,
}

impl Scanned {
    fn new(root: &Path) -> Self {
        let scanner = WalkScanner {
            root: root.to_path_buf(),
            threads: 2,
        };
        let scan = scanner.scan(&Progress::default()).unwrap();
        let platform =
            WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method).unwrap();
        Self {
            root: root.to_path_buf(),
            tree: scan.tree,
            platform,
        }
    }

    fn source(&self) -> DupeSource<'_> {
        DupeSource::new(&self.platform, &self.tree)
    }

    fn node(&self, path: impl AsRef<Path>) -> NodeId {
        path.as_ref().iter().fold(self.tree.root(), |folder, name| {
            self.tree
                .children(folder)
                .find(|&child| self.tree.name(child) == name.as_encoded_bytes())
                .unwrap()
        })
    }

    fn find(&self) -> Report {
        let options = Options {
            min_size: 1,
            readers: NonZeroUsize::new(4).unwrap(),
            ..Options::default()
        };
        let source = self.source();
        find(&self.tree, &source, &options, &[], &Progress::default()).unwrap()
    }

    /// What `verify` says of the copy `doomed` of the only group, keeping the other.
    fn check(&self, report: &Report, doomed: NodeId) -> Result<(), Mismatch> {
        let [group] = &report.groups[..] else {
            panic!("{:?}", report.groups);
        };
        let keep = group
            .members
            .iter()
            .copied()
            .find(|&member| member != doomed);
        let source = self.source();
        let progress = Progress::default();
        let mut checked = verify(
            &self.tree,
            &source,
            group,
            keep.unwrap(),
            &[doomed],
            &progress,
        )
        .unwrap();
        checked.pop().unwrap().outcome
    }
}

const TEXT: &[u8] = b"the same content in two files";

/// Two copies of one file, the second one below a long path under a name that is no Unicode.
fn two_copies() -> (TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = deep(temp.path()).join(not_unicode());
    fs::write(&first, TEXT).unwrap();
    fs::write(&second, TEXT).unwrap();
    let second = second.strip_prefix(temp.path()).unwrap().to_path_buf();
    (temp, PathBuf::from("first"), second)
}

#[test]
fn copies_are_found_and_checked_again() {
    let (temp, first, second) = two_copies();
    let scanned = Scanned::new(temp.path());
    let report = scanned.find();
    assert!(report.unread.is_empty(), "{:?}", report.unread);
    let [group] = &report.groups[..] else {
        panic!("{:?}", report.groups);
    };
    let mut members = group.members.clone();
    members.sort_unstable_by_key(|node| node.0);
    let mut expected = [scanned.node(&first), scanned.node(&second)];
    expected.sort_unstable_by_key(|node| node.0);
    assert_eq!(members, expected);

    let doomed = scanned.node(&second);
    let mark = stream(&temp.path().join(&second), "Zone.Identifier");
    fs::write(mark, "[ZoneTransfer]").unwrap();
    scanned.check(&report, doomed).unwrap();
    fs::write(stream(&temp.path().join(&second), "hidden"), "data").unwrap();
    let outcome = scanned.check(&report, doomed);
    assert!(matches!(outcome, Err(Mismatch::ExtraData)), "{outcome:?}");
}

/// Whatever date the scan found, also one before 1970, is that of the file until it is written to.
#[test]
fn a_file_with_another_date_than_the_scan_found_is_no_copy() {
    let (temp, first, second) = two_copies();
    let date = |path: &Path, date: SystemTime| {
        let file = OpenOptions::new().write(true).open(temp.path().join(path));
        file.unwrap().set_modified(date).unwrap();
    };
    let old = SystemTime::UNIX_EPOCH - Duration::from_millis(1_000_000_500);
    date(&second, old);
    let scanned = Scanned::new(temp.path());
    let report = scanned.find();
    assert_eq!((report.groups.len(), report.unread.len()), (1, 0));

    date(&second, old - Duration::from_secs(1));
    let report = scanned.find();
    assert!(report.groups.is_empty(), "{:?}", report.groups);
    let [unread] = &report.unread[..] else {
        panic!("{:?}", report.unread);
    };
    assert_eq!(unread.node, scanned.node(&second));
    assert!(matches!(unread.cause, UnreadCause::Changed));
    assert_eq!(Scanned::new(temp.path()).find().groups.len(), 1);
    assert!(temp.path().join(first).exists());
}

#[test]
fn a_replaced_file_is_not_the_one_that_was_scanned() {
    let (temp, first, _) = two_copies();
    let scanned = Scanned::new(temp.path());
    let report = scanned.find();
    let node = scanned.node(&first);
    let path = temp.path().join(&first);
    scanned.source().open(node).unwrap();

    fs::rename(&path, temp.path().join("old")).unwrap();
    fs::write(&path, TEXT).unwrap();
    assert!(scanned.source().open(node).is_err());
    assert!(scanned.source().has_extra_data(node).is_err());
    let outcome = scanned.check(&report, node);
    assert!(matches!(outcome, Err(Mismatch::Io(_))), "{outcome:?}");

    fs::remove_file(&path).unwrap();
    let outcome = scanned.check(&report, node);
    assert!(matches!(outcome, Err(Mismatch::Missing)), "{outcome:?}");
}

#[test]
fn a_file_being_read_can_still_be_used_and_the_stamp_tells() {
    let (temp, first, _) = two_copies();
    let scanned = Scanned::new(temp.path());
    let source = scanned.source();
    let path = temp.path().join(&first);
    let mut file = source.open(scanned.node(&first)).unwrap();
    let before = source.stamp(&file).unwrap();
    assert_eq!(before.size, TEXT.len() as u64);
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let since = modified.duration_since(SystemTime::UNIX_EPOCH).unwrap();
    // Windows counts in steps of 100 ns from 1601.
    let windows = (since + Duration::from_secs(11_644_473_600)).as_nanos() / 100;
    assert_eq!(before.modified as u128, windows);
    let mut content = Vec::new();
    file.read_to_end(&mut content).unwrap();
    assert_eq!(content, TEXT);

    std::thread::sleep(Duration::from_millis(50));
    rewrite_keeping_date(&path, &TEXT.to_ascii_uppercase());
    let after = source.stamp(&file).unwrap();
    assert_eq!((after.size, after.modified), (before.size, before.modified));
    assert_ne!(after.changed, before.changed);
    fs::rename(&path, temp.path().join("renamed")).unwrap();
    fs::remove_file(temp.path().join("renamed")).unwrap();
}

#[test]
fn identical_folders_are_compared_by_their_names_on_the_disk() {
    let temp = tempfile::tempdir().unwrap();
    for folder in ["one", "two"] {
        let inner = temp.path().join(folder).join("inner");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join(not_unicode()), TEXT).unwrap();
        fs::write(temp.path().join(folder).join("other"), "other").unwrap();
    }
    let scanned = Scanned::new(temp.path());
    let report = scanned.find();
    let doomed = scanned.node("two");
    assert_eq!(report.groups[0].kind, Kind::Folders);
    assert_eq!(report.groups.len(), 1, "{:?}", report.groups);
    let mut names = scanned.source().list(doomed).unwrap();
    names.sort();
    assert_eq!(names, [b"inner".to_vec(), b"other".to_vec()]);
    scanned.check(&report, doomed).unwrap();

    let inner = temp.path().join(r"two\inner");
    fs::write(stream(&inner, "hidden"), "data").unwrap();
    let outcome = scanned.check(&report, doomed);
    assert!(matches!(outcome, Err(Mismatch::ExtraData)), "{outcome:?}");
    fs::remove_file(stream(&inner, "hidden")).unwrap();

    fs::write(inner.join("new"), "new").unwrap();
    let outcome = scanned.check(&report, doomed);
    assert!(matches!(outcome, Err(Mismatch::Listing)), "{outcome:?}");

    fs::rename(temp.path().join("two"), temp.path().join("old")).unwrap();
    fs::create_dir(temp.path().join("two")).unwrap();
    // A folder scan numbers folders itself, so only the path tells them.
    assert!(scanned.source().list(doomed).unwrap().is_empty());
    assert!(scanned.source().list(scanned.node("one")).is_ok());
    assert!(scanned.source().list(scanned.node(r"one\other")).is_err());
}

#[test]
fn what_is_in_the_cloud_or_behind_a_link_is_not_read() {
    let (temp, first, _) = two_copies();
    let scanned = Scanned::new(temp.path());
    let node = scanned.node(&first);
    {
        let _cloud = list_as("first", FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS);
        let refused = scanned.source().open(node).unwrap_err();
        assert!(refused.to_string().contains("cloud"), "{refused}");
        assert!(scanned.source().has_extra_data(node).is_err());
    }
    scanned.source().open(node).unwrap();

    fs::create_dir(temp.path().join("folder")).unwrap();
    fs::write(temp.path().join(r"folder\inner"), TEXT).unwrap();
    let scanned = Scanned::new(temp.path());
    let inner = scanned.node(r"folder\inner");
    fs::rename(temp.path().join("folder"), temp.path().join("moved")).unwrap();
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([scanned.root.join("folder"), scanned.root.join("moved")])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    assert!(scanned.source().open(inner).is_err());
}

/// A downloaded file keeps the reparse point of the cloud it is synced with.
#[test]
fn a_cloud_file_that_is_wholly_here_is_read() {
    let temp = tempfile::tempdir().unwrap();
    for name in ["here", "offline", "sparse"] {
        let path = temp.path().join(name);
        fs::write(&path, TEXT).unwrap();
        // Before the reparse point, which would be followed.
        if name == "sparse" {
            set_sparse(&path);
        }
        set_reparse(&path, IO_REPARSE_TAG_CLOUD);
    }
    set_attributes(&temp.path().join("offline"), FILE_ATTRIBUTE_OFFLINE);
    let scanned = Scanned::new(temp.path());
    let cloud = |name| {
        scanned
            .tree
            .flags(scanned.node(name))
            .contains(Flags::CLOUD)
    };
    assert!(!cloud("here"));
    assert!(cloud("offline"));
    // Nothing asks for a recall where the filter of the cloud does not run, as here.
    assert!(cloud("sparse"));
    for (name, away) in [("here", false), ("offline", true), ("sparse", true)] {
        assert_eq!(facts(&temp.path().join(name)).cloud, away, "{name}");
    }
    assert_eq!(read_through(&scanned, "here"), TEXT);
    let source = scanned.source();
    let file = source.open(scanned.node("here")).unwrap();
    source.stamp(&file).unwrap();
    for name in ["offline", "sparse"] {
        assert!(source.open(scanned.node(name)).is_err(), "{name}");
    }
    // It can go away between two readings.
    set_attributes(&temp.path().join("here"), FILE_ATTRIBUTE_OFFLINE);
    assert!(source.stamp(&file).is_err());
}

#[test]
fn a_file_that_goes_offline_is_not_read_any_further() {
    let temp = tempfile::tempdir().unwrap();
    for name in ["plain", "sparse"] {
        let path = temp.path().join(name);
        fs::write(&path, TEXT).unwrap();
        if name == "sparse" {
            set_sparse(&path);
        }
    }
    let scanned = Scanned::new(temp.path());
    let source = scanned.source();
    for name in ["plain", "sparse"] {
        let path = temp.path().join(name);
        let file = source.open(scanned.node(name)).unwrap();
        source.stamp(&file).unwrap();
        // Sparse as it was, which is told apart from away.
        set_attributes(&path, FILE_ATTRIBUTE_OFFLINE);
        assert!(source.stamp(&file).is_err(), "{name}");
        assert!(source.open(scanned.node(name)).is_err(), "{name}");
        assert!(facts(&path).cloud, "{name}");
    }
}

fn set_attributes(path: &Path, attributes: u32) {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `name` is null-terminated.
    let set = unsafe { SetFileAttributesW(name.as_ptr(), attributes) };
    assert_ne!(set, 0, "{}", io::Error::last_os_error());
}

fn set_sparse(path: &Path) {
    let done = Command::new("fsutil")
        .args(["sparse", "setflag"])
        .arg(path)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}
/// The bytes a file takes on the disk.
fn on_disk(path: &Path) -> u64 {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut high = 0;
    // SAFETY: `name` is null-terminated and `high` is writable.
    let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &mut high) };
    u64::from(high) << 32 | u64::from(low)
}

fn read_through(scanned: &Scanned, name: &str) -> Vec<u8> {
    let mut content = Vec::new();
    let mut file = scanned.source().open(scanned.node(name)).unwrap();
    file.read_to_end(&mut content).unwrap();
    content
}

#[test]
fn files_compressed_for_programs_are_read_with_their_content() {
    let (_temp, folder) = to_archive();
    let contents = [
        ("kept", b"abcdefgh".repeat(12_800)),
        ("doomed", b"ijklmnop".repeat(12_800)),
        ("zeros", vec![0; 102_400]),
    ];
    for (name, content) in &contents {
        fs::write(folder.join(name), content).unwrap();
    }
    for name in ["kept", "doomed"] {
        let made = Command::new("compact")
            .args(["/c", "/exe:xpress4k"])
            .arg(folder.join(name))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(on_disk(&folder.join(name)) < 102_400, "not compressed");
    }

    let scanned = Scanned::new(&folder);
    for (name, content) in &contents {
        assert!(read_through(&scanned, name) == *content, "{name}");
        let told = facts(&folder.join(name));
        assert_eq!((told.link, told.extra_streams), (false, false), "{name}");
    }
    assert!(scanned.find().groups.is_empty());
    survey(&folder, &ArchivePlatform, &Progress::default()).unwrap();
}

/// Their filter is not on this PC, or there is none: what their stream holds need not be their
/// content.
#[test]
fn a_reparse_point_that_is_no_link_is_never_read() {
    let tags = [
        ("others", 0x42),
        ("deduplicated", IO_REPARSE_TAG_DEDUP),
        ("special", IO_REPARSE_TAG_AF_UNIX),
    ];
    let temp = tempfile::tempdir().unwrap();
    for (name, tag) in tags {
        fs::write(temp.path().join(name), TEXT).unwrap();
        set_reparse(&temp.path().join(name), tag);
    }
    fs::write(temp.path().join("plain"), TEXT).unwrap();
    let scanned = Scanned::new(temp.path());
    for (name, _) in tags {
        let opened = scanned.source().open(scanned.node(name));
        assert!(opened.is_err(), "{name}");
    }
    let report = scanned.find();
    assert!(report.groups.is_empty(), "{:?}", report.groups);
    assert_eq!(report.unread.len(), tags.len(), "{:?}", report.unread);
}

/// The source of the duplicate search, with a file that gets a reparse tag right after it has
/// been opened for the first time.
struct TaggedOnceOpen<'a> {
    inner: DupeSource<'a>,
    node: NodeId,
    path: Mutex<Option<PathBuf>>,
}

impl<'a> Source for TaggedOnceOpen<'a> {
    type File = <DupeSource<'a> as Source>::File;

    fn open(&self, node: NodeId) -> io::Result<Self::File> {
        let file = self.inner.open(node)?;
        if node == self.node
            && let Some(path) = self.path.lock().unwrap().take()
        {
            set_reparse(&path, 0x42);
        }
        Ok(file)
    }

    fn stamp(&self, file: &Self::File) -> io::Result<Stamp> {
        self.inner.stamp(file)
    }

    fn modified(&self, stamp: &Stamp) -> i64 {
        self.inner.modified(stamp)
    }

    fn lasting_id(&self, file_id: u64) -> bool {
        self.inner.lasting_id(file_id)
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        self.inner.list(node)
    }

    fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
        self.inner.has_extra_data(node)
    }
}

#[test]
fn a_tag_that_comes_once_a_copy_is_open_keeps_it_from_being_removed() {
    for tagged_is_kept in [false, true] {
        let (temp, first, second) = two_copies();
        let scanned = Scanned::new(temp.path());
        let report = scanned.find();
        let [group] = &report.groups[..] else {
            panic!("{:?}", report.groups);
        };
        let (keep, doomed) = (scanned.node(&first), scanned.node(&second));
        let (node, path) = if tagged_is_kept {
            (keep, &first)
        } else {
            (doomed, &second)
        };
        let source = TaggedOnceOpen {
            inner: scanned.source(),
            node,
            path: Mutex::new(Some(temp.path().join(path))),
        };
        let progress = Progress::default();
        let checked = verify(&scanned.tree, &source, group, keep, &[doomed], &progress);
        let mismatch = if tagged_is_kept {
            match checked {
                Err(VerifyError::Keep(mismatch)) => mismatch,
                other => panic!("{other:?}"),
            }
        } else {
            checked.unwrap().pop().unwrap().outcome.unwrap_err()
        };
        // Told by the handle that was open, before anything more was read through it.
        assert!(
            matches!(&mismatch, Mismatch::Io(error) if error.to_string().contains("changed")),
            "{mismatch:?}"
        );
    }
}

#[test]
fn a_file_compressed_once_it_is_open_is_no_longer_read_through_that_handle() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("program");
    fs::write(&path, b"abcdefgh".repeat(12_800)).unwrap();
    let scanned = Scanned::new(temp.path());
    let source = scanned.source();
    let reading = source.open(scanned.node("program")).unwrap();
    source.stamp(&reading).unwrap();
    let made = Command::new("compact")
        .args(["/c", "/exe:xpress4k"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    assert!(on_disk(&path) < 102_400, "not compressed");
    let refused = source.stamp(&reading).unwrap_err();
    assert!(refused.to_string().contains("changed"), "{refused}");
}

#[test]
fn a_tag_that_comes_before_the_file_is_opened_to_be_read_is_seen() {
    let (temp, first, _) = two_copies();
    let scanned = Scanned::new(temp.path());
    let node = scanned.node(&first);
    let path = temp.path().join(&first);
    at(Step::ReadingChosen, move || set_reparse(&path, 0x42));
    let refused = scanned.source().open(node).unwrap_err();
    assert!(refused.to_string().contains("changed"), "{refused}");
}

/// Through the share that Windows makes of a drive for its administrators.
#[test]
fn nothing_on_a_network_volume_is_to_be_zipped() {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        eprintln!("skipped: asks a share of this PC, only on GitHub's machines");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file");
    fs::write(&file, TEXT).unwrap();
    facts(&file);
    let spelled = file.to_str().unwrap();
    let (drive, rest) = spelled.split_once(r":\").unwrap();
    let shared = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
    let metadata = fs::symlink_metadata(&shared).unwrap();
    let told = ArchivePlatform.facts(&shared, &metadata);
    assert_eq!(told.unwrap_err().kind(), io::ErrorKind::Unsupported);
}

#[test]
fn a_file_open_for_writing_is_in_use_and_its_writer_is_not_hindered() {
    let (temp, first, _) = two_copies();
    let scanned = Scanned::new(temp.path());
    let node = scanned.node(&first);
    let path = temp.path().join(&first);
    let source = scanned.source();
    let reading = source.open(node).unwrap();

    // While it is being read.
    let writer = OpenOptions::new().write(true).open(&path).unwrap();
    let busy = |error: io::Error| assert_eq!(error.kind(), io::ErrorKind::ResourceBusy, "{error}");
    busy(source.stamp(&reading).unwrap_err());
    busy(source.open(node).unwrap_err());
    let metadata = fs::symlink_metadata(&path).unwrap();
    busy(ArchivePlatform.facts(&path, &metadata).unwrap_err());
    let report = scanned.find();
    assert!(report.groups.is_empty(), "{:?}", report.groups);
    assert_eq!(report.unread.len(), 1, "{:?}", report.unread);
    let error = survey(temp.path(), &ArchivePlatform, &Progress::default()).unwrap_err();
    assert!(
        matches!(&error.kind, ErrorKind::InUse(found) if *found == path),
        "{error}"
    );

    drop(writer);
    source.stamp(&reading).unwrap();
    facts(&path);
}

#[test]
fn a_new_name_is_not_taken_from_a_link() {
    let temp = tempfile::tempdir().unwrap();
    let (from, link) = (temp.path().join("from"), temp.path().join("link"));
    fs::write(&from, "new").unwrap();
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([&link, &temp.path().join("nowhere")])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let taken = ArchivePlatform
        .rename_new(&to_rename(&from), &from, &link)
        .unwrap_err();
    assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(fs::read(&from).unwrap(), b"new");
}
