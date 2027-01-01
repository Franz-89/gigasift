use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW,
};

use super::*;
use crate::junction::junction;
use crate::walk::fault;

const FILE: u32 = 0o100_644;
const GITLINK: u32 = 0o160_000;
const SPARSE_DIR: u32 = 0o040_000;
const EXTENDED: u16 = 0x4000;

/// An index written by hand, as the documentation of Git has it.
struct Made {
    version: u32,
    hash: Hash,
    /// Name, mode, and the extended flags of an entry that has them.
    entries: Vec<(Vec<u8>, u32, Option<u16>)>,
    extensions: Vec<([u8; 4], Vec<u8>)>,
    skip_sum: bool,
}

impl Made {
    fn new(names: &[&str]) -> Self {
        Self {
            version: 2,
            hash: Hash::Sha1,
            entries: names
                .iter()
                .map(|name| (name.as_bytes().to_vec(), FILE, None))
                .collect(),
            extensions: Vec::new(),
            skip_sum: false,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut data = b"DIRC".to_vec();
        data.extend(self.version.to_be_bytes());
        data.extend((self.entries.len() as u32).to_be_bytes());
        let mut previous: &[u8] = &[];
        for (name, mode, extended) in &self.entries {
            let start = data.len();
            for field in [1, 2, 3, 4, 5, 6, *mode, 8, 9, 10] {
                data.extend(u32::to_be_bytes(field));
            }
            data.extend(vec![0xAB; self.hash.len()]);
            let mut flags = name.len().min(0xFFF) as u16;
            if extended.is_some() {
                flags |= EXTENDED;
            }
            data.extend(flags.to_be_bytes());
            if let Some(extended) = extended {
                data.extend(extended.to_be_bytes());
            }
            if self.version == 4 {
                let common = previous
                    .iter()
                    .zip(name)
                    .take_while(|(a, b)| a == b)
                    .count();
                data.extend(number(previous.len() - common));
                data.extend(&name[common..]);
                data.push(0);
            } else {
                data.extend(name);
                let length = data.len() - start;
                data.resize(start + (length + 8) / 8 * 8, 0);
            }
            previous = name;
        }
        for (signature, content) in &self.extensions {
            data.extend(signature);
            data.extend((content.len() as u32).to_be_bytes());
            data.extend(content);
        }
        let sum = if self.skip_sum {
            vec![0; self.hash.len()]
        } else {
            self.hash.sum(&data).unwrap()
        };
        data.extend(sum);
        data
    }

    fn read(&self) -> Option<Index> {
        parse(&self.bytes(), self.hash, MOST_NAME_BYTES)
    }
}

/// The variable width number of version 4.
fn number(mut value: usize) -> Vec<u8> {
    let mut bytes = vec![(value & 0x7F) as u8];
    value >>= 7;
    while value != 0 {
        value -= 1;
        bytes.insert(0, 0x80 | (value & 0x7F) as u8);
        value >>= 7;
    }
    bytes
}

/// A repository in `at` with this index, and no more of Git than is read.
fn repository(at: &Path, index: &[u8]) {
    fs::create_dir_all(at.join(".git")).unwrap();
    fs::write(at.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(at.join(".git/index"), index).unwrap();
}

fn folders(at: &Path, names: &[&str]) {
    for name in names {
        fs::create_dir_all(at.join(name)).unwrap();
    }
}

fn ask(folder: &Path) -> Option<bool> {
    Git::default().tracks(folder)
}

pub(in crate::facts) fn scene(names: &[&str]) -> (TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    repository(&root, &Made::new(names).bytes());
    (temp, root)
}

#[test]
fn the_hashes_are_those_git_names() {
    let start = |hash: Hash| hash.sum(b"abc").unwrap()[..4].to_vec();
    assert_eq!(start(Hash::Sha1), [0xA9, 0x99, 0x3E, 0x36]);
    assert_eq!(start(Hash::Sha256), [0xBA, 0x78, 0x16, 0xBF]);
}

#[test]
fn an_entry_counts_at_the_folder_or_below_it_by_whole_names() {
    let (temp, root) = scene(&["Dir/Sub/f", "a/x", "file", "target.rs"]);
    folders(&root, &["a", "dir/sub", "target", "di", "dir/sub/deeper"]);
    for (folder, tracked) in [
        ("a", true),
        ("dir", true),
        ("dir/sub", true),
        ("file", true),
        ("target", false),
        ("di", false),
        ("dir/sub/deeper", false),
    ] {
        fs::create_dir_all(root.join(folder)).ok();
        assert_eq!(ask(&root.join(folder)), Some(tracked), "{folder}");
    }
    // Itself a repository, whatever it holds.
    assert_eq!(ask(&root), Some(true));
    folders(temp.path(), &["plain/a"]);
    assert_eq!(ask(&temp.path().join("plain/a")), Some(false));
    assert_eq!(ask(&temp.path().join("plain/missing")), None);
}

#[test]
fn names_are_equal_as_windows_takes_them() {
    let (_temp, root) = scene(&["ÄRGER/ǅ/x"]);
    folders(&root, &["ärger/ǆ"]);
    assert_eq!(ask(&root.join("ärger/ǆ")), Some(true));
}

#[test]
fn a_folder_reached_through_a_junction_is_asked_where_it_is() {
    let (temp, root) = scene(&["a/b/x"]);
    folders(&root, &["a/b"]);
    let link = temp.path().join("link");
    junction(&link, &root.join("a"));
    assert_eq!(ask(&link.join("b")), Some(true));
    assert_eq!(ask(&link), Some(true));
}

#[test]
fn every_version_and_both_hashes_are_read() {
    let long = format!("long/{}", "n".repeat(5000));
    let names = ["a/b/one", "a/b/two", "a/c", &long, "z"];
    for version in [2, 3, 4] {
        for hash in [Hash::Sha1, Hash::Sha256] {
            let mut made = Made::new(&names);
            (made.version, made.hash) = (version, hash);
            if version > 2 {
                made.entries[1].2 = Some(0x2000);
            }
            let index = made.read().expect("a sound index");
            for folder in ["a", "a/b", "a/b/two", "long", "z"] {
                assert_eq!(index.tracks(folder, &[]), Some(true), "{version} {folder}");
            }
            for folder in ["b", "a/b/t", "lon", "y"] {
                assert_eq!(index.tracks(folder, &[]), Some(false), "{version} {folder}");
            }
        }
    }
}

#[test]
fn a_repository_of_sha_256_is_told_by_its_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let mut made = Made::new(&["a/x"]);
    made.hash = Hash::Sha256;
    repository(temp.path(), &made.bytes());
    folders(temp.path(), &["a"]);
    let folder = temp.path().join("a");
    assert_eq!(ask(&folder), None);
    let config =
        "[core]\n\trepositoryformatversion = 1\n[Extensions]\n\tobjectFormat = SHA256 ; new\n";
    fs::write(temp.path().join(".git/config"), config).unwrap();
    assert_eq!(ask(&folder), Some(true));
    fs::write(
        temp.path().join(".git/config"),
        "[extensions]\nobjectformat=md5\n",
    )
    .unwrap();
    assert_eq!(ask(&folder), None);
}

#[test]
fn a_folder_that_stands_in_the_index_covers_all_below_it() {
    let mut made = Made::new(&["sparse/", "sub"]);
    made.version = 3;
    made.entries[0].1 = SPARSE_DIR;
    made.entries[0].2 = Some(EXTENDED);
    made.entries[1].1 = GITLINK;
    // Without the word of the extension no name ends in a slash.
    assert!(made.read().is_none());
    made.extensions.push((*b"sdir", Vec::new()));
    let index = made.read().unwrap();
    for folder in ["sparse", "sparse/a/b", "sub", "sub/inner"] {
        assert_eq!(index.tracks(folder, &[]), Some(true), "{folder}");
    }
    assert_eq!(index.tracks("sparser", &[]), Some(false));
}

#[test]
fn an_extension_that_may_change_the_entries_is_not_guessed_at() {
    for (signature, read) in [
        (*b"TREE", true),
        (*b"ZZZZ", true),
        (*b"link", false),
        (*b"abcd", false),
    ] {
        let mut made = Made::new(&["a"]);
        made.extensions.push((signature, vec![0; 20]));
        assert_eq!(made.read().is_some(), read, "{signature:?}");
    }
}

#[test]
fn the_checksum_is_compared_unless_it_was_left_out() {
    let mut made = Made::new(&["a"]);
    let mut data = made.bytes();
    *data.last_mut().unwrap() ^= 1;
    assert!(parse(&data, Hash::Sha1, MOST_NAME_BYTES).is_none());
    made.skip_sum = true;
    assert!(made.read().is_some());
}

#[test]
fn a_folder_entry_and_the_slash_go_together() {
    for (name, mode) in [("node_moduleso", SPARSE_DIR), ("node_modules/", FILE)] {
        let mut made = Made::new(&[name]);
        made.entries[0].1 = mode;
        made.extensions.push((*b"sdir", Vec::new()));
        assert!(made.read().is_none(), "{name}");
    }
}

/// One of each thing the reader has to take apart.
fn mixed(version: u32) -> Made {
    let mut made = Made::new(&["a/b/one", "a/b/two", "c/"]);
    made.version = version;
    made.entries[2].1 = SPARSE_DIR;
    if version > 2 {
        made.entries[2].2 = Some(EXTENDED);
    }
    made.extensions.push((*b"sdir", Vec::new()));
    made.extensions.push((*b"TREE", vec![1, 2, 3]));
    made
}

#[test]
fn a_damaged_index_is_not_read() {
    for version in [2, 3, 4] {
        for skip_sum in [false, true] {
            let mut made = mixed(version);
            made.skip_sum = skip_sum;
            let sound = made.bytes();
            assert!(parse(&sound, Hash::Sha1, MOST_NAME_BYTES).is_some());
            for end in 0..sound.len() {
                let cut = parse(&sound[..end], Hash::Sha1, MOST_NAME_BYTES);
                // Without a checksum a cut can leave what passes for one: only no panic then.
                assert!(skip_sum || cut.is_none(), "{version} cut at {end}");
            }
            for at in 0..sound.len() {
                for bit in [0x01, 0x80, 0xFF] {
                    let mut data = sound.clone();
                    data[at] ^= bit;
                    for hash in [Hash::Sha1, Hash::Sha256] {
                        let flipped = parse(&data, hash, MOST_NAME_BYTES);
                        assert!(skip_sum || flipped.is_none(), "{version} byte {at}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_wrong_count_of_entries_is_not_read() {
    for version in [2, 4] {
        for count in [0, 1, 3, 1000, u32::MAX] {
            let mut made = Made::new(&["a", "b"]);
            (made.version, made.skip_sum) = (version, true);
            let mut data = made.bytes();
            data[8..12].copy_from_slice(&count.to_be_bytes());
            assert!(
                parse(&data, Hash::Sha1, MOST_NAME_BYTES).is_none(),
                "{version} {count}"
            );
        }
    }
}

#[test]
fn what_git_would_not_write_is_not_read() {
    for names in [
        &["b", "a"][..],
        &["a", "a"],
        &[""],
        &["/a"],
        &["a//b"],
        &["a/../b"],
        &["./a"],
        &["a\0b"],
    ] {
        assert!(Made::new(names).read().is_none(), "{names:?}");
    }
    let mut made = Made::new(&["a"]);
    made.entries[0].0 = vec![0xFF];
    assert!(made.read().is_none(), "not UTF-8");
    let mut made = Made::new(&["a"]);
    made.entries[0].2 = Some(0);
    assert!(made.read().is_none(), "extended flags in version 2");
    (made.version, made.entries[0].2) = (3, Some(1));
    assert!(made.read().is_none(), "unused flags");
    for version in [1, 5] {
        let mut made = Made::new(&["a"]);
        made.version = version;
        assert!(made.read().is_none(), "{version}");
    }
}

#[test]
fn names_that_grow_by_prefix_are_limited_in_all() {
    let base = "n".repeat(100);
    let names: Vec<String> = (0..10).map(|i| format!("{base}{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut made = Made::new(&names);
    made.version = 4;
    let data = made.bytes();
    assert!(parse(&data, Hash::Sha1, 1010).is_some());
    assert!(parse(&data, Hash::Sha1, 1009).is_none());
}

#[test]
fn an_index_past_the_limit_is_not_read() {
    let (_temp, root) = scene(&["a/x"]);
    folders(&root, &["a"]);
    let index = fs::File::options()
        .write(true)
        .open(root.join(".git/index"))
        .unwrap();
    index.set_len(MOST_INDEX_BYTES + 1).unwrap();
    assert_eq!(ask(&root.join("a")), None);
}

#[test]
fn a_git_file_names_the_folder_of_the_repository() {
    let temp = tempfile::tempdir().unwrap();
    let kept = temp.path().join("kept");
    repository(&kept, &Made::new(&["a/x"]).bytes());
    let kept = kept.join(".git");
    let work = temp.path().join("work");
    folders(&work, &["a", "b"]);
    for named in [
        "../kept/.git".to_owned(),
        r"..\kept\.\.git".to_owned(),
        kept.display().to_string(),
        kept.display().to_string().replace('\\', "/"),
    ] {
        fs::write(work.join(".git"), format!("gitdir: {named}\r\n")).unwrap();
        assert_eq!(ask(&work.join("a")), Some(true), "{named}");
        assert_eq!(ask(&work.join("b")), Some(false), "{named}");
    }
    assert_eq!(ask(&work), Some(true));
    fs::remove_file(work.join(".git")).unwrap();
    junction(&work.join(".git"), &kept);
    assert_eq!(ask(&work.join("a")), Some(true), "a junction");
    assert_eq!(ask(&work.join("b")), Some(false), "a junction");
    fs::remove_dir(work.join(".git")).unwrap();
    for named in [
        "gitdir: ../missing",
        r"gitdir: \\server.invalid\share\x",
        "gitdir: //server.invalid/share/x",
        r"gitdir: \\?\UNC\server.invalid\share",
        r"gitdir: \\.\pipe\x",
        "gitdir: C:kept",
        "gitdir: ",
        "something else",
    ] {
        fs::write(work.join(".git"), named).unwrap();
        assert_eq!(ask(&work.join("a")), None, "{named}");
    }
}

#[test]
fn a_linked_worktree_has_the_configuration_of_its_repository() {
    let temp = tempfile::tempdir().unwrap();
    let main = temp.path().join("main");
    let mut made = Made::new(&["a/x"]);
    made.hash = Hash::Sha256;
    repository(&main, &made.bytes());
    fs::write(
        main.join(".git/config"),
        "[extensions]\nobjectformat = sha256\n",
    )
    .unwrap();
    let own = main.join(".git/worktrees/side");
    folders(&own, &["."]);
    fs::write(own.join("commondir"), "../..\n").unwrap();
    fs::write(own.join("HEAD"), "ref: refs/heads/side\n").unwrap();
    fs::write(own.join("index"), made.bytes()).unwrap();
    let side = temp.path().join("side");
    folders(&side, &["a"]);
    fs::write(side.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
    assert_eq!(ask(&side.join("a")), Some(true));
    // Without its index it says nothing: a worktree shares the commits of its repository.
    fs::remove_file(own.join("index")).unwrap();
    assert_eq!(ask(&side.join("a")), None);
}

#[test]
fn every_repository_on_the_way_up_is_asked() {
    let (_temp, root) = scene(&["inner/node_modules/local.js"]);
    let inner = root.join("inner");
    repository(&inner, &Made::new(&["b/x"]).bytes());
    folders(&inner, &["node_modules", "b", "c"]);
    for (folder, tracked) in [("node_modules", true), ("b", true), ("c", false)] {
        assert_eq!(ask(&inner.join(folder)), Some(tracked), "{folder}");
    }
    // One that cannot tell leaves it open, unless another tracks something there.
    fs::write(root.join(".git/index"), "damaged").unwrap();
    assert_eq!(ask(&inner.join("c")), None);
    assert_eq!(ask(&inner.join("b")), Some(true));
}

#[test]
fn a_submodule_is_left_to_its_own_index() {
    let mut outer = Made::new(&["sub"]);
    outer.entries[0].1 = GITLINK;
    let temp = tempfile::tempdir().unwrap();
    repository(temp.path(), &outer.bytes());
    let sub = temp.path().join("sub");
    folders(&sub, &["build"]);
    // Its own repository is gone: what is there counts for the one around it.
    assert_eq!(ask(&sub.join("build")), Some(true));
    repository(&sub, &Made::new(&["source"]).bytes());
    assert_eq!(ask(&sub.join("build")), Some(false));
}

/// Writes other names into an index without changing its size, date or id.
fn rewrite(index: &Path, names: &[&str]) {
    let written = fs::metadata(index).unwrap().modified().unwrap();
    let data = Made::new(names).bytes();
    assert_eq!(data.len() as u64, fs::metadata(index).unwrap().len());
    fs::write(index, data).unwrap();
    let file = fs::File::options().write(true).open(index).unwrap();
    file.set_modified(written).unwrap();
}

#[test]
fn a_locked_index_is_not_believed() {
    let (_temp, root) = scene(&["a/x"]);
    folders(&root, &["a", "b"]);
    let mut git = Git::default();
    assert_eq!(git.tracks(&root.join("b")), Some(false));
    fs::write(root.join(".git/index.lock"), "").unwrap();
    for folder in ["a", "b"] {
        assert_eq!(git.tracks(&root.join(folder)), None, "{folder}");
        assert_eq!(ask(&root.join(folder)), None, "{folder}");
    }
}

#[test]
fn a_cached_index_is_used_only_while_its_file_is_the_same() {
    let (_temp, root) = scene(&["a/x"]);
    folders(&root, &["a", "b"]);
    let index = root.join(".git/index");
    let mut git = Git::default();
    assert_eq!(git.tracks(&root.join("b")), Some(false));

    // Another size, whatever the date says.
    let longer = Made::new(&["b/much/longer/than/it/was"]).bytes();
    assert_ne!(longer.len() as u64, fs::metadata(&index).unwrap().len());
    fs::write(&index, longer).unwrap();
    assert_eq!(git.tracks(&root.join("b")), Some(true));

    // Another file of the same size and date, as Git puts it in place.
    let written = fs::metadata(&index).unwrap().modified().unwrap();
    let new = root.join(".git/new");
    fs::write(&new, Made::new(&["a/longer"]).bytes()).unwrap();
    let file = fs::File::options().write(true).open(&new).unwrap();
    file.set_modified(written).unwrap();
    drop(file);
    fs::rename(&new, &index).unwrap();
    assert_eq!(git.tracks(&root.join("b")), Some(false));

    // Another date.
    let file = fs::File::options().write(true).open(&index).unwrap();
    fs::write(&index, Made::new(&["b/longer"]).bytes()).unwrap();
    file.set_modified(written + Duration::from_secs(5)).unwrap();
    assert_eq!(git.tracks(&root.join("b")), Some(true));

    fs::remove_file(&index).unwrap();
    assert_eq!(git.tracks(&root.join("b")), None);
}

#[test]
fn an_index_is_read_once_while_there_is_room_to_keep_it() {
    let temp = tempfile::tempdir().unwrap();
    let [one, two] = ["one", "two"].map(|name| temp.path().join(name));
    for root in [&one, &two] {
        repository(root, &Made::new(&["a/x"]).bytes());
        folders(root, &["a", "b"]);
    }
    for (room, kept) in [(MOST_KEPT_BYTES, true), (400, false)] {
        rewrite(&one.join(".git/index"), &["a/x"]);
        let mut git = Git {
            room,
            ..Git::default()
        };
        assert_eq!(git.tracks(&one.join("a")), Some(true));
        assert_eq!(git.tracks(&two.join("a")), Some(true));
        rewrite(&one.join(".git/index"), &["b/x"]);
        assert_eq!(git.tracks(&one.join("a")), Some(kept), "{room}");
    }
}

#[test]
fn an_entry_under_a_short_name_may_mean_the_folder() {
    let (_temp, root) = scene(&["NODE_M~1/local.js", "deep/LONGFO~2.DIR/x"]);
    folders(
        &root,
        &["node_modules", "deep/longfolder.directory/y", "other/b"],
    );
    for folder in ["node_modules", "deep/longfolder.directory"] {
        assert_eq!(ask(&root.join(folder)), None, "{folder}");
    }
    // Below the folder no entry under a short name can be.
    assert_eq!(ask(&root.join("other/b")), Some(false));
    assert_eq!(ask(&root.join("deep")), Some(true));

    // Names that only hold the sign are not short names.
    let (_temp, root) = scene(&["backup~old/x", "file.txt~1/x", "quitelongname~1/x"]);
    folders(&root, &["target"]);
    assert_eq!(ask(&root.join("target")), Some(false));
}

#[test]
fn a_repository_without_an_index_gives_no_answer() {
    let (_temp, root) = scene(&[]);
    folders(&root, &["a", ".git/refs/heads"]);
    fs::remove_file(root.join(".git/index")).unwrap();
    assert_eq!(ask(&root.join("a")), None);
}

#[test]
fn a_submodule_entry_counts_unless_another_index_answers_for_it() {
    let mut outer = Made::new(&["sub"]);
    outer.entries[0].1 = GITLINK;
    let temp = tempfile::tempdir().unwrap();
    repository(temp.path(), &outer.bytes());
    let sub = temp.path().join("sub");
    folders(&sub, &["build"]);
    // Its `.git` leads back to the repository around it.
    fs::write(sub.join(".git"), "gitdir: ../.git\n").unwrap();
    assert_eq!(ask(&sub.join("build")), Some(true));
    // One of its own, which has nothing to answer from.
    fs::remove_file(sub.join(".git")).unwrap();
    repository(&sub, b"");
    fs::remove_file(sub.join(".git/index")).unwrap();
    assert_eq!(ask(&sub.join("build")), Some(true));
}

#[test]
fn an_index_that_has_no_id_is_read_every_time() {
    let (_temp, root) = scene(&["a/x"]);
    folders(&root, &["a", "b"]);
    let mut git = Git::default();
    fault::fail_id(1);
    assert_eq!(git.tracks(&root.join("b")), Some(false));
    rewrite(&root.join(".git/index"), &["b/x"]);
    fault::fail_id(1);
    assert_eq!(git.tracks(&root.join("b")), Some(true));
    assert!(!fault::is_ahead());
}

#[test]
fn a_path_that_is_not_absolute_is_not_looked_for() {
    let (_temp, root) = scene(&["a/x"]);
    folders(&root, &["a"]);
    let folder = root.join("a").display().to_string();
    // From the current folder of the drive, or from the current drive.
    let (drive, rest) = folder.split_once('\\').unwrap();
    for path in [
        format!("{drive}{rest}"),
        format!(r"\{rest}"),
        "a".to_owned(),
    ] {
        assert_eq!(ask(Path::new(&path)), None, "{path}");
    }
}

fn set_attributes(path: &Path, attributes: u32) {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is null-terminated.
    assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) }, 0);
}

#[test]
fn nothing_is_opened_in_a_folder_that_is_not_on_the_disk() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("above/repo");
    repository(&root, &Made::new(&["a/x"]).bytes());
    folders(&root, &["a", ".git/refs"]);
    for away in ["above", "above/repo", "above/repo/.git", "above/repo/a"] {
        let away = temp.path().join(away);
        set_attributes(&away, FILE_ATTRIBUTE_OFFLINE);
        let answer = ask(&root.join("a"));
        set_attributes(&away, FILE_ATTRIBUTE_NORMAL);
        assert_eq!(answer, None, "{}", away.display());
    }
    assert_eq!(ask(&root.join("a")), Some(true));
}

#[test]
fn a_hundred_thousand_entries_are_quickly_read() {
    let names: Vec<String> = (0..100_000)
        .map(|i| format!("source/Folder{:03}/a_file_of_it_{i:06}.rs", i / 100))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (_temp, root) = scene(&names);
    folders(&root, &["source/folder999", "target"]);
    let mut git = Git::default();
    let start = Instant::now();
    assert_eq!(git.tracks(&root.join("source/folder999")), Some(true));
    // Unoptimized and on a busy computer. Going through the names once for each of them would
    // take minutes.
    let first = start.elapsed();
    assert!(first < Duration::from_secs(20), "{first:?}");

    // Nothing of the index can be understood now, while its size, date and file are as before:
    // only what was kept of it can answer.
    let index = root.join(".git/index");
    let was = fs::metadata(&index).unwrap();
    fs::write(&index, vec![0; was.len() as usize]).unwrap();
    let file = OpenOptions::new().write(true).open(&index).unwrap();
    file.set_modified(was.modified().unwrap()).unwrap();
    drop(file);
    assert_eq!(git.tracks(&root.join("target")), Some(false));
    assert_eq!(Git::default().tracks(&root.join("target")), None);
}

/// Git as it is installed, with no settings but those given here.
fn git(home: &Path, at: &Path, arguments: &[&str]) -> bool {
    let empty = home.join("config");
    fs::write(&empty, "").unwrap();
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .env("HOME", home)
        .env("GIT_CONFIG_GLOBAL", &empty)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(at)
        .args(arguments)
        .output()
        .is_ok_and(|output| output.status.success())
}

#[test]
fn what_git_itself_writes_is_read() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    if !git(home, home, &["--version"]) {
        return;
    }
    for (name, init) in [("one", "sha1"), ("two", "sha256")] {
        let root = home.join(name);
        folders(&root, &["Kept/Deeper", "other", "build"]);
        let format = format!("--object-format={init}");
        // An older Git knows no other hash than the first.
        if !git(home, &root, &["init", "-q", &format, "."]) {
            assert_eq!(init, "sha256");
            continue;
        }
        // The commit below is not to be on a branch with a name that is often guarded.
        assert!(git(
            home,
            &root,
            &["symbolic-ref", "HEAD", "refs/heads/scratch"]
        ));
        fs::write(root.join("Kept/Deeper/file.txt"), "a").unwrap();
        fs::write(root.join("other/file.txt"), "b").unwrap();
        let kept = root.join("kept/deeper");
        let build = root.join("build");
        // Nothing added yet, and so no index.
        assert_eq!(ask(&build), None);
        assert!(git(home, &root, &["add", "."]));
        for version in ["2", "3", "4"] {
            let arguments = ["update-index", "--index-version", version];
            assert!(git(home, &root, &arguments));
            assert_eq!(ask(&kept), Some(true), "{init} {version}");
            assert_eq!(ask(&build), Some(false), "{init} {version}");
        }
        let commit = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-qm",
            "t",
        ];
        assert!(git(home, &root, &commit));
        // Without the checksum, where this Git can leave it out.
        assert!(git(home, &root, &["config", "index.skipHash", "true"]));
        assert!(git(home, &root, &["update-index", "--index-version", "2"]));
        assert_eq!(ask(&kept), Some(true), "{init} without checksum");
        let sparse = [
            "sparse-checkout",
            "set",
            "--cone",
            "--sparse-index",
            "other",
        ];
        if git(home, &root, &sparse) {
            folders(&root, &["Kept/Deeper"]);
            let index = fs::read(root.join(".git/index")).unwrap();
            assert!(index.windows(4).any(|four| four == b"sdir"), "not sparse");
            assert_eq!(ask(&kept), Some(true), "{init} sparse");
        }
        assert!(git(home, &root, &["sparse-checkout", "disable"]));
        assert!(git(home, &root, &["update-index", "--split-index"]));
        assert_eq!(ask(&kept), None, "{init} split");
    }
}
