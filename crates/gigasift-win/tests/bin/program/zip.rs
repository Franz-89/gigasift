//! `gigasift zip` on the Bin of the virtual disk.

use std::collections::BTreeMap;

use serde_json::Value;

use super::*;

fn zip<'a>(disk: &Disk, paths: &[&'a Path], options: &[&'a str]) -> Vec<&'a OsStr> {
    arguments(disk, "zip", paths, options)
}

/// The content of each file below a folder, by its path there. Folders have none.
fn contents(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let found = snapshot(folder).into_iter();
    found.map(|(path, (bytes, ..))| (path, bytes)).collect()
}

/// What Windows itself unpacks from the zip, in a folder of the test disk of its own.
fn unpacked(disk: &Disk, zip: &Path) -> PathBuf {
    let copy = disk.folder().join("copy.zip");
    fs::copy(zip, &copy).unwrap();
    powershell(
        "$ErrorActionPreference = 'Stop'; Expand-Archive -LiteralPath $env:GIGASIFT_ARGUMENT \
         -DestinationPath ($env:GIGASIFT_ARGUMENT + '.out')",
        copy.to_str().unwrap(),
    );
    copy.with_extension("zip.out")
}

/// What is directly in a folder, so that nothing unfinished is left unseen. Sorted.
fn listing(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn a_folder(folder: &Path) -> PathBuf {
    let full = directory(folder.join("folder"));
    written(full.join("one.txt"), 100_000);
    written(directory(full.join("inner")).join("two.txt"), 20);
    full
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn yes_zips_checks_and_moves_the_folder_to_the_bin() {
    let disk = disk();
    let folder = disk.folder();
    let full = a_folder(&folder);
    let before = snapshot(&full);
    let held = contents(&full);
    let archive = folder.join("folder.zip");

    let ran = run(&zip(&disk, &[&full], &["--yes", "--json"]));

    // Without the time of the last change the folder cannot be checked against its zip, which
    // is told with the list: nothing is begun.
    if disk.file_system == "exFAT" {
        assert_eq!(ran.code, 1, "{}{}", ran.out, ran.err);
        assert!(snapshot(&full) == before);
        assert_eq!(listing(&folder), ["folder"]);
        assert!(originals(&disk).is_empty());
        assert!(ran.out.contains("zip_no_change_time"), "{}", ran.out);
        assert_eq!(logged(&folder), entries(&[]));
        return;
    }
    assert_eq!(ran.code, 0, "{}{}", ran.out, ran.err);
    assert!(!there(&full));
    assert_eq!(listing(&folder), ["folder.zip"]);
    assert_eq!(originals(&disk), names(&[&full]));
    let report: Value = serde_json::from_str(&ran.out).unwrap();
    let item = &report["items"][0];
    let told = item["archive"].as_str().unwrap();
    let told = told.strip_prefix(r"\\?\").unwrap_or(told);
    assert!(
        told.eq_ignore_ascii_case(archive.to_str().unwrap()),
        "{told}"
    );
    assert_eq!(item["archive_size"], fs::metadata(&archive).unwrap().len());
    assert!(contents(&unpacked(&disk, &archive).join("folder")) == held);
    let log = entries(&[["folder", "zip", "in_bin", ""]]);
    assert_eq!(logged(&folder), log);
    assert!(restore(&entry_of(disk.entries(), &full).content));
    assert!(snapshot(&full) == before);
}

#[test]
#[ignore = "only on the virtual disks of CI"]
fn permanently_is_refused_without_a_terminal() {
    let disk = disk();
    let folder = disk.folder();
    let full = a_folder(&folder);
    let before = snapshot(&full);

    let ran = run(&zip(&disk, &[&full], &["--permanently"]));

    assert_eq!(ran.code, 2, "{}{}", ran.out, ran.err);
    assert!(ran.err.contains("--permanently"), "{}", ran.err);
    assert!(snapshot(&full) == before);
    assert_eq!(listing(&folder), ["folder"]);
    assert!(originals(&disk).is_empty());
    assert_eq!(logged(&folder), entries(&[]));
}

/// The zip was asked for to keep the folder, so deleting it instead is never offered.
#[test]
#[ignore = "only on the virtual disks of CI"]
fn a_folder_too_large_for_the_bin_is_neither_zipped_nor_moved() {
    let disk = disk();
    let folder = disk.folder();
    let full = directory(folder.join("big"));
    make_old(&file(full.join("big.bin"), 30 * MB));
    written(full.join("small.txt"), 1_000);
    let before = snapshot(&full);
    // In megabytes, as for `delete`.
    set_volume("MaxCapacity", 80);
    set_volume("NukeOnDelete", 0);
    let unchanged = || {
        assert!(snapshot(&full) == before);
        assert_eq!(listing(&folder), ["big"]);
        assert!(originals(&disk).is_empty());
    };
    let skipped = ["big", "zip", "skipped", "no_bin"];
    // A disk that takes no zip says so before the Bin is asked about anything.
    if disk.file_system == "exFAT" {
        let ran = run(&zip(&disk, &[&full], &["--yes"]));
        assert_eq!(ran.code, 1, "{}{}", ran.out, ran.err);
        assert!(ran.out.contains("no zip is made here"), "{}", ran.out);
        unchanged();
        assert_eq!(logged(&folder), entries(&[]));
        return;
    }

    let ran = run(&zip(&disk, &[&full], &["--yes"]));

    // Refused before anything is written.
    assert_eq!(ran.code, 1, "{}{}", ran.out, ran.err);
    assert!(ran.out.contains(full.to_str().unwrap()), "{}", ran.out);
    unchanged();
    assert_eq!(logged(&folder), entries(&[skipped]));

    let mut console = console(&zip(&disk, &[&full], &["--permanently"]));
    console.wait_for("type yes");
    console.type_line("yes");

    let (code, screen) = console.end();

    assert_eq!(code, 1, "{screen}");
    assert!(
        !screen.to_lowercase().contains("type delete forever"),
        "{screen}"
    );
    unchanged();
    assert_eq!(logged(&folder), entries(&[skipped, skipped]));
}
