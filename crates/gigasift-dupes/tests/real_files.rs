//! Search and check over real files.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gigasift_core::record::{Flags, Link, Record};
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};
use gigasift_dupes::{
    Checked, Group, Kind, Mismatch, Options, Source, Stamp, VerifyError, find, verify,
};

const ROOT_FILE_ID: u64 = 1;

/// The paths of the nodes of a tree built over a real folder.
struct Folder {
    paths: Vec<(NodeId, PathBuf)>,
}

impl Folder {
    fn path(&self, node: NodeId) -> io::Result<&Path> {
        let found = self.paths.iter().find(|(n, _)| *n == node);
        found
            .map(|(_, path)| path.as_path())
            .ok_or(io::ErrorKind::NotFound.into())
    }
}

impl Source for Folder {
    type File = File;

    fn open(&self, node: NodeId) -> io::Result<File> {
        File::open(self.path(node)?)
    }

    fn stamp(&self, file: &File) -> io::Result<Stamp> {
        let metadata = file.metadata()?;
        let since = metadata.modified()?.duration_since(UNIX_EPOCH);
        let modified = since.map_err(io::Error::other)?.as_nanos() as i64;
        Ok(Stamp {
            size: metadata.len(),
            modified,
            changed: modified,
        })
    }

    fn modified(&self, stamp: &Stamp) -> i64 {
        stamp.modified.div_euclid(1_000_000_000)
    }

    /// The ids are numbers of this walk.
    fn lasting_id(&self, _: u64) -> bool {
        false
    }

    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
        fs::read_dir(self.path(node)?)?
            .map(|entry| Ok(entry?.file_name().into_encoded_bytes()))
            .collect()
    }

    fn has_extra_data(&self, _node: NodeId) -> io::Result<bool> {
        Ok(false)
    }
}

/// Walks the folder without recursion, giving each entry the next file id.
fn scan(root: &Path) -> (Tree, Folder) {
    let mut builder = TreeBuilder::new(ROOT_FILE_ID, b"root");
    let mut paths = vec![(ROOT_FILE_ID, root.to_path_buf())];
    let mut next = 0;
    while let Some((parent_id, path)) = paths.get(next).cloned() {
        next += 1;
        if !path.is_dir() {
            continue;
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&path)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for entry in entries {
            let metadata = fs::metadata(&entry).unwrap();
            let file_id = ROOT_FILE_ID + paths.len() as u64;
            let (size, flags) = if metadata.is_dir() {
                (0, Flags::DIRECTORY)
            } else {
                (metadata.len(), Flags::default())
            };
            let since = metadata.modified().unwrap().duration_since(UNIX_EPOCH);
            builder.add(&Record {
                file_id,
                links: &[Link {
                    parent_id,
                    name: entry.file_name().unwrap().as_encoded_bytes(),
                }],
                logical: size,
                allocated: size,
                modified: since.unwrap().as_secs() as i64,
                flags,
            });
            paths.push((file_id, entry));
        }
    }
    let tree = builder.finish();
    let paths = paths
        .into_iter()
        .map(|(file_id, path)| (tree.nodes_of(file_id)[0], path))
        .collect();
    (tree, Folder { paths })
}

/// Writes the file and dates it, so that nothing depends on the clock.
fn write(path: &Path, content: &[u8], seconds: u64) {
    fs::write(path, content).unwrap();
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

fn node(tree: &Tree, folder: &Folder, root: &Path, relative: &str) -> NodeId {
    let path = relative
        .split('/')
        .fold(root.to_path_buf(), |path, name| path.join(OsStr::new(name)));
    let found = folder.paths.iter().find(|(_, p)| *p == path);
    let node = found.expect("scanned").0;
    assert!(tree.contains(node));
    node
}

fn outcomes(result: Result<Vec<Checked>, VerifyError>) -> Vec<Result<(), Mismatch>> {
    let checked = result.expect("the copy to keep is sound");
    checked.into_iter().map(|copy| copy.outcome).collect()
}

#[test]
fn search_check_and_delete_over_real_files() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    for (name, seconds) in [("a", 1_000), ("b", 2_000)] {
        fs::create_dir_all(root.join(name).join("sub")).unwrap();
        write(&root.join(name).join("big"), &big, seconds);
        write(&root.join(name).join("sub").join("note"), b"note", seconds);
        write(&root.join(name).join("sub").join("empty"), b"", seconds);
    }
    fs::create_dir(root.join("c")).unwrap();
    write(&root.join("c").join("loose"), &big, 3_000);

    let (tree, folder) = scan(root);
    let options = Options {
        min_size: 1,
        ..Options::default()
    };
    let report = find(&tree, &folder, &options, &[], &Progress::default()).unwrap();
    let at = |relative| node(&tree, &folder, root, relative);
    let (a, b) = (at("a"), at("b"));

    let [folders, files] = &report.groups[..] else {
        panic!("{:?}", report.groups);
    };
    assert_eq!((folders.kind, folders.keep), (Kind::Folders, a));
    assert_eq!(folders.members, [a, b]);
    assert_eq!(files.members, [at("a/big"), at("c/loose")]);
    assert_eq!(files.keep, at("a/big"));

    let check = |group: &Group, keep, doomed: &[NodeId]| {
        verify(&tree, &folder, group, keep, doomed, &Progress::default())
    };
    assert!(matches!(outcomes(check(folders, a, &[b]))[..], [Ok(())]));
    assert!(matches!(
        check(folders, a, &[a, b]),
        Err(VerifyError::KeepDoomed)
    ));

    let note = root.join("b").join("sub").join("note");
    write(&note, b"longer note", 2_000);
    assert!(matches!(
        outcomes(check(folders, a, &[b]))[..],
        [Err(Mismatch::Changed)]
    ));
    write(&note, b"NOTE", 2_500);
    assert!(matches!(
        outcomes(check(folders, a, &[b]))[..],
        [Err(Mismatch::Changed)]
    ));
    write(&note, b"note", 2_000);

    let added = root.join("b").join("new");
    write(&added, b"new", 2_000);
    assert!(matches!(
        outcomes(check(folders, a, &[b]))[..],
        [Err(Mismatch::Listing)]
    ));
    fs::remove_file(added).unwrap();
    assert!(matches!(outcomes(check(folders, a, &[b]))[..], [Ok(())]));

    fs::remove_dir_all(root.join("b")).unwrap();
    assert!(matches!(
        outcomes(check(folders, a, &[b]))[..],
        [Err(Mismatch::Missing)]
    ));
    assert!(matches!(
        outcomes(check(files, at("a/big"), &[at("c/loose")]))[..],
        [Ok(())]
    ));
    fs::remove_file(root.join("a").join("big")).unwrap();
    assert!(matches!(
        check(files, at("a/big"), &[at("c/loose")]),
        Err(VerifyError::Keep(Mismatch::Missing))
    ));
}
