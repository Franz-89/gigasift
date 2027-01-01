//! Failures injected at chosen moments. After each one the originals are as they
//! were and no temporary file is left.

use std::cell::Cell;
use std::fs::{self, Metadata};
use std::io::Read;
use std::rc::Rc;
use std::sync::Mutex;

use tempfile::TempDir;
use zip::ZipArchive;

use super::*;
use crate::estimate::estimate;
use crate::platform::Facts;
use crate::recheck::first_difference;
use crate::survey::survey;
use crate::testing::Plain;

/// Longer than one read buffer, and not very compressible.
fn original() -> Vec<u8> {
    let mut state = 1_u64;
    (0..400_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

struct Case {
    temp: TempDir,
    survey: Survey,
    estimate: Estimate,
}

impl Case {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let data = temp.path().join("data");
        fs::create_dir(&data).unwrap();
        fs::write(data.join("big"), original()).unwrap();
        fs::write(data.join("small"), "small").unwrap();
        let survey = survey(&data, &Plain, &Progress::default()).unwrap();
        let estimate = estimate(&survey, &Progress::default()).unwrap();
        Self {
            temp,
            survey,
            estimate,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn run(
        &self,
        platform: &dyn Platform,
        progress: &Progress,
        hooks: &dyn Hooks,
    ) -> Result<Archive, Error> {
        let options = Options {
            keep_free: 100,
            ..Options::default()
        };
        create_with(
            &self.survey,
            &self.estimate,
            &options,
            platform,
            progress,
            hooks,
        )
    }

    fn fail(&self, hooks: &dyn Hooks) -> ErrorKind {
        self.fail_on(&Plain, &Progress::default(), hooks)
    }

    fn fail_on(
        &self,
        platform: &dyn Platform,
        progress: &Progress,
        hooks: &dyn Hooks,
    ) -> ErrorKind {
        let error = self.run(platform, progress, hooks).unwrap_err();
        assert_eq!(error.leftover, None);
        error.kind
    }

    fn assert_nothing_left(&self) {
        assert_eq!(self.names(), ["data"]);
    }

    fn assert_originals(&self) {
        assert_eq!(fs::read(self.path("data/big")).unwrap(), original());
        assert_eq!(fs::read(self.path("data/small")).unwrap(), b"small");
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

/// Runs an action on the archive when the given stage is reached.
struct At<F: Fn(&File)>(Stage, F);

impl<F: Fn(&File)> Hooks for At<F> {
    fn reached(&self, stage: Stage, temporary: &File) {
        if stage == self.0 {
            (self.1)(temporary);
        }
    }
}

/// A volume with room for `room` bytes, which may also fail to sync.
struct Full {
    room: u64,
    sync: bool,
    written: Rc<Cell<u64>>,
}

impl Full {
    fn after(room: u64) -> Self {
        Self {
            room,
            sync: true,
            written: Rc::default(),
        }
    }
}

struct FullFile {
    file: File,
    room: u64,
    sync: bool,
    written: Rc<Cell<u64>>,
}

impl Write for FullFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.written.get() + buffer.len() as u64 > self.room {
            return Err(io::ErrorKind::StorageFull.into());
        }
        let count = self.file.write(buffer)?;
        self.written.set(self.written.get() + count as u64);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for FullFile {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

impl Output for FullFile {
    fn sync(&mut self) -> io::Result<()> {
        if self.sync {
            self.file.sync_all()
        } else {
            Err(io::ErrorKind::QuotaExceeded.into())
        }
    }
}

impl Hooks for Full {
    fn output(&self, file: File) -> Box<dyn Output> {
        Box::new(FullFile {
            file,
            room: self.room,
            sync: self.sync,
            written: Rc::clone(&self.written),
        })
    }
}

#[test]
fn a_full_disk_at_any_point_leaves_nothing() {
    let case = Case::new();
    let whole = Full::after(u64::MAX);
    case.run(&Plain, &Progress::default(), &whole).unwrap();
    let total = whole.written.get();
    fs::remove_file(case.path("data.zip")).unwrap();

    // Headers, data, the central directory and its end.
    for room in [0, 40, total / 2, total - 200, total - 10, total - 1] {
        let kind = case.fail(&Full::after(room));
        assert!(matches!(kind, ErrorKind::DiskFull), "{room}: {kind:?}");
        case.assert_nothing_left();
    }
    let unsynced = Full {
        sync: false,
        ..Full::after(u64::MAX)
    };
    assert!(matches!(case.fail(&unsynced), ErrorKind::DiskFull));
    case.assert_nothing_left();
    case.assert_originals();
}

/// Looks at the free space after every write, so the platform is asked often.
struct Often;

impl Hooks for Often {
    fn space_interval(&self) -> u64 {
        1
    }
}

/// Calls the action at the `at`th question about free space, or at each one.
struct Asked<F: Fn() -> u64 + Sync> {
    at: u64,
    count: Mutex<u64>,
    action: F,
}

impl<F: Fn() -> u64 + Sync> Asked<F> {
    #[cfg(unix)]
    fn every(action: F) -> Self {
        Self::new(0, action)
    }

    fn new(at: u64, action: F) -> Self {
        Self {
            at,
            count: Mutex::new(0),
            action,
        }
    }
}

impl<F: Fn() -> u64 + Sync> Platform for Asked<F> {
    fn facts(&self, path: &Path, metadata: &Metadata) -> io::Result<Facts> {
        Plain.facts(path, metadata)
    }

    fn free_space(&self, _: &Path) -> io::Result<u64> {
        let mut count = self.count.lock().unwrap();
        *count += 1;
        if *count == self.at || self.at == 0 {
            Ok((self.action)())
        } else {
            Ok(u64::MAX)
        }
    }

    fn utc_offset(&self, _: i64) -> i32 {
        0
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        Plain.rename_new(file, from, to)
    }

    fn remove(&self, file: &File, path: &Path) -> io::Result<()> {
        Plain.remove(file, path)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        Plain.lasting_id(file)
    }
}

#[test]
fn stops_when_the_free_space_runs_low_in_any_phase() {
    let case = Case::new();
    let platform = Asked::new(u64::MAX, || 0);
    case.run(&platform, &Progress::default(), &Often).unwrap();
    // One question before writing, then one for every write: headers and the
    // central directory too.
    let questions = *platform.count.lock().unwrap();
    assert!(questions > 10, "{questions}");
    fs::remove_file(case.path("data.zip")).unwrap();

    for at in 2..=questions {
        let platform = Asked::new(at, || 99);

        let kind = case.fail_on(&platform, &Progress::default(), &Often);

        assert!(
            matches!(
                kind,
                ErrorKind::NoSpace {
                    needed: 100,
                    free: 99
                }
            ),
            "{at}: {kind:?}"
        );
        case.assert_nothing_left();
    }
    case.assert_originals();
}

#[test]
fn a_file_altered_before_it_is_compressed_stops_the_archive() {
    let case = Case::new();
    let small = case.path("data/small");
    let platform = Asked::new(1, || {
        fs::write(&small, "longer than before").unwrap();
        u64::MAX
    });

    let kind = case.fail_on(&platform, &Progress::default(), &System);

    assert!(matches!(&kind, ErrorKind::Changed(path) if *path == small));
    case.assert_nothing_left();
}

/// Windows lets nobody write a file that is being archived.
#[cfg(unix)]
#[test]
fn a_file_altered_while_it_is_compressed_stops_the_archive() {
    // Same size with new contents and date, grown, truncated.
    for length in [400_000, 800_000, 1_000] {
        let case = Case::new();
        let big = case.path("data/big");
        let progress = Progress::default();
        let read_at_edit = Mutex::new(None);
        // Asked at every write, so also between two chunks of the big file, the
        // first one that bytes are read from.
        let platform = Asked::every(|| {
            let read = progress.bytes_done();
            let mut at = read_at_edit.lock().unwrap();
            if read > 0 && at.is_none() {
                *at = Some(read);
                let mut file = File::options().write(true).open(&big).unwrap();
                file.write_all(b"new").unwrap();
                file.set_len(length).unwrap();
                file.set_modified(std::time::UNIX_EPOCH).unwrap();
            }
            u64::MAX
        });

        let kind = case.fail_on(&platform, &progress, &Often);

        let at = read_at_edit.lock().unwrap().expect("never edited");
        assert!(at < 400_000, "not in the middle of the file: {at}");
        assert!(
            matches!(&kind, ErrorKind::Changed(path) if *path == big),
            "{length}: {kind:?}"
        );
        let mut left = original();
        left[..3].copy_from_slice(b"new");
        left.resize(length as usize, 0);
        assert_eq!(fs::read(&big).unwrap(), left);
        assert_eq!(fs::read(case.path("data/small")).unwrap(), b"small");
        case.assert_nothing_left();
    }
}

#[test]
fn a_folder_altered_before_the_second_look_stops_the_archive() {
    type Alter = fn(&Path);
    let cases: [(&str, Alter); 3] = [
        ("added", |data| fs::write(data.join("added"), "x").unwrap()),
        ("small", |data| fs::remove_file(data.join("small")).unwrap()),
        ("small", |data| {
            fs::write(data.join("small"), "SMALL, and longer").unwrap();
        }),
    ];
    for (name, alter) in cases {
        let case = Case::new();
        let data = case.path("data");

        let kind = case.fail(&At(Stage::Verified, |_: &File| alter(&data)));

        // The folder's own date may tell first.
        assert!(
            matches!(&kind, ErrorKind::Changed(path)
                if *path == data || *path == data.join(name)),
            "{name}: {kind:?}"
        );
        case.assert_nothing_left();
    }
}

#[test]
fn a_folder_that_disappears_is_a_change() {
    let case = Case::new();
    let (data, moved) = (case.path("data"), case.path("moved"));

    let kind = case.fail(&At(Stage::Verified, |_: &File| {
        fs::rename(&data, &moved).unwrap();
    }));

    assert!(matches!(kind, ErrorKind::Changed(path) if path == data));
    assert_eq!(case.names(), ["moved"]);
}

#[test]
fn finds_the_first_difference() {
    let case = Case::new();
    let data = case.path("data");
    let again = || survey(&data, &Plain, &Progress::default()).unwrap();
    let before = again();
    assert_eq!(first_difference(&before, &again()), None);
    fs::write(data.join("zz"), "x").unwrap();
    let after = again();
    // Apart from the folder's own date, which the file system may or may not move.
    let found = first_difference(&before, &after).unwrap();
    assert!(found == data || found == data.join("zz"), "{found:?}");
}

/// Through the handle of the archive: on Windows nobody else can write to it.
fn rewrite(mut file: &File, alter: impl Fn(&mut Vec<u8>)) {
    let mut bytes = Vec::new();
    file.rewind().unwrap();
    file.read_to_end(&mut bytes).unwrap();
    alter(&mut bytes);
    file.set_len(0).unwrap();
    file.rewind().unwrap();
    file.write_all(&bytes).unwrap();
}

fn position(bytes: &[u8], what: &[u8], last: bool) -> usize {
    let mut found = bytes
        .windows(what.len())
        .enumerate()
        .filter(|(_, window)| *window == what)
        .map(|(at, _)| at);
    if last {
        found.next_back().unwrap()
    } else {
        found.next().unwrap()
    }
}

#[test]
fn a_damaged_archive_is_refused() {
    type Damage = fn(&[u8]) -> usize;
    let cases: [(&str, Damage); 8] = [
        ("data", |bytes| bytes.len() / 2),
        ("local signature", |_| 0),
        ("local name", |bytes| position(bytes, b"data/big", false)),
        ("local checksum", |bytes| {
            position(bytes, b"data/small", false) - 16
        }),
        ("local date", |bytes| {
            position(bytes, b"data/small", false) - 19
        }),
        ("central name", |bytes| position(bytes, b"data/big", true)),
        ("central checksum", |bytes| {
            position(bytes, b"data/small", true) - 30
        }),
        ("central end", |bytes| bytes.len() - 22),
    ];
    for (what, damage) in cases {
        let case = Case::new();

        let kind = case.fail(&At(Stage::Written, |temporary: &File| {
            rewrite(temporary, |bytes| {
                let at = damage(bytes);
                bytes[at] ^= 0x20;
            });
        }));

        assert!(
            matches!(&kind, ErrorKind::Corrupt(path) if *path == case.path("data.zip")),
            "{what}: {kind:?}"
        );
        case.assert_nothing_left();
        case.assert_originals();
    }
}

#[test]
fn can_be_cancelled_at_every_stage() {
    // While writing.
    let case = Case::new();
    let progress = Progress::default();
    let platform = Asked::new(2, || {
        progress.cancel();
        u64::MAX
    });
    let kind = case.fail_on(&platform, &progress, &Often);
    assert!(matches!(kind, ErrorKind::Cancelled));
    assert!(progress.bytes_done() < 400_000);
    case.assert_nothing_left();

    // While verifying, during the second look and before publishing.
    for stage in [Stage::Written, Stage::Verified, Stage::Rechecked] {
        let progress = Progress::default();
        let hooks = At(stage, |_: &File| progress.cancel());
        let kind = case.fail_on(&Plain, &progress, &hooks);
        assert!(matches!(kind, ErrorKind::Cancelled), "{stage:?}");
        case.assert_nothing_left();
    }
    case.assert_originals();
}

/// A platform whose rename answers as told.
struct Renaming<F: Fn() -> io::Result<()> + Sync>(F);

impl<F: Fn() -> io::Result<()> + Sync> Platform for Renaming<F> {
    fn facts(&self, path: &Path, metadata: &Metadata) -> io::Result<Facts> {
        Plain.facts(path, metadata)
    }

    fn free_space(&self, folder: &Path) -> io::Result<u64> {
        Plain.free_space(folder)
    }

    fn utc_offset(&self, _: i64) -> i32 {
        0
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        (self.0)()?;
        Plain.rename_new(file, from, to)
    }

    fn remove(&self, file: &File, path: &Path) -> io::Result<()> {
        Plain.remove(file, path)
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        Plain.lasting_id(file)
    }
}

#[test]
fn a_name_that_appears_meanwhile_is_left_alone() {
    let case = Case::new();
    let name = case.path("data.zip");

    for stage in [Stage::Written, Stage::Rechecked] {
        let kind = case.fail(&At(stage, |_: &File| fs::write(&name, "theirs").unwrap()));

        assert!(
            matches!(&kind, ErrorKind::Exists(path) if *path == name),
            "{kind:?}"
        );
        assert_eq!(fs::read(&name).unwrap(), b"theirs");
        assert_eq!(case.names(), ["data", "data.zip"]);
        fs::remove_file(&name).unwrap();
    }
    case.assert_originals();
}

#[test]
fn a_failed_rename_leaves_nothing() {
    let case = Case::new();
    let platform = Renaming(|| Err(io::ErrorKind::Unsupported.into()));

    let kind = case.fail_on(&platform, &Progress::default(), &System);

    assert!(matches!(&kind, ErrorKind::Io { path, .. } if *path == case.path("data.zip")));
    case.assert_nothing_left();
}

#[test]
fn an_archive_altered_after_verification_is_not_published() {
    type Alter = fn(&File);
    let cases: [Alter; 2] = [
        |mut temporary| {
            temporary.seek(io::SeekFrom::End(0)).unwrap();
            temporary.write_all(b"more").unwrap();
        },
        |temporary| temporary.set_modified(std::time::UNIX_EPOCH).unwrap(),
    ];
    for alter in cases {
        for stage in [Stage::Verified, Stage::Rechecked] {
            let case = Case::new();

            let kind = case.fail(&At(stage, alter));

            assert!(matches!(&kind, ErrorKind::Corrupt(path) if *path == case.path("data.zip")));
            case.assert_nothing_left();
        }
    }
}

#[test]
fn leaves_alone_a_temporary_name_of_another() {
    let case = Case::new();
    let other = case.path("data.zip.0.gigasift-partial");
    fs::write(&other, "theirs").unwrap();

    case.run(&Plain, &Progress::default(), &System).unwrap();

    assert_eq!(fs::read(other).unwrap(), b"theirs");
    assert_eq!(
        case.names(),
        ["data", "data.zip", "data.zip.0.gigasift-partial"]
    );
}

/// A platform that cannot remove the temporary file.
struct Stuck;

impl Platform for Stuck {
    fn facts(&self, path: &Path, metadata: &Metadata) -> io::Result<Facts> {
        Plain.facts(path, metadata)
    }

    fn free_space(&self, folder: &Path) -> io::Result<u64> {
        Plain.free_space(folder)
    }

    fn utc_offset(&self, _: i64) -> i32 {
        0
    }

    fn rename_new(&self, file: &File, from: &Path, to: &Path) -> io::Result<()> {
        Plain.rename_new(file, from, to)
    }

    fn remove(&self, _: &File, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::PermissionDenied.into())
    }

    fn lasting_id(&self, file: &File) -> Option<u64> {
        Plain.lasting_id(file)
    }
}

/// Elsewhere what stands in for the platform cannot tell one file from another.
#[cfg(unix)]
#[test]
fn a_file_put_at_the_temporary_name_is_left_alone() {
    for cancelled in [true, false] {
        let case = Case::new();
        let (temporary, aside) = (case.path("data.zip.0.gigasift-partial"), case.path("aside"));
        let progress = Progress::default();
        let hooks = At(Stage::Rechecked, |_: &File| {
            fs::rename(&temporary, &aside).unwrap();
            fs::write(&temporary, "theirs").unwrap();
            if cancelled {
                progress.cancel();
            }
        });

        let kind = case.fail_on(&Plain, &progress, &hooks);

        assert_eq!(matches!(kind, ErrorKind::Cancelled), cancelled, "{kind:?}");
        assert_eq!(fs::read(&temporary).unwrap(), b"theirs");
        assert!(!case.path("data.zip").exists());
    }
}

#[test]
fn reports_what_it_cannot_remove() {
    let case = Case::new();
    let temporary = case.path("data.zip.0.gigasift-partial");

    let error = case
        .run(&Stuck, &Progress::default(), &Full::after(10))
        .unwrap_err();

    assert!(matches!(error.kind, ErrorKind::DiskFull));
    assert_eq!(error.leftover.as_ref(), Some(&temporary));
    fs::remove_file(&temporary).unwrap();
}

/// Gives every file the 64-bit fields of a very large one.
struct Large(u64);

impl Hooks for Large {
    fn large_from(&self) -> u64 {
        self.0
    }
}

/// Flips every byte that is not compressed data, one at a time.
fn refuses_every_flip(large_from: u64) {
    let temp = TempDir::new().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(data.join("è")).unwrap();
    fs::write(data.join("è/a"), "some contents, some contents").unwrap();
    fs::write(data.join("empty"), "").unwrap();
    let survey = survey(&data, &Plain, &Progress::default()).unwrap();
    let path = temp.path().join("archive");
    let progress = Progress::default();
    let hooks = Large(large_from);
    let job = Job {
        survey: &survey,
        platform: &Plain,
        progress: &progress,
        hooks: &hooks,
        keep_free: 0,
        archive: &path,
    };
    let records = job.write(File::create_new(&path).unwrap()).unwrap();
    let check = || {
        let file = File::open(&path).unwrap();
        verify(&file, &path, &survey, &records, &progress)
    };
    check().unwrap();

    let good = fs::read(&path).unwrap();
    let mut zip = ZipArchive::new(File::open(&path).unwrap()).unwrap();
    let compressed: Vec<_> = (0..zip.len())
        .map(|index| {
            let file = zip.by_index_raw(index).unwrap();
            let start = file.data_start().unwrap();
            start..start + file.compressed_size()
        })
        .collect();
    drop(zip);

    let headers =
        (0..good.len()).filter(|&at| !compressed.iter().any(|data| data.contains(&(at as u64))));
    // No position is harmless: every byte outside the data is predicted.
    for at in headers {
        let mut bad = good.clone();
        bad[at] ^= 1;
        fs::write(&path, bad).unwrap();
        let found = check();
        assert!(
            matches!(&found, Err(e) if matches!(e.kind, ErrorKind::Corrupt(_))),
            "byte {at} of {}: {found:?}",
            good.len()
        );
    }
}

#[test]
fn every_byte_of_the_headers_and_directory_counts() {
    refuses_every_flip(u64::MAX);
}

#[test]
fn every_byte_of_the_64_bit_fields_counts() {
    refuses_every_flip(0);
}

#[test]
fn what_is_not_accounted_for_is_refused() {
    let case = Case::new();
    type Alter = fn(&mut Vec<u8>);
    let cases: [Alter; 3] = [
        |bytes| bytes.extend(b"after the end"),
        |bytes| {
            bytes.splice(0..0, *b"before");
        },
        // The reader merges a repeated entry: only the records tell.
        |bytes| {
            let end = bytes.len() - 22;
            let directory = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap());
            let last = position(bytes, b"PK\x01\x02", true);
            assert!(last >= directory as usize);
            let repeated = bytes[last..end].to_vec();
            bytes.splice(end..end, repeated.iter().copied());
            let end = bytes.len() - 22;
            for at in [end + 8, end + 10] {
                bytes[at] += 1;
            }
            let size = u32::from_le_bytes(bytes[end + 12..end + 16].try_into().unwrap());
            let size = size + repeated.len() as u32;
            bytes[end + 12..end + 16].copy_from_slice(&size.to_le_bytes());
        },
    ];
    for alter in cases {
        let kind = case.fail(&At(Stage::Written, |temporary: &File| {
            rewrite(temporary, alter);
        }));

        assert!(matches!(kind, ErrorKind::Corrupt(_)), "{kind:?}");
        case.assert_nothing_left();
    }
}
