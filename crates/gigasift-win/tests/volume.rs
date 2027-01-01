#![cfg(windows)]

use std::env;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use gigasift_core::scan::ScanError;
use gigasift_win::volume::{
    DriveKind, Volume, is_elevated, list_volumes, survey_volumes, used_space, volume_of,
};

fn system_root() -> String {
    format!("{}\\", env::var("SystemDrive").unwrap().to_uppercase())
}

fn resolve(path: impl AsRef<Path>) -> Volume {
    let path = path.as_ref();
    volume_of(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn volume_of_temp_dir_matches_list_volumes() {
    let volume = resolve(env::temp_dir());
    let listed = list_volumes()
        .into_iter()
        .find(|listed| listed.root == volume.root)
        .expect("the volume of the temporary folder is listed");

    assert_eq!(listed.volume_id, volume.volume_id);
    assert_eq!(listed.label, volume.label);
    assert_eq!(listed.file_system, volume.file_system);
    assert_eq!(listed.total, volume.total);
    assert_eq!(listed.kind, volume.kind);
    assert_eq!(listed.rotational, volume.rotational);
    assert!(volume.total > 0);
    assert!(volume.free <= volume.total);
}

#[test]
fn ntfs_volume_id_is_the_full_serial_number() {
    let volume = resolve(system_root());

    assert_eq!(volume.file_system, "NTFS");
    assert!(
        volume.volume_id > u64::from(u32::MAX),
        "{:x}",
        volume.volume_id
    );
}

#[test]
fn volume_ids_do_not_change_between_listings() {
    let ids = || -> Vec<(String, u64)> {
        list_volumes()
            .into_iter()
            .filter(|volume| volume.kind == DriveKind::Fixed)
            .map(|volume| (volume.root, volume.volume_id))
            .collect()
    };

    let first = ids();
    assert!(first.iter().any(|(root, _)| *root == system_root()));
    assert_eq!(first, ids());
}

#[test]
fn every_spelling_of_a_local_path_gives_the_same_root() {
    let root = system_root();
    let drive = &root[..2];

    for path in [
        drive.to_string(),
        drive.to_lowercase(),
        format!("{}\\Windows", drive.to_lowercase()),
        format!("\\\\?\\{root}Windows"),
        format!("{root}gigasift no such folder\\x"),
        // Well over the 260 characters of the old limit.
        format!("{root}{}", "gigasift long folder name\\".repeat(40)),
    ] {
        assert_eq!(resolve(&path).root, root, "{path}");
    }
}

#[test]
fn a_relative_path_is_on_the_volume_of_the_current_folder() {
    let current = env::current_dir().unwrap();
    let drive = current.to_str().unwrap()[..2].to_uppercase();

    assert_eq!(resolve(".").root, format!("{drive}\\"));
}

#[test]
fn survey_lists_the_same_volumes_and_reports_none_of_them_as_left_out() {
    let survey = survey_volumes();

    assert!(
        survey
            .volumes
            .iter()
            .any(|volume| volume.root == system_root())
    );
    for skipped in &survey.skipped {
        assert!(
            !survey
                .volumes
                .iter()
                .any(|volume| volume.root == skipped.root),
            "{}",
            skipped.root
        );
    }
}

#[test]
fn missing_drive_is_not_found() {
    let listed = list_volumes();
    let letter = ('D'..='Z')
        .rev()
        .find(|letter| {
            let root = format!("{letter}:\\");
            // A locked drive is there too, but fails in another way.
            std::fs::metadata(&root).is_err_and(|error| error.kind() == ErrorKind::NotFound)
                && !listed.iter().any(|volume| volume.root == root)
        })
        .expect("a free drive letter");

    let result = volume_of(&PathBuf::from(format!("{letter}:\\folder")));

    assert!(matches!(result, Err(ScanError::NotFound)));
}

#[test]
fn missing_share_is_not_found() {
    let result = volume_of(Path::new(r"\\localhost\gigasift-no-such-share\folder"));

    assert!(matches!(result, Err(ScanError::NotFound)));
}

#[test]
fn share_path_resolves_to_the_share() {
    let letter = &system_root()[..1];
    let share = format!(r"\\localhost\{letter}$");
    // Administrative shares are closed to unelevated users on a normal setup.
    if std::fs::metadata(format!(r"{share}\Windows")).is_err() {
        eprintln!("skipped: {share} is not accessible");
        return;
    }

    for path in [
        format!(r"{share}\Windows"),
        format!(r"\\?\UNC\localhost\{letter}$\Windows"),
    ] {
        let volume = resolve(&path);
        assert_eq!(volume.root, format!(r"{share}\"), "{path}");
        assert_eq!(volume.kind, DriveKind::Network, "{path}");
        assert_eq!(volume.rotational, None, "{path}");
    }
}

#[test]
fn elevation_matches_the_integrity_level_of_the_process() {
    let whoami = Path::new(&env::var("SystemRoot").unwrap()).join(r"System32\whoami.exe");
    let output = Command::new(whoami).arg("/groups").output().unwrap();
    assert!(output.status.success());
    let groups = String::from_utf8_lossy(&output.stdout);
    // High integrity, or the system account.
    let elevated = ["S-1-16-12288", "S-1-16-16384"]
        .iter()
        .any(|level| groups.contains(level));

    assert_eq!(is_elevated(), elevated);
}

#[test]
fn used_space_of_a_volume_without_quotas_is_total_less_free() {
    let volume = volume_of(&std::env::temp_dir()).unwrap();

    let used = used_space(&volume);

    // Other programs write meanwhile.
    let seen = volume.total - volume.free;
    assert!(used.abs_diff(seen) < 1 << 30, "{used} and {seen}");
}
