mod common;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{Answer, Fake, PLAIN};
use gigasift_archive::{
    Archive, Entry, Error, ErrorKind, Facts, Options, Platform, Survey, check_unchanged, create,
    estimate, survey,
};
use gigasift_core::scan::Progress;
use tempfile::TempDir;
use zip::extra_fields::ExtraField;
use zip::{DateTime, ZipArchive};

fn folder() -> (TempDir, PathBuf) {
    let temp = TempDir::new().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    (temp, data)
}

fn surveyed(folder: &Path) -> Survey {
    survey(folder, &Fake::default(), &Progress::default()).unwrap()
}

fn archive(survey: &Survey, options: &Options, platform: &Fake) -> Result<Archive, Error> {
    let expected = estimate(survey, &Progress::default()).unwrap();
    create(survey, &expected, options, platform, &Progress::default())
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn set_modified(path: &Path, time: SystemTime) {
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

/// Every entry of the archive holds what the folder holds.
fn assert_round_trip(survey: &Survey, path: &Path) {
    let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
    assert_eq!(zip.len(), survey.entries().len());
    for (index, entry) in survey.entries().iter().enumerate() {
        let mut found = zip.by_index(index).unwrap();
        assert_eq!(found.name_raw(), entry.archive_name().as_bytes());
        let mut contents = Vec::new();
        found.read_to_end(&mut contents).unwrap();
        if entry.is_dir() {
            assert!(contents.is_empty());
        } else {
            assert_eq!(contents, fs::read(survey.path(entry)).unwrap());
        }
        let seconds = match entry.modified().duration_since(UNIX_EPOCH) {
            Ok(after) => after.as_secs() as i64,
            Err(before) => -(before.duration().as_secs_f64().ceil() as i64),
        };
        let stored = found.extra_data_fields().find_map(|field| match field {
            ExtraField::ExtendedTimestamp(times) => times.mod_time(),
            _ => None,
        });
        assert_eq!(stored.map(|time| i64::from(time as i32)), Some(seconds));
    }
}

#[test]
fn archives_the_folder_beside_itself() {
    let (temp, data) = folder();
    fs::create_dir_all(data.join("Città/vuota")).unwrap();
    fs::write(data.join("Città/日本語.txt"), "ciao ".repeat(100_000)).unwrap();
    fs::write(data.join("empty"), "").unwrap();
    fs::write(data.join("old"), "old").unwrap();
    set_modified(
        &data.join("old"),
        UNIX_EPOCH - Duration::from_millis(86_400_500),
    );
    let survey = surveyed(&data);
    let progress = Progress::default();
    let expected = estimate(&survey, &Progress::default()).unwrap();

    let made = create(
        &survey,
        &expected,
        &Options::default(),
        &Fake::default(),
        &progress,
    )
    .unwrap();

    assert_eq!(made.path, temp.path().join("data.zip"));
    assert_eq!(made.bytes, fs::metadata(&made.path).unwrap().len());
    assert_eq!((made.files, made.directories), (3, 3));
    assert_eq!(progress.items(), 0);
    assert_eq!(names_in(temp.path()), ["data", "data.zip"]);
    assert_eq!(progress.bytes_total(), 2 * survey.bytes());
    assert_eq!(progress.bytes_done(), progress.bytes_total());
    assert_round_trip(&survey, &made.path);
    unzip_accepts(&made.path);
}

/// Another program's opinion, where there is one.
fn unzip_accepts(path: &Path) {
    let unzip = Path::new("/usr/bin/unzip");
    if unzip.exists() {
        let status = std::process::Command::new(unzip)
            .arg("-tqq")
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn stores_local_time_in_the_standard_field() {
    let (_temp, data) = folder();
    // 2001-02-03 04:05:07 UTC and a moment before the format begins.
    for (name, seconds) in [("odd", 981_173_107), ("ancient", 1_000)] {
        fs::write(data.join(name), "x").unwrap();
        set_modified(&data.join(name), UNIX_EPOCH + Duration::from_secs(seconds));
    }
    let survey = surveyed(&data);
    let platform = Fake {
        offset: 3600,
        ..Fake::default()
    };

    let made = archive(&survey, &Options::default(), &platform).unwrap();

    let mut zip = ZipArchive::new(File::open(&made.path).unwrap()).unwrap();
    let mut date = |name| zip.by_name(name).unwrap().last_modified().unwrap();
    assert_eq!(
        date("data/odd"),
        DateTime::from_date_and_time(2001, 2, 3, 5, 5, 6).unwrap()
    );
    assert_eq!(
        date("data/ancient"),
        DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap()
    );
}

#[test]
fn takes_the_name_the_caller_chose() {
    let (temp, data) = folder();
    let survey = surveyed(&data);
    let named = |name: &str| Options {
        name: Some(name.into()),
        ..Options::default()
    };

    let made = archive(&survey, &named("other (2).ZIP"), &Fake::default()).unwrap();
    assert_eq!(made.path, temp.path().join("other (2).ZIP"));

    for name in [
        "", ".zip", "a", "a.rar", "../a.zip", "a/b.zip", "a\\b.zip", "nul.zip", "è",
    ] {
        let error = archive(&survey, &named(name), &Fake::default()).unwrap_err();
        assert!(
            matches!(&error.kind, ErrorKind::Io { source, .. }
                if source.kind() == std::io::ErrorKind::InvalidInput),
            "{name:?}: {error}"
        );
    }
    assert_eq!(names_in(temp.path()), ["data", "other (2).ZIP"]);
}

#[test]
fn never_takes_a_name_in_use() {
    let (temp, data) = folder();
    let survey = surveyed(&data);
    let taken = temp.path().join("data.zip");
    fs::write(&taken, "mine").unwrap();
    for _ in 0..2 {
        let error = archive(&survey, &Options::default(), &Fake::default()).unwrap_err();
        assert!(matches!(error.kind, ErrorKind::Exists(path) if path == taken));
    }
    assert_eq!(fs::read(&taken).unwrap(), b"mine");
    fs::remove_file(&taken).unwrap();
    fs::create_dir(&taken).unwrap();
    let error = archive(&survey, &Options::default(), &Fake::default()).unwrap_err();
    assert!(matches!(error.kind, ErrorKind::Exists(_)));
}

#[test]
fn asks_for_room_before_writing() {
    let (temp, data) = folder();
    fs::write(data.join("a"), "x").unwrap();
    let survey = surveyed(&data);
    let platform = Fake {
        free: Some(1_000),
        ..Fake::default()
    };
    let options = Options {
        keep_free: 900,
        ..Options::default()
    };

    let error = archive(&survey, &options, &platform).unwrap_err();

    assert!(
        matches!(error.kind, ErrorKind::NoSpace { needed, free: 1_000 } if needed > 1_000),
        "{error}"
    );
    assert_eq!(names_in(temp.path()), ["data"]);
    assert_eq!(Options::default().keep_free, 512 << 20);
}

#[test]
fn a_new_refusal_at_the_second_look_is_a_change() {
    let (temp, data) = folder();
    let file = data.join("a");
    fs::write(&file, "x").unwrap();
    let survey = surveyed(&data);
    let facts = Facts {
        encrypted: true,
        ..PLAIN
    };

    let error = archive(
        &survey,
        &Options::default(),
        &Fake::new("a", Answer::Facts(facts)),
    )
    .unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Changed(path) if path == file));
    assert_eq!(names_in(temp.path()), ["data"]);
}

#[test]
fn cancelled_before_it_starts_writes_nothing() {
    let (temp, data) = folder();
    let survey = surveyed(&data);
    let expected = estimate(&survey, &Progress::default()).unwrap();
    let progress = Progress::default();
    progress.cancel();

    let error = create(
        &survey,
        &expected,
        &Options::default(),
        &Fake::default(),
        &progress,
    )
    .unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Cancelled));
    assert_eq!(names_in(temp.path()), ["data"]);
}

#[test]
fn the_folder_can_be_looked_at_again_before_the_originals_go() {
    let (_temp, data) = folder();
    let file = data.join("a");
    fs::write(&file, "x").unwrap();
    let survey = surveyed(&data);
    archive(&survey, &Options::default(), &Fake::default()).unwrap();
    let progress = Progress::default();

    check_unchanged(&survey, &Fake::default(), &progress).unwrap();
    fs::write(&file, "new contents").unwrap();
    let error = check_unchanged(&survey, &Fake::default(), &progress).unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Changed(path) if path == file));
    assert_eq!(progress.items(), 0);
    progress.cancel();
    let error = check_unchanged(&survey, &Fake::default(), &progress).unwrap_err();
    assert!(matches!(error.kind, ErrorKind::Cancelled));
}

#[test]
fn archives_paths_longer_than_260_characters() {
    let (_temp, data) = folder();
    let mut deepest = data.clone();
    for _ in 0..6 {
        deepest.push("a".repeat(60));
    }
    fs::create_dir_all(&deepest).unwrap();
    fs::write(deepest.join("leaf"), "deep").unwrap();
    let survey = surveyed(&data);

    let made = archive(&survey, &Options::default(), &Fake::default()).unwrap();

    assert_round_trip(&survey, &made.path);
}

#[cfg(windows)]
#[test]
fn a_file_being_written_is_in_use() {
    let (temp, data) = folder();
    let path = data.join("a");
    fs::write(&path, "x").unwrap();
    let survey = surveyed(&data);
    let expected = estimate(&survey, &Progress::default()).unwrap();
    let _writer = OpenOptions::new().write(true).open(&path).unwrap();

    let error = create(
        &survey,
        &expected,
        &Options::default(),
        &Fake::default(),
        &Progress::default(),
    )
    .unwrap_err();

    assert!(matches!(error.kind, ErrorKind::InUse(found) if found == path));
    assert_eq!(names_in(temp.path()), ["data"]);
}

fn timed(survey: &Survey) -> Archive {
    let start = Instant::now();
    let made = archive(survey, &Options::default(), &Fake::default()).unwrap();
    println!("created and verified in {:?}", start.elapsed());
    unzip_accepts(&made.path);
    made
}

#[test]
#[ignore = "4 GiB: cargo test --release -p gigasift-archive --test create -- --ignored --nocapture"]
fn archives_a_file_over_4_gib() {
    let (_temp, data) = folder();
    let size = (4 << 30) + 4096;
    let mut file = File::create(data.join("big")).unwrap();
    file.set_len(size).unwrap();
    // Something to find at the far end.
    file.seek(SeekFrom::Start(size - 3)).unwrap();
    file.write_all(b"end").unwrap();
    drop(file);

    let made = timed(&surveyed(&data));

    let mut zip = ZipArchive::new(File::open(&made.path).unwrap()).unwrap();
    assert_eq!(zip.by_name("data/big").unwrap().size(), size);
}

#[test]
#[ignore = "70,000 files: cargo test --release -p gigasift-archive --test create -- --ignored --nocapture"]
fn archives_more_than_65_535_entries() {
    let (_temp, data) = folder();
    for number in 0..70_000 {
        fs::write(data.join(format!("{number:05}")), "entry").unwrap();
    }

    let made = timed(&surveyed(&data));

    let zip = ZipArchive::new(File::open(&made.path).unwrap()).unwrap();
    assert_eq!(zip.len(), 70_001);
}

/// A platform that hands out another file to check the archive through.
struct Handing<'a>(Fake<'a>, PathBuf);

impl Platform for Handing<'_> {
    fn facts(&self, path: &Path, metadata: &fs::Metadata) -> io::Result<Facts> {
        self.0.facts(path, metadata)
    }

    fn free_space(&self, folder: &Path) -> io::Result<u64> {
        self.0.free_space(folder)
    }

    fn utc_offset(&self, unix_seconds: i64) -> i32 {
        self.0.utc_offset(unix_seconds)
    }

    fn written(&self, _: &Path, _: File) -> File {
        File::open(&self.1).unwrap()
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        self.0.rename_new(file, from, to)
    }

    fn remove(&self, _: &File, path: &Path) -> io::Result<()> {
        // What it hands out is not the file it is asked about.
        fs::remove_file(path)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        self.0.lasting_id(file)
    }
}

#[test]
fn the_archive_is_checked_through_the_handle_the_platform_gives() {
    let (temp, data) = folder();
    fs::write(data.join("file"), "text").unwrap();
    let other = temp.path().join("other");
    fs::write(&other, "not an archive").unwrap();
    let survey = surveyed(&data);
    let expected = estimate(&survey, &Progress::default()).unwrap();

    let error = create(
        &survey,
        &expected,
        &Options::default(),
        &Handing(Fake::default(), other),
        &Progress::default(),
    )
    .unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Corrupt(_)), "{error}");
    assert_eq!(names_in(temp.path()), ["data", "other"]);
}

/// A platform that puts another file at the temporary name, hands out the one written, and
/// notes what is in the one that is to get its name.
struct Swapping<'a>(Fake<'a>, Mutex<Vec<u8>>);

impl Platform for Swapping<'_> {
    fn facts(&self, path: &Path, metadata: &fs::Metadata) -> io::Result<Facts> {
        self.0.facts(path, metadata)
    }

    fn free_space(&self, folder: &Path) -> io::Result<u64> {
        self.0.free_space(folder)
    }

    fn utc_offset(&self, unix_seconds: i64) -> i32 {
        self.0.utc_offset(unix_seconds)
    }

    fn written(&self, temporary: &Path, _: File) -> File {
        let aside = temporary.with_extension("aside");
        fs::rename(temporary, &aside).unwrap();
        fs::write(temporary, "other").unwrap();
        File::open(aside).unwrap()
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        let mut file = file;
        file.rewind()?;
        file.read_to_end(&mut self.1.lock().unwrap())?;
        assert_eq!(fs::read(from)?, b"other", "{to:?}");
        Err(io::ErrorKind::Unsupported.into())
    }

    fn remove(&self, file: &File, path: &Path) -> io::Result<()> {
        self.0.remove(file, path)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        self.0.lasting_id(file)
    }
}

#[test]
fn what_gets_the_name_is_what_was_checked_through_the_handle() {
    let (_temp, data) = folder();
    fs::write(data.join("file"), "text").unwrap();
    let survey = surveyed(&data);
    let expected = estimate(&survey, &Progress::default()).unwrap();

    let platform = Swapping(Fake::default(), Mutex::default());
    let error = create(
        &survey,
        &expected,
        &Options::default(),
        &platform,
        &Progress::default(),
    )
    .unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Io { .. }), "{error}");
    let named = platform.1.into_inner().unwrap();
    assert!(named.starts_with(b"PK"), "{named:?}");
}

/// A platform where the number of a file is its size.
struct Numbering<'a>(Fake<'a>);

impl Platform for Numbering<'_> {
    fn facts(&self, path: &Path, metadata: &fs::Metadata) -> io::Result<Facts> {
        self.0.facts(path, metadata)
    }

    fn free_space(&self, folder: &Path) -> io::Result<u64> {
        self.0.free_space(folder)
    }

    fn utc_offset(&self, unix_seconds: i64) -> i32 {
        self.0.utc_offset(unix_seconds)
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        self.0.rename_new(file, from, to)
    }

    fn remove(&self, file: &File, path: &Path) -> io::Result<()> {
        self.0.remove(file, path)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        file.metadata().ok().map(|metadata| metadata.len())
    }
}

#[test]
fn the_archive_says_which_file_each_content_is_from() {
    let (_temp, data) = folder();
    fs::create_dir(data.join("b")).unwrap();
    fs::write(data.join("a"), "one").unwrap();
    fs::write(data.join("b").join("c"), "three").unwrap();
    fs::write(data.join("d"), "").unwrap();
    let survey = surveyed(&data);
    let expected = estimate(&survey, &Progress::default()).unwrap();

    let made = create(
        &survey,
        &expected,
        &Options::default(),
        &Numbering(Fake::default()),
        &Progress::default(),
    )
    .unwrap();

    let entries = survey.entries().iter();
    let ids: Vec<_> = entries.map(Entry::archive_name).zip(made.ids).collect();
    assert_eq!(
        ids,
        [
            ("data/", None),
            ("data/a", Some(3)),
            ("data/b/", None),
            ("data/b/c", Some(5)),
            ("data/d", Some(0)),
        ]
    );
}
