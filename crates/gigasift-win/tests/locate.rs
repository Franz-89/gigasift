#![cfg(windows)]

#[path = "support/junction.rs"]
mod junction;
#[path = "support/setup.rs"]
mod setup;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use gigasift_core::scan::{Progress, ScanOutcome};
use gigasift_core::tree::Tree;
use gigasift_win::act::WinPlatform;
use gigasift_win::act::places::protected_places;
use gigasift_win::locate::{Located, Refusal, node, roots};
use gigasift_win::scanner::Target;
use gigasift_win::store::open_unsaved;
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

use junction::{junction, turn_into_junction};

/// A temporary folder and its path as the disk spells it.
fn temporary() -> (TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let real = fs::canonicalize(folder.path()).unwrap();
    let real = real.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
    let real = PathBuf::from(real);
    (folder, real)
}

fn file(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"content").unwrap();
}

/// Compared as text: paths that differ in case or separators are different answers.
fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

fn assert_located(found: &Located, root: &Path, items: &[PathBuf]) {
    assert_eq!(bytes(&found.root), bytes(root));
    let found: Vec<_> = found.items.iter().map(|item| bytes(item)).collect();
    let items: Vec<_> = items.iter().map(|item| bytes(item)).collect();
    assert_eq!(found, items);
}

#[track_caller]
fn one(typed: &[PathBuf]) -> Located {
    let (mut found, failed) = roots(typed);
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

#[track_caller]
fn refused(typed: impl Into<PathBuf>) -> io::Error {
    let typed = typed.into();
    let (found, mut failed) = roots(std::slice::from_ref(&typed));
    assert!(found.is_empty(), "{found:?}");
    assert_eq!(failed.len(), 1);
    let (path, error) = failed.remove(0);
    assert_eq!(path.as_os_str(), typed.as_os_str());
    error
}

#[track_caller]
fn assert_reason(error: &io::Error, expected: Refusal) {
    let reason = error
        .get_ref()
        .and_then(|why| why.downcast_ref::<Refusal>());
    assert_eq!(reason, Some(&expected), "{error}");
}

fn scan(root: &Path) -> ScanOutcome {
    let target = Target::Folder(root.to_path_buf());
    open_unsaved(&target, None, false, &Progress::default(), |_| ())
        .unwrap()
        .outcome
}

/// The name of each entry from the root of the tree to the node of `item`.
#[track_caller]
fn names(tree: &Tree, item: &Path) -> Vec<Vec<u8>> {
    let node = node(tree, item).unwrap_or_else(|| panic!("{} is not in the tree", item.display()));
    tree.path(node).into_iter().map(<[u8]>::to_vec).collect()
}

#[test]
fn another_case_gives_the_name_of_the_disk() {
    let (_folder, real) = temporary();
    file(&real.join(r"Some Folder\Read Me.TXT"));
    let typed = real.to_str().unwrap().to_uppercase() + r"\sOME fOLDER\read me.txt";
    let found = one(&[typed.into()]);
    let item = real.join(r"Some Folder\Read Me.TXT");
    assert_located(&found, &real.join("Some Folder"), &[item]);
}

#[test]
fn a_short_name_gives_the_long_one() {
    let (_folder, real) = temporary();
    let long = real.join(r"a folder with a long name\a file with a long name.txt");
    file(&long);
    let wide: Vec<u16> = long.as_os_str().encode_wide().chain([0]).collect();
    let mut short = vec![0u16; 1024];
    let mut length;
    loop {
        // SAFETY: the path is null-terminated and the output writable for the length passed.
        length =
            unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), short.len() as u32) };
        if (length as usize) < short.len() {
            break;
        }
        // What it needs, which can have grown again by the next call.
        short.resize(length as usize + 1, 0);
    }
    let short = PathBuf::from(OsString::from_wide(&short[..length as usize]));
    if length == 0 || !short.to_str().unwrap().contains('~') {
        eprintln!("skipped: this volume makes no short names");
        return;
    }
    let found = one(&[short]);
    assert_located(&found, long.parent().unwrap(), std::slice::from_ref(&long));
}

#[test]
fn separators_at_the_end_dots_and_forward_slashes_are_taken_away() {
    let (_folder, real) = temporary();
    fs::create_dir_all(real.join(r"a\b")).unwrap();
    let item = real.join(r"a\b");
    for typed in [r"a\b\", r"a\b\\", r"a\.\b\.", r"a\b\..\b", "a/b/"] {
        let typed = PathBuf::from(format!(r"{}\{typed}", real.display()));
        assert_located(&one(&[typed]), &real.join("a"), std::slice::from_ref(&item));
    }
    // Taken as it is by Windows, and still understood.
    let typed = PathBuf::from(format!(r"\\?\{}\a\b\", real.display()));
    assert_located(&one(&[typed]), &real.join("a"), &[item]);
}

#[test]
fn a_separator_after_a_file_is_refused() {
    let (_folder, real) = temporary();
    file(&real.join("f"));
    let error = refused(format!(r"{}\f\", real.display()));
    assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
}

#[test]
fn a_relative_path_starts_from_the_current_folder() {
    let (_folder, real) = temporary();
    file(&real.join(r"sub\f"));
    let here = std::env::current_dir().unwrap();
    let drive = |path: &Path| match path.components().next() {
        Some(Component::Prefix(prefix)) => prefix.as_os_str().to_ascii_uppercase(),
        _ => OsString::new(),
    };
    if drive(&here) != drive(&real) {
        eprintln!("skipped: the temporary folder is on another drive");
        return;
    }
    let up = here
        .components()
        .filter(|c| matches!(c, Component::Normal(_)));
    let mut typed: PathBuf = up.map(|_| "..").collect();
    let below = real
        .components()
        .filter(|c| matches!(c, Component::Normal(_)));
    typed.extend(below);
    typed.push(r"sub\f");
    assert!(typed.is_relative());
    let found = one(&[typed]);
    assert_located(&found, &real.join("sub"), &[real.join(r"sub\f")]);
}

#[test]
fn a_link_at_the_end_is_the_item_itself() {
    let (_folder, real) = temporary();
    file(&real.join(r"target\f"));
    fs::create_dir(real.join("In")).unwrap();
    junction(&real.join(r"In\Link"), &real.join("target"));
    for typed in [r"in\link", r"in\link\"] {
        let found = one(&[real.join(typed)]);
        assert_located(&found, &real.join("In"), &[real.join(r"In\Link")]);
    }
}

#[test]
fn a_link_on_the_way_is_followed_to_where_the_item_lies() {
    let (_folder, real) = temporary();
    file(&real.join(r"Target\Deep\f"));
    junction(&real.join("link"), &real.join("target"));
    let found = one(&[real.join(r"link\deep\F")]);
    let item = real.join(r"Target\Deep\f");
    assert_located(&found, &real.join(r"Target\Deep"), &[item]);
}

#[test]
fn a_link_that_leads_nowhere_is_an_item_and_no_way_to_one() {
    let (_folder, real) = temporary();
    junction(&real.join("link"), &real.join("gone"));
    let found = one(&[real.join("link")]);
    assert_located(&found, &real, &[real.join("link")]);
    assert_eq!(
        refused(real.join(r"link\f")).kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
fn no_link_on_the_way_is_followed_to_a_server() {
    let (_folder, real) = temporary();
    let link = real.join("link");
    fs::create_dir(&link).unwrap();
    turn_into_junction(&link, Path::new(r"UNC\gigasift-no-such-server\share"));
    let error = refused(real.join(r"link\f"));
    assert_reason(&error, Refusal::LinkToServer);
    assert_located(&one(std::slice::from_ref(&link)), &real, &[link]);
}

#[test]
fn a_folder_a_volume_is_mounted_in_is_the_root_of_that_volume() {
    let (_folder, real) = temporary();
    let mount = real.join("mount");
    fs::create_dir(&mount).unwrap();
    // A volume that is not there: nothing of any disk is reachable through it.
    turn_into_junction(
        &mount,
        Path::new(r"Volume{00000000-0000-0000-0000-000000000000}\"),
    );
    let error = refused(mount);
    assert_reason(&error, Refusal::MountedVolume);
}

#[test]
fn what_is_not_there_is_reported_and_the_rest_is_found() {
    let (_folder, real) = temporary();
    file(&real.join("f"));
    let typed = [
        real.join("missing"),
        real.join("f"),
        real.join(r"missing\f"),
        real.join(r"f\below a file"),
        PathBuf::new(),
    ];
    let (found, failed) = roots(&typed);
    assert_eq!(found.len(), 1);
    assert_located(&found[0], &real, &[real.join("f")]);
    let failed_paths: Vec<_> = failed.iter().map(|(path, _)| path.as_os_str()).collect();
    let expected = [&typed[0], &typed[2], &typed[3], &typed[4]].map(|path| path.as_os_str());
    assert_eq!(failed_paths, expected);
    for (path, error) in &failed[..3] {
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{}", path.display());
    }
}

#[test]
fn the_root_of_a_volume_is_refused() {
    let (_folder, real) = temporary();
    let Some(Component::Prefix(prefix)) = real.components().next() else {
        panic!("{}", real.display());
    };
    let drive = prefix.as_os_str().to_str().unwrap();
    let typed = [
        drive.to_string(),
        format!(r"{drive}\"),
        format!(r"{drive}\Windows\.."),
        format!(r"\\?\{drive}\"),
        r"\\gigasift-no-such-server\share".to_string(),
        r"\\gigasift-no-such-server\share\".to_string(),
    ];
    for typed in typed {
        let error = refused(typed);
        assert_reason(&error, Refusal::Root);
    }
}

#[test]
fn wildcards_are_refused_and_not_expanded() {
    let (_folder, real) = temporary();
    file(&real.join("f.txt"));
    for name in ["*.txt", "?.txt", r"*\f.txt"] {
        for prefix in ["", r"\\?\"] {
            let error = refused(format!(r"{prefix}{}\{name}", real.display()));
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_reason(&error, Refusal::Wildcard);
        }
    }
    // The mark of a verbatim path is none.
    let typed = PathBuf::from(format!(r"\\?\{}\f.txt", real.display()));
    assert_located(&one(&[typed]), &real, &[real.join("f.txt")]);
}

#[test]
fn the_folder_to_scan_holds_every_item_and_is_none_of_them() {
    let (_folder, real) = temporary();
    file(&real.join(r"a\b\c\one"));
    file(&real.join(r"a\b\two"));
    file(&real.join(r"a\x\three"));
    let [b, one_, two, three] =
        [r"a\b", r"a\b\c\one", r"a\b\two", r"a\x\three"].map(|name| real.join(name));

    let found = one(&[one_.clone(), two.clone()]);
    assert_located(&found, &b, &[one_.clone(), two]);

    let found = one(&[one_.clone(), three.clone()]);
    assert_located(&found, &real.join("a"), &[one_.clone(), three]);

    // One inside another: both stay, and the folder is above the outer one.
    let found = one(&[one_.clone(), b.clone()]);
    assert_located(&found, &real.join("a"), &[one_, b]);
}

#[test]
fn the_same_item_twice_comes_out_once() {
    let (_folder, real) = temporary();
    file(&real.join(r"a\File"));
    let typed = [
        real.join(r"a\File"),
        real.join(r"A\file"),
        real.join(r"a\.\FILE"),
    ];
    assert_located(&one(&typed), &real.join("a"), &[real.join(r"a\File")]);
}

#[test]
fn a_name_with_half_of_a_pair_is_kept_as_it_is() {
    let (_folder, real) = temporary();
    let name = OsString::from_wide(&[u16::from(b'a'), 0xD800, u16::from(b'b')]);
    let path = real.join(&name);
    file(&path);
    let found = one(std::slice::from_ref(&path));
    assert_located(&found, &real, std::slice::from_ref(&path));
    let scanned = scan(&found.root);
    let names = names(&scanned.tree, &found.items[0]);
    assert_eq!(names[1], name.as_encoded_bytes());
}

#[test]
fn a_folder_that_needs_the_verbatim_spelling_is_scanned_with_it() {
    let (_folder, real) = temporary();
    let verbatim = PathBuf::from(format!(r"\\?\{}", real.display()));
    fs::create_dir(verbatim.join("ends in a dot.")).unwrap();
    fs::write(verbatim.join(r"ends in a dot.\f"), b"x").unwrap();
    let found = one(&[verbatim.join(r"ends in a dot.\f")]);
    assert_located(
        &found,
        &verbatim.join("ends in a dot."),
        &[verbatim.join(r"ends in a dot.\f")],
    );
    let scanned = scan(&found.root);
    assert_eq!(names(&scanned.tree, &found.items[0])[1], b"f");
}

#[test]
fn a_path_of_a_server_is_found_on_the_server() {
    let (_folder, real) = temporary();
    file(&real.join(r"Folder\f"));
    let text = real.to_str().unwrap();
    let typed = format!(r"\\localhost\{}${}", &text[..1], &text[2..]);
    if fs::metadata(&typed).is_err() {
        eprintln!("skipped: the administrative shares are not open to this user");
        return;
    }
    let found = one(&[PathBuf::from(format!(r"{typed}\folder\F"))]);
    let root = PathBuf::from(format!(r"{typed}\Folder"));
    assert_located(&found, &root, &[root.join("f")]);
}

#[test]
fn what_is_found_is_in_the_scan_and_the_actions_take_it() {
    let (_folder, real) = temporary();
    file(&real.join(r"a\Sub Folder\deep.txt"));
    file(&real.join(r"a\other.txt"));
    let found = one(&[
        real.join(r"A\sub folder\DEEP.TXT"),
        real.join(r"a\OTHER.txt"),
    ]);
    let items = [
        real.join(r"a\Sub Folder\deep.txt"),
        real.join(r"a\other.txt"),
    ];
    assert_located(&found, &real.join("a"), &items);

    let scanned = scan(&found.root);
    let tree = &scanned.tree;
    protected_places(tree, &found.root).unwrap();
    let platform = WinPlatform::new(&found.root, tree, scanned.meta.volume_id, scanned.method);
    let platform = platform.unwrap();
    let root_name = bytes(&found.root).to_vec();
    let expected: [&[&[u8]]; 2] = [&[b"Sub Folder", b"deep.txt"], &[b"other.txt"]];
    for (item, below) in found.items.iter().zip(expected) {
        let mut path = vec![root_name.as_slice()];
        path.extend_from_slice(below);
        assert_eq!(names(tree, item), path);
        let held = platform.open(&path).unwrap();
        assert_eq!(platform.state(&held).unwrap().logical, 7);
    }

    assert_eq!(node(tree, &found.root), Some(tree.root()));
    // Byte for byte: no other spelling, and nothing outside the scan.
    assert_eq!(node(tree, &real.join(r"a\sub folder\deep.txt")), None);
    assert_eq!(node(tree, &real.join(r"a\missing")), None);
    assert_eq!(node(tree, &real), None);
    let mut beside = found.root.clone().into_os_string();
    beside.push(OsStr::new("bc"));
    assert_eq!(node(tree, Path::new(&beside)), None);
}

#[test]
fn a_name_that_reads_like_a_drive_leads_nowhere_else() {
    let (_folder, real) = temporary();
    file(&real.join("f"));
    let drive = &real.to_str().unwrap()[..2];
    for typed in [format!(r"{drive}\f"), "f:stream".to_string()] {
        for prefix in ["", r"\\?\"] {
            let error = refused(format!(r"{prefix}{}\{typed}", real.display()));
            assert_eq!(error.kind(), io::ErrorKind::NotFound, "{typed}: {error}");
        }
    }
}

#[test]
fn a_nul_anywhere_is_refused() {
    let (_folder, real) = temporary();
    file(&real.join("keep.txt"));
    for prefix in ["", r"\\?\"] {
        let typed = format!("{prefix}{}\\keep.txt\0other.txt", real.display());
        assert_reason(&refused(typed), Refusal::Nul);
    }
}

#[test]
fn a_file_does_not_answer_to_the_spelling_of_a_folder() {
    let (_folder, real) = temporary();
    file(&real.join(r"a\f"));
    fs::create_dir(real.join(r"a\d")).unwrap();
    for prefix in ["", r"\\?\"] {
        for end in [r"\", r"\.", r"\..", r"\.\", r"\.\."] {
            let typed = format!(r"{prefix}{}\a\f{end}", real.display());
            let error = refused(&typed);
            assert_eq!(
                error.kind(),
                io::ErrorKind::NotADirectory,
                "{typed}: {error}"
            );
        }
        for (end, item) in [(r"\.", r"a\d"), (r"\x\..", r"a\d")] {
            fs::create_dir_all(real.join(r"a\d\x")).unwrap();
            let typed = PathBuf::from(format!(r"{prefix}{}\a\d{end}", real.display()));
            assert_located(&one(&[typed]), &real.join("a"), &[real.join(item)]);
        }
    }
}

#[test]
fn each_name_of_a_file_with_several_stays_its_own() {
    let (_folder, real) = temporary();
    file(&real.join(r"a\First name of it.txt"));
    fs::hard_link(
        real.join(r"a\First name of it.txt"),
        real.join(r"a\Second name of it.txt"),
    )
    .unwrap();
    let typed = [
        real.join(r"a\SECOND NAME OF IT.TXT"),
        real.join(r"a\first name of it.txt"),
    ];
    let items = [
        real.join(r"a\Second name of it.txt"),
        real.join(r"a\First name of it.txt"),
    ];
    assert_located(&one(&typed), &real.join("a"), &items);
}

#[test]
fn a_mounted_volume_is_told_in_any_case() {
    let (_folder, real) = temporary();
    let mount = real.join("mount");
    fs::create_dir(&mount).unwrap();
    turn_into_junction(
        &mount,
        Path::new(r"volume{00000000-0000-0000-0000-000000000000}\"),
    );
    let error = refused(mount);
    assert_reason(&error, Refusal::MountedVolume);
}

#[test]
fn a_symbolic_link_to_a_volume_is_the_item_itself() {
    let (_folder, real) = temporary();
    let link = real.join("link");
    let volume = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\";
    if let Err(error) = std::os::windows::fs::symlink_dir(volume, &link) {
        eprintln!("skipped: no symbolic link can be made: {error}");
        return;
    }
    assert_located(&one(std::slice::from_ref(&link)), &real, &[link]);
}

/// `folder` through the share of its drive, if that is open to this user.
fn shared(folder: &Path) -> Option<String> {
    let text = folder.to_str().unwrap();
    let typed = format!(r"\\localhost\{}${}", &text[..1], &text[2..]);
    if fs::metadata(&typed).is_err() {
        eprintln!("skipped: the administrative shares are not open to this user");
        return None;
    }
    Some(typed)
}

#[test]
fn a_link_on_a_share_leads_nowhere_else() {
    let (_folder, real) = temporary();
    file(&real.join(r"target\f"));
    junction(&real.join("here"), &real.join("target"));
    let away = real.join("away");
    fs::create_dir(&away).unwrap();
    turn_into_junction(&away, Path::new(r"UNC\gigasift-no-such-server\share"));
    let Some(share) = shared(&real) else { return };
    for link in ["here", "away"] {
        let error = refused(format!(r"{share}\{link}\f"));
        assert_reason(&error, Refusal::LinkOffShare);
    }
}

#[test]
fn a_share_written_in_two_cases_is_one_volume() {
    let (_folder, real) = temporary();
    file(&real.join("one"));
    file(&real.join("two"));
    let Some(share) = shared(&real) else { return };
    let other = share.replacen("localhost", "LocalHost", 1);
    let typed = [
        PathBuf::from(format!(r"{share}\one")),
        PathBuf::from(format!(r"{other}\two")),
        PathBuf::from(format!(r"{other}\one")),
    ];
    let root = PathBuf::from(&share);
    assert_located(&one(&typed), &root, &[root.join("one"), root.join("two")]);
}
