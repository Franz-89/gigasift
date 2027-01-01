mod common;

use std::fs::{self, OpenOptions};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use common::{Answer, Fake, PLAIN};
use gigasift_archive::{ErrorKind, Estimate, Facts, Survey, estimate, estimate_without, survey};
use gigasift_core::scan::Progress;
use tempfile::TempDir;
use zip::write::FullFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn folder() -> (TempDir, PathBuf) {
    let temp = TempDir::new().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    (temp, data)
}

fn surveyed(folder: &Path) -> Survey {
    survey(folder, &Fake::default(), &Progress::default()).unwrap()
}

fn estimated(survey: &Survey) -> Estimate {
    estimate(survey, &Progress::default()).unwrap()
}

fn text(length: usize) -> Vec<u8> {
    let line = "The quick brown fox jumps over the lazy dog, again and again.\n";
    line.bytes().cycle().take(length).collect()
}

/// Bytes that do not compress, the same on every run.
fn noise(length: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

/// The size of the archive the writer's library really produces.
fn zipped(survey: &Survey) -> u64 {
    let mut options = FullFileOptions::default().compression_method(CompressionMethod::Deflated);
    // The extended timestamp every entry gets: a flag byte and the UTC time.
    options
        .add_extra_field(0x5455, vec![1, 0, 0, 0, 0].into_boxed_slice(), false)
        .unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for entry in survey.entries() {
        if entry.is_dir() {
            zip.add_directory(entry.archive_name(), options.clone())
                .unwrap();
        } else {
            zip.start_file(entry.archive_name(), options.clone())
                .unwrap();
            zip.write_all(&fs::read(survey.path(entry)).unwrap())
                .unwrap();
        }
    }
    zip.finish().unwrap().into_inner().len() as u64
}

fn assert_close(estimate: &Estimate, real: u64) {
    let difference = estimate.archive_bytes.abs_diff(real);
    assert!(difference * 10 <= real, "{estimate:?}, real {real}");
}

#[test]
fn text_saves_a_lot() {
    let (_temp, data) = folder();
    fs::write(data.join("a.txt"), text(300_000)).unwrap();
    let survey = surveyed(&data);
    let progress = Progress::default();

    let found = estimate(&survey, &progress).unwrap();

    assert_eq!(
        (found.original_bytes, found.sampled_bytes),
        (300_000, 300_000)
    );
    assert_eq!(progress.bytes_done(), 300_000);
    assert_eq!(progress.bytes_total(), 300_000);
    assert!(found.saving() > 280_000, "{found:?}");
    assert_close(&found, zipped(&survey));
}

#[test]
fn noise_saves_nothing() {
    let (_temp, data) = folder();
    fs::write(data.join("a.bin"), noise(500_000, 1)).unwrap();

    let found = estimated(&surveyed(&data));

    assert_eq!(found.saving(), 0);
    assert!(found.archive_bytes >= 500_000 && found.archive_bytes < 501_000);
}

#[test]
fn a_mix_is_close_to_the_real_archive() {
    let (_temp, data) = folder();
    fs::create_dir(data.join("empty")).unwrap();
    fs::write(data.join("a.txt"), text(400_000)).unwrap();
    fs::write(data.join("b.bin"), noise(300_000, 2)).unwrap();
    fs::write(data.join("c"), "").unwrap();
    let survey = surveyed(&data);

    let found = estimated(&survey);

    assert!(found.saving() > 300_000 && found.saving() < 400_000);
    assert_close(&found, zipped(&survey));
}

#[test]
fn sampled_files_stay_close_to_the_real_archive() {
    let (_temp, data) = folder();
    for number in 0..900_u64 {
        let contents = if number % 3 == 0 {
            noise(3_000, number)
        } else {
            text(2_000)
        };
        fs::write(data.join(format!("{number:04}")), contents).unwrap();
    }
    let survey = surveyed(&data);

    let found = estimated(&survey);

    assert!(found.sampled_bytes < found.original_bytes);
    assert_close(&found, zipped(&survey));
    assert_eq!(found, estimated(&survey));
}

#[test]
fn at_most_256_files_are_read() {
    let (_temp, data) = folder();
    for number in 0..600 {
        fs::write(data.join(format!("{number:03}")), "0123456789").unwrap();
    }
    let found = estimated(&surveyed(&data));
    // Two neighbouring intervals can pick the same file, which is then read once.
    assert!((2_000..=2_560).contains(&found.sampled_bytes), "{found:?}");
}

#[test]
fn tiny_files_cost_more_than_they_save() {
    let (_temp, data) = folder();
    for number in 0..100 {
        fs::write(data.join(format!("{number:02}")), "abc").unwrap();
    }
    let survey = surveyed(&data);

    let found = estimated(&survey);

    assert_eq!(found.saving(), 0);
    assert_close(&found, zipped(&survey));
}

#[test]
fn an_empty_folder_is_only_the_archive_itself() {
    let (_temp, data) = folder();
    let survey = surveyed(&data);
    let found = estimated(&survey);
    assert_eq!((found.original_bytes, found.sampled_bytes), (0, 0));
    assert_eq!(found.saving(), 0);
    assert!(found.archive_bytes > 0 && found.archive_bytes < 200);
}

#[test]
fn a_file_that_changed_or_vanished_fails_with_its_path() {
    for vanish in [false, true] {
        let (_temp, data) = folder();
        let path = data.join("a");
        fs::write(&path, "before").unwrap();
        let survey = surveyed(&data);
        if vanish {
            fs::remove_file(&path).unwrap();
        } else {
            let mut file = OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(b" and after").unwrap();
        }

        let error = estimate(&survey, &Progress::default()).unwrap_err();

        assert!(matches!(error.kind, ErrorKind::Changed(found) if found == path));
    }
}

#[test]
fn stops_when_cancelled() {
    let (_temp, data) = folder();
    fs::write(data.join("a"), "x").unwrap();
    let survey = surveyed(&data);
    let progress = Progress::default();
    progress.cancel();

    let error = estimate(&survey, &progress).unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Cancelled));
    assert_eq!(progress.bytes_done(), 0);
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_fails_with_its_path() {
    use std::os::unix::fs::PermissionsExt;

    let (_temp, data) = folder();
    let path = data.join("secret");
    fs::write(&path, "x").unwrap();
    let survey = surveyed(&data);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();

    let error = estimate(&survey, &Progress::default()).unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Io { path: found, .. } if found == path));
}

#[cfg(windows)]
#[test]
fn a_file_being_written_is_in_use() {
    let (_temp, data) = folder();
    let path = data.join("a");
    fs::write(&path, "x").unwrap();
    let survey = surveyed(&data);
    let _writer = OpenOptions::new().write(true).open(&path).unwrap();

    let error = estimate(&survey, &Progress::default()).unwrap_err();

    assert!(matches!(error.kind, ErrorKind::InUse(found) if found == path));
}

fn without(folder: &Path, left_out: &[PathBuf]) -> Result<Estimate, ErrorKind> {
    estimate_without(folder, left_out, &Fake::default(), &Progress::default()).map_err(|e| e.kind)
}

#[test]
fn left_out_folders_do_not_matter_at_all() {
    let (_temp, data) = folder();
    fs::create_dir(data.join("kept")).unwrap();
    fs::write(data.join("kept/a.txt"), text(100_000)).unwrap();
    let alone = estimated(&surveyed(&data));
    let cache = data.join("kept/cache");
    fs::create_dir_all(cache.join("deep")).unwrap();
    fs::write(cache.join("deep/noise"), noise(50_000, 4)).unwrap();
    fs::write(cache.join("locked"), "x").unwrap();
    // It would be refused, if it were looked at.
    let encrypted = Facts {
        encrypted: true,
        ..PLAIN
    };
    let platform = Fake::new("locked", Answer::Facts(encrypted));
    let progress = Progress::default();

    let found = estimate_without(&data, std::slice::from_ref(&cache), &platform, &progress);

    assert_eq!(found.unwrap(), alone);
    assert_eq!(progress.items(), 3);
    assert_eq!(progress.bytes_done(), 100_000);
}

#[cfg(unix)]
#[test]
fn a_link_in_a_left_out_folder_is_not_refused() {
    let (_temp, data) = folder();
    let cache = data.join("cache");
    fs::create_dir(&cache).unwrap();
    std::os::unix::fs::symlink("nowhere", cache.join("link")).unwrap();

    assert!(without(&data, &[cache]).is_ok());
}

#[test]
fn leaving_nothing_out_is_the_plain_estimate() {
    let (_temp, data) = folder();
    fs::write(data.join("a"), text(1_000)).unwrap();
    assert_eq!(without(&data, &[]).unwrap(), estimated(&surveyed(&data)));
}

#[test]
fn what_cannot_be_left_out_is_an_error() {
    let (temp, data) = folder();
    fs::create_dir_all(data.join("a/b")).unwrap();
    fs::write(data.join("file"), "x").unwrap();
    let invalid = [
        vec![data.clone()],
        vec![temp.path().to_owned()],
        vec![temp.path().join("elsewhere")],
        vec![PathBuf::from("a")],
        vec![data.join("a/../a")],
        vec![data.join("file")],
        // One inside the other would never be met.
        vec![data.join("a"), data.join("a/b")],
    ];
    for left_out in invalid {
        let found = without(&data, &left_out);
        assert!(
            matches!(&found, Err(ErrorKind::Io { source, .. })
                if source.kind() == std::io::ErrorKind::InvalidInput),
            "{left_out:?}: {found:?}"
        );
    }
    let missing = data.join("a/missing");
    let found = without(&data, std::slice::from_ref(&missing));
    assert!(matches!(found, Err(ErrorKind::Changed(path)) if path == missing));
}
