//! Both ways of scanning on real volumes: virtual disks that CI creates and throws away.
//!
//! `.github/scripts/virtual-disk.ps1` makes the disk and names its drive in
//! `UNHOARD_TEST_DRIVE`. Everything written here goes to that drive.

#![cfg(windows)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::mem;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use unhoard_core::record::Flags;
use unhoard_core::scan::{Method, Progress, ScanError, ScanOutcome, Scanner};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_win::ntfs::layout::{load_layout, plan_reads};
use unhoard_win::ntfs::reader::open_volume;
use unhoard_win::ntfs::record::{AttributeList, parse_record};
use unhoard_win::scanner::{NtfsScanner, Target, choose_scanner, method_for};
use unhoard_win::volume::{Volume, volume_of};
use unhoard_win::walk::{WalkScanner, default_threads};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, SID_AND_ATTRIBUTES,
    TOKEN_ALL_ACCESS, WinBuiltinAdministratorsSid,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken,
    PROCESS_INFORMATION, STARTUPINFOW, WaitForSingleObject,
};

/// The label the script gives the disk it creates. No other drive is written to.
const LABEL: &str = "UNHOARDTEST";
const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
/// NTFS keeps its own files in the records below this one.
const FIRST_USER_RECORD: u64 = 16;
const SYSTEM_FOLDER: &str = "System Volume Information";
const STREAMS: usize = 60;
const STREAM_LEN: u64 = 5_000;
const NAMES_OF_ONE_FILE: usize = 300;

/// A path below the root, one name per component.
type Key = Vec<Vec<u8>>;

/// The test drive, refused unless it is the disk the script made.
fn drive() -> (PathBuf, Volume) {
    let drive = env::var("UNHOARD_TEST_DRIVE").expect(
        "UNHOARD_TEST_DRIVE is not set: these tests run only on the virtual disks of CI \
         (.github/scripts/virtual-disk.ps1)",
    );
    let bytes = drive.as_bytes();
    assert!(
        bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':',
        "UNHOARD_TEST_DRIVE must be a drive such as T:, not {drive}"
    );
    let system = env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    assert!(
        !drive.eq_ignore_ascii_case(&system),
        "the system drive is never written to"
    );
    let root = PathBuf::from(format!("{}\\", drive.to_ascii_uppercase()));
    let volume = volume_of(&root).unwrap();
    assert_eq!(volume.label, LABEL, "{drive} is not a test disk");
    (root, volume)
}

fn write(path: &Path, size: usize) {
    let bytes: Vec<u8> = (0..size).map(|at| (at / 512 % 7) as u8 + b'a').collect();
    fs::write(path, bytes).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
}

fn run(program: &str, args: &[&str], path: &Path) {
    let output = Command::new(program).args(args).arg(path).output().unwrap();
    assert!(
        output.status.success(),
        "{program} {args:?} {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stdout)
    );
}

fn mklink(kind: &[&str], link: &Path, target: &Path) {
    let output = Command::new("cmd")
        .args(["/c", "mklink"])
        .args(kind)
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mklink {kind:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Writes what Windows still holds in memory to the disk, which the index scan reads directly.
fn flush(root: &Path) {
    let device = format!(r"\\.\{}", &root.to_str().unwrap()[..2]);
    let volume = OpenOptions::new()
        .read(true)
        .write(true)
        .open(device)
        .unwrap();
    volume.sync_all().unwrap();
}

/// What NTFS says about itself.
fn ntfs_data(root: &Path) -> NTFS_VOLUME_DATA_BUFFER {
    let device = format!(r"\\.\{}", &root.to_str().unwrap()[..2]);
    let volume = File::open(device).unwrap();
    let mut data = NTFS_VOLUME_DATA_BUFFER::default();
    let mut written = 0;
    // SAFETY: the handle is open and `data` is writable for the size passed.
    let read = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            FSCTL_GET_NTFS_VOLUME_DATA,
            ptr::null(),
            0,
            (&raw mut data).cast(),
            mem::size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
            &mut written,
            ptr::null_mut(),
        )
    };
    assert_ne!(read, 0, "{}", io::Error::last_os_error());
    data
}

/// The clusters taken by the list of the records of a file, when it does not fit in its record.
/// Zero for a file that has no such list outside. `file_id` is that of the index.
fn attribute_list_clusters(root: &Path, file_id: u64) -> u64 {
    let (source, geometry) = open_volume(root.to_str().unwrap()).unwrap();
    let layout = load_layout(&source, &geometry).unwrap();
    let number = file_id & RECORD_NUMBER_MASK;
    let mut bytes = layout.read_record(&source, &geometry, number).unwrap();
    let record = parse_record(&mut bytes, number).unwrap().unwrap();
    match record.attribute_list {
        Some(AttributeList::NonResident { runs, .. }) => runs.iter().map(|run| run.clusters).sum(),
        _ => 0,
    }
}

/// Every entry below the root, leaving out what `skip` names together with all it holds.
fn entries(tree: &Tree, skip: impl Fn(NodeId) -> bool) -> BTreeMap<Key, NodeId> {
    let mut found = BTreeMap::new();
    let mut pending: Vec<(NodeId, Key)> = vec![(tree.root(), Vec::new())];
    while let Some((folder, path)) = pending.pop() {
        for child in tree.children(folder) {
            if skip(child) {
                continue;
            }
            let mut key = path.clone();
            key.push(tree.name(child).to_vec());
            pending.push((child, key.clone()));
            assert!(
                found.insert(key.clone(), child).is_none(),
                "listed twice: {}",
                shown(&key)
            );
        }
    }
    found
}

fn shown(key: &Key) -> String {
    let names: Vec<_> = key
        .iter()
        .map(|name| String::from_utf8_lossy(name))
        .collect();
    names.join("\\")
}

fn key(root: &Path, path: &Path) -> Key {
    path.strip_prefix(root)
        .unwrap()
        .iter()
        .map(|name| name.as_encoded_bytes().to_vec())
        .collect()
}

fn walk(root: &Path, volume: &Volume) -> ScanOutcome {
    WalkScanner {
        root: root.to_path_buf(),
        threads: default_threads(volume),
    }
    .scan(&Progress::default())
    .unwrap()
}

/// What the test put on the disk that the comparison has to know about.
struct Made {
    /// The sizes of the alternate streams of each file that has some.
    streams: HashMap<Key, Vec<u64>>,
    /// Files with so many names or streams that they need more than one record.
    extended: Vec<Key>,
    sparse: Key,
    compressed: Option<Key>,
    for_programs: Key,
    many_names: Key,
    deep: Key,
    surrogate: Key,
    deleted: Key,
}

fn populate(root: &Path, cluster: u64) -> Made {
    let base = root.join("set");
    fs::create_dir(&base).unwrap();

    // 5,000 files, some with a second or third name in another folder.
    let names = base.join("more names");
    fs::create_dir(&names).unwrap();
    for folder in 0..50 {
        let path = base.join(format!("folder {folder}"));
        fs::create_dir(&path).unwrap();
        for file in 0..100 {
            let number = folder * 100 + file;
            let size = match file % 5 {
                0 => 0,
                1 => 100,
                2 => 700,
                3 => 4_096,
                _ => 1_000 + number * 7,
            };
            let original = path.join(format!("file {number}"));
            write(&original, size);
            if number % 40 == 3 {
                fs::hard_link(&original, names.join(format!("second {number}"))).unwrap();
            }
            if number % 200 == 3 {
                fs::hard_link(&original, base.join(format!("third {number}"))).unwrap();
            }
        }
    }

    let special = base.join("special");
    fs::create_dir(&special).unwrap();
    write(&special.join("empty"), 0);
    write(&special.join("in its record"), 200);

    let sparse = special.join("sparse");
    File::create(&sparse).unwrap();
    run("fsutil", &["sparse", "setflag"], &sparse);
    let mut file = OpenOptions::new().write(true).open(&sparse).unwrap();
    file.seek(SeekFrom::Start(8 << 20)).unwrap();
    file.write_all(&[1; 70_000]).unwrap();
    drop(file);

    // NTFS compresses only with clusters of 4 KiB or less.
    let compressed = (cluster <= 4096).then(|| {
        let path = special.join("compressed");
        write(&path, 1 << 20);
        run("compact", &["/c"], &path);
        key(root, &path)
    });

    let for_programs = special.join("compressed for programs.exe");
    write(&for_programs, 1 << 20);
    run("compact", &["/c", "/exe:lzx"], &for_programs);

    // Enough streams that the file needs extension records.
    let streams = special.join("streams");
    write(&streams, 10_000);
    for number in 0..STREAMS {
        let mut name = streams.clone().into_os_string();
        name.push(format!(
            ":a stream with a rather long name, number {number}"
        ));
        write(Path::new(&name), STREAM_LEN as usize);
    }
    let small_streams = special.join("one stream");
    write(&small_streams, 10_000);
    let mut name = small_streams.clone().into_os_string();
    name.push(":other");
    write(Path::new(&name), STREAM_LEN as usize);

    let many_names = base.join("many names");
    fs::create_dir(&many_names).unwrap();
    let first = many_names.join("name 0");
    write(&first, 12_345);
    for number in 1..NAMES_OF_ONE_FILE {
        fs::hard_link(&first, many_names.join(format!("name {number}"))).unwrap();
    }

    let mut deep = base.join("deep");
    for level in 0..8 {
        // Windows drops a space at the end of a name.
        deep.push(format!("{level}{}", " long name".repeat(5)));
    }
    fs::create_dir_all(&deep).unwrap();
    let deep = deep.join("at the bottom");
    write(&deep, 5_000);
    assert!(deep.as_os_str().len() > 260);

    let surrogate = special.join(OsString::from_wide(&[0x61, 0xD800, 0x62]));
    write(&surrogate, 3_000);

    mklink(&["/J"], &special.join("junction"), &base.join("folder 0"));
    mklink(&[], &special.join("file link"), &special.join("sparse"));
    mklink(
        &["/D"],
        &special.join("folder link"),
        &base.join("folder 1"),
    );

    let deleted = base.join("deleted");
    fs::create_dir(&deleted).unwrap();
    for number in 0..3_000 {
        write(&deleted.join(format!("gone {number}")), 2_000);
    }
    fs::remove_dir_all(&deleted).unwrap();

    Made {
        streams: HashMap::from([
            (key(root, &streams), vec![STREAM_LEN; STREAMS]),
            (key(root, &small_streams), vec![STREAM_LEN]),
        ]),
        sparse: key(root, &sparse),
        compressed,
        for_programs: key(root, &for_programs),
        extended: vec![key(root, &streams), key(root, &first)],
        many_names: key(root, &first),
        deep: key(root, &deep),
        surrogate: key(root, &surrogate),
        deleted: key(root, &deleted),
    }
}

/// Grows the file table into holes of three clusters, so that with clusters smaller than a
/// record some records begin in one run and end in the next.
fn fragment(root: &Path) {
    const FILES: usize = 30_000;
    let holes = root.join("holes");
    let grow = root.join("grow");
    fs::create_dir(&holes).unwrap();
    fs::create_dir(&grow).unwrap();
    for number in 0..FILES {
        write(&holes.join(format!("{number}")), 1_536);
    }
    flush(root);

    let filler = root.join("filler");
    let file = File::create(&filler).unwrap();
    let free = volume_of(root).unwrap().free;
    // Nearly all that is free, so that the table finds little room outside the holes.
    let mut margin = 2 << 20;
    while let Err(error) = file.set_len(free - margin) {
        margin *= 2;
        assert!(margin < free, "cannot fill the disk: {error}");
    }
    drop(file);

    for number in (0..FILES).step_by(2) {
        fs::remove_file(holes.join(format!("{number}"))).unwrap();
    }
    flush(root);
    for number in 0..FILES {
        File::create(grow.join(format!("{number}"))).unwrap();
    }
    fs::remove_file(filler).unwrap();
}

/// How many records of the file table lie across two of its runs.
fn split_records(root: &Path) -> usize {
    let (source, geometry) = open_volume(root.to_str().unwrap()).unwrap();
    let layout = load_layout(&source, &geometry).unwrap();
    let plan = plan_reads(&layout, &geometry);
    println!(
        "file table: {} bytes in {} runs, {} records split between runs",
        geometry.mft_valid_len,
        layout.runs.len(),
        plan.split.len()
    );
    plan.split.len()
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn index_and_walk_agree_on_ntfs() {
    let (root, volume) = drive();
    assert_eq!(volume.file_system, "NTFS");
    let before = ntfs_data(&root);
    let cluster = u64::from(before.BytesPerCluster);
    let record = u64::from(before.BytesPerFileRecordSegment);
    println!("cluster {cluster}, record {record}");

    if cluster < record {
        flush(&root);
        fragment(&root);
    }
    let made = populate(&root, cluster);
    flush(&root);
    if cluster < record {
        assert!(split_records(&root) > 0, "no record is split between runs");
    }

    // The totals are compared with the clusters in use, which must hold still meanwhile.
    let (index, data, volume_now) = (0..5)
        .find_map(|_| {
            flush(&root);
            let before = ntfs_data(&root);
            let index = NtfsScanner::new(&volume)
                .scan(&Progress::default())
                .unwrap();
            let after = ntfs_data(&root);
            let still = before.FreeClusters == after.FreeClusters
                && before.TotalReserved == after.TotalReserved;
            still.then(|| (index, after, volume_of(&root).unwrap()))
        })
        .expect("something keeps writing to the test disk");
    let walk = walk(&root, &volume);

    assert_eq!(index.method, Method::FileIndex);
    assert_eq!(walk.method, Method::Walk);
    assert_eq!(index.meta.volume_id, walk.meta.volume_id);
    assert_eq!(index.unreadable, 0);
    assert!(index.tree.orphans().is_none(), "entries without a parent");
    // Not even an administrator may list the folder where Windows keeps restore points.
    let closed = fs::read_dir(root.join(SYSTEM_FOLDER))
        .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied);
    assert_eq!(walk.unreadable, u64::from(closed), "unreadable by the walk");

    let indexed = entries(&index.tree, |id| {
        let tree = &index.tree;
        let parent = tree.parent(id).unwrap();
        // The files of NTFS itself, which no folder listing shows.
        let of_ntfs =
            parent == tree.root() && tree.file_id(id) & RECORD_NUMBER_MASK < FIRST_USER_RECORD;
        let inside_closed = closed
            && tree.parent(parent) == Some(tree.root())
            && tree.name(parent) == SYSTEM_FOLDER.as_bytes();
        of_ntfs || inside_closed
    });
    let walked = entries(&walk.tree, |_| false);

    let only_index: Vec<_> = indexed
        .keys()
        .filter(|key| !walked.contains_key(*key))
        .map(shown)
        .collect();
    let only_walk: Vec<_> = walked
        .keys()
        .filter(|key| !indexed.contains_key(*key))
        .map(shown)
        .collect();
    assert!(
        only_index.is_empty() && only_walk.is_empty(),
        "only in the index: {only_index:?}\nonly in the folders: {only_walk:?}"
    );

    let names_of = |tree: &Tree, all: &BTreeMap<Key, NodeId>, id: NodeId| -> BTreeSet<Key> {
        let nodes = tree.nodes_of(tree.file_id(id));
        nodes
            .iter()
            .map(|&node| {
                let mut path: Key = tree.path(node).into_iter().map(<[u8]>::to_vec).collect();
                path.remove(0);
                assert_eq!(all.get(&path), Some(&node), "{}", shown(&path));
                path
            })
            .collect()
    };

    let mut differences = Vec::new();
    // Files whose list of records was found outside.
    let mut listed = 0;
    for (path, &by_index) in &indexed {
        let by_walk = walked[path];
        let (a, b) = (index.tree.flags(by_index), walk.tree.flags(by_walk));
        for (flag, name) in [(Flags::DIRECTORY, "folder"), (Flags::LINK, "link")] {
            if a.contains(flag) != b.contains(flag) {
                differences.push(format!(
                    "{}: {name} is {} in the index, {} in the folders",
                    shown(path),
                    a.contains(flag),
                    b.contains(flag)
                ));
            }
        }

        if a.contains(Flags::DIRECTORY) {
            let (a, b) = (index.tree.own(by_index), walk.tree.own(by_walk));
            // A listing does not say what the index of a folder takes.
            if a.logical != 0 || b.logical != 0 || b.allocated != 0 || a.allocated % cluster != 0 {
                differences.push(format!("{}: folder {a:?} and {b:?}", shown(path)));
            }
            continue;
        }

        // Of the names of a file one carries its sizes, and which one may differ: a file
        // is compared once, over all its names.
        let names = names_of(&index.tree, &indexed, by_index);
        if names != names_of(&walk.tree, &walked, by_walk) {
            differences.push(format!("{}: not the same names", shown(path)));
            continue;
        }
        if names.first() != Some(path) {
            continue;
        }
        let sizes = |tree: &Tree, all: &BTreeMap<Key, NodeId>| {
            let carriers: Vec<NodeId> = names
                .iter()
                .map(|name| all[name])
                .filter(|&id| !tree.flags(id).contains(Flags::EXTRA_NAME))
                .collect();
            assert_eq!(carriers.len(), 1, "{}", shown(path));
            names.iter().fold((0, 0), |(logical, allocated), name| {
                let own = tree.own(all[name]);
                (logical + own.logical, allocated + own.allocated)
            })
        };
        let (logical, allocated) = sizes(&index.tree, &indexed);
        let (walk_logical, walk_allocated) = sizes(&walk.tree, &walked);
        if logical != walk_logical {
            differences.push(format!(
                "{}: size {logical} in the index, {walk_logical} in the folders",
                shown(path)
            ));
        }

        let in_streams: u64 = names
            .iter()
            .filter_map(|name| made.streams.get(name))
            .flatten()
            .map(|&len| len.next_multiple_of(cluster))
            .sum();
        // A file small enough to live in its record takes no cluster: the index says
        // nothing, Windows says its size rounded up to 8 bytes.
        let in_record = allocated == 0
            && walk_allocated < record
            && walk_allocated == logical.next_multiple_of(8);
        // A file with many names or streams needs several records, and a list of them that can
        // take clusters of its own.
        let in_list = if names.iter().any(|name| made.extended.contains(name)) {
            let clusters = attribute_list_clusters(&root, index.tree.file_id(by_index));
            assert!(clusters > 0, "{}: no list of records outside", shown(path));
            listed += 1;
            clusters * cluster
        } else {
            0
        };
        // A listing counts neither alternate streams nor that list.
        if !in_record && allocated != walk_allocated + in_streams + in_list {
            differences.push(format!(
                "{}: takes {allocated} in the index, {walk_allocated} in the folders, \
                 {in_streams} in streams, {in_list} in the list of records, size {logical}",
                shown(path)
            ));
        }
    }
    let count = differences.len();
    differences.truncate(40);
    assert!(
        count == 0,
        "{count} differences:\n{}",
        differences.join("\n")
    );

    assert_eq!(listed, made.extended.len());
    // Every case that was made is there, and is what it was meant to be.
    let own = |key: &Key| index.tree.own(indexed[key]);
    let shrunk = |key: &Key| {
        let own = own(key);
        assert!(own.allocated < own.logical, "{}: {own:?}", shown(key));
    };
    shrunk(&made.sparse);
    shrunk(&made.for_programs);
    if let Some(compressed) = &made.compressed {
        shrunk(compressed);
    }
    assert_eq!(own(&made.deep).logical, 5_000);
    assert_eq!(own(&made.surrogate).logical, 3_000);
    assert!(!indexed.keys().any(|key| key.starts_with(&made.deleted)));
    let one_file = index.tree.file_id(indexed[&made.many_names]);
    assert_eq!(index.tree.nodes_of(one_file).len(), NAMES_OF_ONE_FILE);

    // All that is in use belongs to some entry, but for what NTFS keeps aside.
    let total = index.tree.totals(index.tree.root()).allocated;
    let used = volume_now.total - volume_now.free;
    let reserved = data.TotalReserved as u64 * cluster;
    println!(
        "index total {total}, used {used}, reserved {reserved}, clusters {} free {} of {cluster}",
        data.TotalClusters, data.FreeClusters
    );
    assert_eq!(
        total,
        used - reserved,
        "index total against clusters in use"
    );
}

#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn exfat_and_refs_use_walk() {
    let (root, volume) = drive();
    assert!(
        ["exFAT", "ReFS"].contains(&volume.file_system.as_str()),
        "{}",
        volume.file_system
    );
    let refs = volume.file_system == "ReFS";

    let base = root.join("set");
    fs::create_dir(&base).unwrap();
    let mut files = BTreeMap::new();
    let mut add = |path: PathBuf, size: usize| {
        write(&path, size);
        files.insert(key(&root, &path), size as u64);
    };
    for folder in 0..10 {
        let path = base.join(format!("folder {folder}"));
        fs::create_dir(&path).unwrap();
        for file in 0..100 {
            add(path.join(format!("file {file}")), file * 100);
        }
    }
    let mut deep = base.join("deep");
    for level in 0..8 {
        // Windows drops a space at the end of a name.
        deep.push(format!("{level}{}", " long name".repeat(5)));
    }
    fs::create_dir_all(&deep).unwrap();
    add(deep.join("at the bottom"), 5_000);
    add(base.join(OsString::from_wide(&[0x61, 0xD800, 0x62])), 3_000);
    add(base.join("large"), 3 << 20);
    let mut second_name = None;
    if refs {
        let original = base.join("two names");
        add(original.clone(), 100_000);
        let second = base.join("the second name");
        fs::hard_link(&original, &second).unwrap();
        second_name = Some((key(&root, &original), key(&root, &second)));
    }

    let target = Target::Volume(volume.clone());
    assert_eq!(method_for(&target, true), Method::Walk);
    let outcome = choose_scanner(&target).scan(&Progress::default()).unwrap();
    let tree = &outcome.tree;

    assert_eq!(outcome.method, Method::Walk);
    let closed = fs::read_dir(root.join(SYSTEM_FOLDER))
        .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied);
    assert_eq!(outcome.unreadable, u64::from(closed));

    // Windows adds folders of its own to a new disk; only what was made is compared.
    let found: BTreeMap<Key, NodeId> = entries(tree, |id| {
        tree.parent(id) == Some(tree.root()) && tree.name(id) != b"set"
    })
    .into_iter()
    .filter(|&(_, id)| !tree.flags(id).contains(Flags::DIRECTORY))
    .collect();
    let mut sizes: BTreeMap<Key, u64> = found
        .iter()
        .map(|(key, &id)| (key.clone(), tree.own(id).logical))
        .collect();
    if let Some((first, second)) = second_name {
        // One of the two names carries the size.
        sizes.insert(second.clone(), 0);
        let both = tree.own(found[&first]).logical + tree.own(found[&second]).logical;
        sizes.insert(first.clone(), both);
        files.insert(second, 0);
    }
    assert_eq!(sizes, files);
    for (key, &id) in &found {
        let own = tree.own(id);
        if !tree.flags(id).contains(Flags::EXTRA_NAME) {
            assert!(own.allocated >= own.logical, "{}: {own:?}", shown(key));
        }
    }
}

/// The token of this process without the rights of an administrator.
fn restricted_token() -> OwnedHandle {
    let mut process = ptr::null_mut();
    // SAFETY: the pseudo handle of this process is valid and `process` is writable.
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut process) };
    assert_ne!(opened, 0, "{}", io::Error::last_os_error());
    // SAFETY: the call succeeded, so the handle is owned by nothing else.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };

    // Room for the longest identifier, aligned as one must be.
    let mut administrators = [0u32; 17];
    let mut length = mem::size_of_val(&administrators) as u32;
    // SAFETY: `administrators` is writable for `length` bytes.
    let made = unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            ptr::null_mut(),
            administrators.as_mut_ptr().cast(),
            &mut length,
        )
    };
    assert_ne!(made, 0, "{}", io::Error::last_os_error());
    let disabled = SID_AND_ATTRIBUTES {
        Sid: administrators.as_mut_ptr().cast(),
        Attributes: 0,
    };
    let mut restricted = ptr::null_mut();
    // SAFETY: one identifier is passed, the other lists are empty, `restricted` is writable.
    let made = unsafe {
        CreateRestrictedToken(
            process.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            1,
            &disabled,
            0,
            ptr::null(),
            0,
            ptr::null(),
            &mut restricted,
        )
    };
    assert_ne!(made, 0, "{}", io::Error::last_os_error());
    // SAFETY: the call succeeded, so the handle is owned by nothing else.
    unsafe { OwnedHandle::from_raw_handle(restricted) }
}

/// Runs this test program once more with `token`, and returns the exit code.
fn run_with_token(token: &OwnedHandle, arguments: &str) -> u32 {
    let program = env::current_exe().unwrap();
    let line = format!("\"{}\" {arguments}", program.display());
    let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
    let startup = STARTUPINFOW {
        cb: mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut started = PROCESS_INFORMATION::default();
    // SAFETY: the token is open with all access, `line` is null-terminated and writable,
    // `startup` and `started` outlive the call, and null stands for the defaults.
    let created = unsafe {
        CreateProcessAsUserW(
            token.as_raw_handle(),
            ptr::null(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            0,
            ptr::null(),
            ptr::null(),
            &startup,
            &mut started,
        )
    };
    assert_ne!(created, 0, "{}", io::Error::last_os_error());
    // SAFETY: the call succeeded, so both handles are owned by nothing else.
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(started.hProcess),
            OwnedHandle::from_raw_handle(started.hThread),
        )
    };
    let mut code = 0;
    // SAFETY: the handle is open and `code` is writable.
    let read = unsafe {
        WaitForSingleObject(process.as_raw_handle(), INFINITE);
        GetExitCodeProcess(process.as_raw_handle(), &mut code)
    };
    assert_ne!(read, 0, "{}", io::Error::last_os_error());
    code
}

/// Marks the run of this program that has the restricted token.
const AS_STANDARD_USER: &str = "as-standard-user";
/// What that run exits with once all it checks holds.
const PASSED: u32 = 42;

/// The runner has no standard user, so the test runs itself again in a process whose token
/// has given up the rights of the administrators. That process may still count as elevated,
/// so this shows what happens when the volume cannot be opened; the choice made for a process
/// that is not elevated is `method_for`.
///
/// It scans the system drive, and only reads it: a new virtual disk lets everyone read its
/// volume, so no standard user would be refused there. Listing that whole drive takes many
/// minutes, so the scan is cancelled as soon as the folders have given their first entries.
#[test]
#[ignore = "needs a virtual disk, made only in CI"]
fn standard_user_falls_back_to_walk() {
    // Only where the other tests run: this is not a test for anyone's own PC.
    drive();
    let system = env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let volume = volume_of(Path::new(&format!("{system}\\"))).unwrap();
    assert_eq!(volume.file_system, "NTFS");

    // `--skip` with a name no test has only carries the mark.
    if !env::args().any(|argument| argument == AS_STANDARD_USER) {
        assert_eq!(method_for(&Target::Volume(volume), false), Method::Walk);
        let code = run_with_token(
            &restricted_token(),
            &format!(
                "--exact standard_user_falls_back_to_walk --ignored --nocapture \
                 --skip {AS_STANDARD_USER}"
            ),
        );
        assert_eq!(code, PASSED, "the run without administrator rights failed");
        return;
    }

    let refused = File::open(format!(r"\\.\{system}"))
        .map(drop)
        .map_err(|error| error.kind());
    assert_eq!(refused, Err(io::ErrorKind::PermissionDenied));

    let reason = Arc::new(Mutex::new(None));
    let told = Arc::clone(&reason);
    let scanner = NtfsScanner::new(&volume).on_fallback(move |error| {
        *told.lock().unwrap() = Some(error.to_string());
    });
    let progress = Progress::default();
    let ended = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            // The index counts nothing before it is open, so what is counted is listed.
            while progress.items() == 0 && !ended.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(1));
            }
            progress.cancel();
        });
        let result = scanner.scan(&progress);
        ended.store(true, Ordering::Relaxed);
        result
    });

    assert_eq!(
        reason.lock().unwrap().as_deref(),
        Some(ScanError::AccessDenied.to_string().as_str()),
        "{result:?}"
    );
    assert!(progress.items() > 0, "no folder was listed: {result:?}");
    match result {
        Err(ScanError::Cancelled) => {}
        Ok(outcome) => assert_eq!(outcome.method, Method::Walk),
        Err(error) => panic!("{error}"),
    }
    std::process::exit(PASSED as i32);
}
