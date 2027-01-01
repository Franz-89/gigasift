#![cfg(windows)]

use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use gigasift_dupes::{Fingerprint, Stamp};
use gigasift_win::fingerprints::Fingerprints;
use tempfile::TempDir;

const VOLUME: u64 = 0x1234_5678_9ABC_DEF0;
const LIMIT: u64 = 64 << 20;
/// Magic, version, volume and number of entries.
const HEADER: usize = 4 + 4 + 8 + 8;
const WITHOUT_FULL: u64 = 49;
const WITH_FULL: u64 = 81;

fn temporary() -> (TempDir, Fingerprints) {
    let folder = tempfile::tempdir().unwrap();
    let saved = Fingerprints {
        dir: folder.path().join("Gigasift").join("fingerprints"),
    };
    (folder, saved)
}

fn print(file_id: u64, full: bool) -> Fingerprint {
    Fingerprint {
        file_id,
        stamp: Stamp {
            size: file_id.wrapping_mul(3),
            modified: -5,
            changed: i64::MAX,
        },
        edges: [file_id as u8; 16],
        full: full.then_some([!(file_id as u8); 32]),
    }
}

fn some() -> Vec<Fingerprint> {
    vec![print(u64::MAX, true), print(0, false), print(7, true)]
}

fn saved_file(saved: &Fingerprints) -> PathBuf {
    saved.dir.join(format!("{VOLUME:016x}.unhf"))
}

fn files_in(saved: &Fingerprints) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(&saved.dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Puts the right checksum on bytes that were changed, so that only the change is judged.
fn sealed(mut bytes: Vec<u8>) -> Vec<u8> {
    let body = bytes.len() - 4;
    let crc = crc32fast::hash(&bytes[..body]);
    bytes[body..].copy_from_slice(&crc.to_le_bytes());
    bytes
}

#[test]
fn what_is_saved_comes_back() {
    let (_folder, saved) = temporary();

    saved.save(VOLUME, &some()).unwrap();

    assert_eq!(saved.load(VOLUME), some());
    assert_eq!(files_in(&saved), [format!("{VOLUME:016x}.unhf")]);
    let length = fs::metadata(saved_file(&saved)).unwrap().len();
    assert_eq!(length, HEADER as u64 + 2 * WITH_FULL + WITHOUT_FULL + 4);
}

#[test]
fn an_empty_list_is_saved_as_empty() {
    let (_folder, saved) = temporary();
    saved.save(VOLUME, &some()).unwrap();

    saved.save(VOLUME, &[]).unwrap();

    assert_eq!(saved.load(VOLUME), []);
    let length = fs::metadata(saved_file(&saved)).unwrap().len();
    assert_eq!(length, HEADER as u64 + 4);
}

#[test]
fn nothing_saved_is_an_empty_list() {
    let (_folder, saved) = temporary();
    assert_eq!(saved.load(VOLUME), []);
    // Loading makes no folder.
    assert!(!saved.dir.exists());
}

#[test]
fn a_volume_without_a_serial_number_is_not_kept() {
    let (_folder, saved) = temporary();

    saved.save(0, &some()).unwrap();

    assert!(!saved.dir.exists());
    saved.save(VOLUME, &some()).unwrap();
    fs::copy(
        saved_file(&saved),
        saved.dir.join(format!("{:016x}.unhf", 0)),
    )
    .unwrap();
    assert_eq!(saved.load(0), []);
}

#[test]
fn the_file_of_another_volume_is_not_taken() {
    let (_folder, saved) = temporary();
    saved.save(VOLUME, &some()).unwrap();

    fs::copy(
        saved_file(&saved),
        saved.dir.join(format!("{:016x}.unhf", 2)),
    )
    .unwrap();

    assert_eq!(saved.load(2), []);
}

#[test]
fn a_file_cut_anywhere_is_empty() {
    let (_folder, saved) = temporary();
    saved.save(VOLUME, &some()).unwrap();
    let whole = fs::read(saved_file(&saved)).unwrap();

    for length in 0..whole.len() {
        fs::write(saved_file(&saved), &whole[..length]).unwrap();
        assert_eq!(saved.load(VOLUME), [], "cut to {length}");
    }
}

#[test]
fn a_damaged_byte_makes_the_file_empty() {
    let (_folder, saved) = temporary();
    saved.save(VOLUME, &some()).unwrap();
    let whole = fs::read(saved_file(&saved)).unwrap();

    for at in 0..whole.len() {
        let mut bytes = whole.clone();
        bytes[at] ^= 0x40;
        fs::write(saved_file(&saved), bytes).unwrap();
        assert_eq!(saved.load(VOLUME), [], "byte {at}");
    }
}

#[test]
fn what_is_not_of_this_format_is_empty_even_with_the_right_checksum() {
    let (_folder, saved) = temporary();
    saved.save(VOLUME, &some()).unwrap();
    let whole = fs::read(saved_file(&saved)).unwrap();
    let load = |bytes: Vec<u8>| {
        fs::write(saved_file(&saved), sealed(bytes)).unwrap();
        saved.load(VOLUME)
    };
    assert_eq!(load(whole.clone()), some());
    let changed = |at: usize, new: &[u8]| {
        let mut bytes = whole.clone();
        bytes[at..at + new.len()].copy_from_slice(new);
        bytes
    };

    assert_eq!(load(changed(0, b"UNHD")), [], "magic");
    assert_eq!(load(changed(4, &2_u32.to_le_bytes())), [], "version");
    assert_eq!(load(changed(16, &2_u64.to_le_bytes())), [], "too few");
    assert_eq!(load(changed(16, &4_u64.to_le_bytes())), [], "too many");
    assert_eq!(load(changed(16, &u64::MAX.to_le_bytes())), [], "huge");
    // The byte that says whether a full hash follows, of the first entry.
    assert_eq!(load(changed(HEADER + 32, &[2])), [], "flag");
}

#[test]
fn a_file_above_the_limit_is_not_read() {
    let (_folder, saved) = temporary();
    saved.save(VOLUME, &[]).unwrap();
    // Right in every way but its size.
    let count = LIMIT / WITHOUT_FULL + 1;
    let mut bytes = fs::read(saved_file(&saved)).unwrap();
    bytes.truncate(HEADER);
    bytes[16..24].copy_from_slice(&count.to_le_bytes());
    bytes.resize(HEADER + (count * WITHOUT_FULL) as usize + 4, 0);
    fs::write(saved_file(&saved), sealed(bytes)).unwrap();

    assert_eq!(saved.load(VOLUME), []);
}

#[test]
fn above_the_limit_the_full_hashes_are_kept_first() {
    let (_folder, saved) = temporary();
    let (plain, full) = (900_000_u64, 400_000_u64);
    let prints: Vec<Fingerprint> = (0..plain)
        .map(|id| print(id, false))
        .chain((plain..plain + full).map(|id| print(id, true)))
        .collect();

    saved.save(VOLUME, &prints).unwrap();

    let room = LIMIT - HEADER as u64 - 4 - full * WITH_FULL;
    let kept_plain = room / WITHOUT_FULL;
    let loaded = saved.load(VOLUME);
    assert_eq!(loaded.len() as u64, kept_plain + full);
    assert!(
        loaded.iter().copied().eq((0..kept_plain)
            .map(|id| print(id, false))
            .chain((plain..plain + full).map(|id| print(id, true))))
    );
    let length = fs::metadata(saved_file(&saved)).unwrap().len();
    assert!(length <= LIMIT && length > LIMIT - WITHOUT_FULL);
}

#[test]
fn full_hashes_that_alone_pass_the_limit_leave_out_all_the_others() {
    let (_folder, saved) = temporary();
    let room = LIMIT - HEADER as u64 - 4;
    let kept = room / WITH_FULL;
    let prints: Vec<Fingerprint> = [print(u64::MAX, false)]
        .into_iter()
        .chain((0..kept + 10).map(|id| print(id, true)))
        .collect();

    saved.save(VOLUME, &prints).unwrap();

    let loaded = saved.load(VOLUME);
    assert_eq!(loaded.len() as u64, kept);
    assert!(
        loaded
            .iter()
            .copied()
            .eq((0..kept).map(|id| print(id, true)))
    );
    assert!(fs::metadata(saved_file(&saved)).unwrap().len() <= LIMIT);
}

#[test]
fn a_save_that_fails_keeps_the_old_file_and_leaves_nothing_behind() {
    let (_folder, saved) = temporary();
    saved.save(VOLUME, &some()).unwrap();
    // Held without sharing deletion, so it cannot be replaced.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(saved_file(&saved))
        .unwrap();

    let result = saved.save(VOLUME, &[print(1, false)]);

    drop(held);
    assert!(result.is_err());
    assert_eq!(saved.load(VOLUME), some());
    assert_eq!(files_in(&saved).len(), 1);
}

/// Saves, again if the others kept the file in use for as long as one save waits: on a busy
/// computer that happens to writers that never stop.
fn save_in_turn(saved: &Fingerprints, prints: &[Fingerprint]) {
    const SHARING_VIOLATION: i32 = 32;
    let start = Instant::now();
    while let Err(error) = saved.save(VOLUME, prints) {
        let in_use = error.kind() == ErrorKind::PermissionDenied
            || error.raw_os_error() == Some(SHARING_VIOLATION);
        assert!(
            in_use && start.elapsed() < Duration::from_secs(60),
            "{error}"
        );
    }
}

#[test]
fn saves_at_the_same_time_leave_one_whole_file() {
    let (_folder, saved) = temporary();
    let dir = saved.dir.clone();

    thread::scope(|scope| {
        for writer in 0..4 {
            let dir = dir.clone();
            scope.spawn(move || {
                let saved = Fingerprints { dir };
                for _ in 0..25 {
                    save_in_turn(&saved, &[print(writer, true)]);
                    // Readers meet the writers too.
                    assert_eq!(saved.load(VOLUME).len(), 1);
                }
            });
        }
    });

    assert_eq!(files_in(&saved), [format!("{VOLUME:016x}.unhf")]);
}

#[test]
fn an_old_provisional_file_of_an_interrupted_run_is_removed() {
    let (_folder, saved) = temporary();
    saved.save(VOLUME, &some()).unwrap();
    let left = saved.dir.join(format!("{VOLUME:016x}.unhf.12-34-0.tmp"));
    fs::write(&left, "half").unwrap();
    let file = OpenOptions::new().write(true).open(&left).unwrap();
    let two_days_ago = std::time::SystemTime::now() - Duration::from_secs(48 * 60 * 60);
    file.set_modified(two_days_ago).unwrap();
    drop(file);
    assert_eq!(saved.load(VOLUME), some());

    saved.save(VOLUME, &some()).unwrap();

    assert_eq!(files_in(&saved), [format!("{VOLUME:016x}.unhf")]);
}

#[test]
fn the_folder_of_the_user_is_under_local_app_data() {
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap());

    // Only asks where it is: nothing is read or written there.
    let dir = Fingerprints::for_user().unwrap().dir;

    assert_eq!(dir, local.join("Gigasift").join("fingerprints"));
}
