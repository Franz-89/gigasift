//! The folders of a run of the benchmark, and their removal.
//!
//! The run is elevated and the saved scans hold the name of every file: what was made here is
//! removed, however the run ends, and nothing else is.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_READ};

const PREFIX: &str = "unhoard-bench-";
/// Says that a folder of that name is one of ours. A run holds it open while it goes on.
const MARKER: &str = "unhoard-bench.marker";
const MARKER_TEXT: &str = "A folder of the Unhoard benchmark, which removes it.\n";
/// The folder `unhoard` makes for its saved scans, and the only one whose content it makes.
const STORE: &str = "Unhoard";
/// How long a virus scanner or the like may hold what is to be removed.
const PATIENCE: Duration = Duration::from_secs(5);

/// The folder of one run, removed when it is dropped.
pub struct Scratch {
    dir: PathBuf,
    marker: Option<File>,
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    removed: bool,
}

impl Scratch {
    pub fn create(parent: &Path) -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let dir = parent.join(format!("{PREFIX}{}-{nanos}", process::id()));
        fs::create_dir(&dir)?;
        let mut scratch = Self {
            dir,
            marker: None,
            files: Vec::new(),
            dirs: Vec::new(),
            removed: false,
        };
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ)
            .open(scratch.dir.join(MARKER))?;
        marker.write_all(MARKER_TEXT.as_bytes())?;
        scratch.marker = Some(marker);
        Ok(scratch)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where `unhoard` is to keep its saved scans.
    pub fn store(&self) -> PathBuf {
        self.dir.join(STORE).join("scans")
    }

    pub fn make_dir(&mut self, name: &str) -> io::Result<PathBuf> {
        let dir = self.dir.join(name);
        fs::create_dir(&dir)?;
        self.dirs.push(dir.clone());
        Ok(dir)
    }

    /// Makes a new file: one that is there already is not ours.
    pub fn make_file(&mut self, path: &Path, content: &[u8]) -> io::Result<()> {
        let mut file = File::create_new(path)?;
        self.files.push(path.to_path_buf());
        file.write_all(content)
    }

    /// Deletes the files made so far. Those that cannot be deleted stay on record.
    pub fn delete_files(&mut self) -> io::Result<()> {
        let mut failed = Ok(());
        self.files.retain(|file| match fs::remove_file(file) {
            Ok(()) => false,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => {
                failed = Err(error);
                true
            }
        });
        failed
    }

    /// Removes all that the run made. An error means that something is still there.
    pub fn remove(&mut self) -> io::Result<()> {
        if self.removed {
            return Ok(());
        }
        // The saved scans first: they hold names, and must go whatever else stays.
        let store = patiently(|| remove_tree(&self.dir.join(STORE)));
        let files = patiently(|| self.delete_files());
        let dirs = self
            .dirs
            .iter()
            .rev()
            .try_for_each(|dir| patiently(|| if_there(fs::remove_dir(dir))));
        store.and(files).and(dirs)?;
        // Last, so that a folder that could not be emptied is still known as ours.
        self.marker = None;
        patiently(|| if_there(fs::remove_file(self.dir.join(MARKER))))?;
        patiently(|| if_there(fs::remove_dir(&self.dir)))?;
        self.removed = true;
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = self.remove() {
            eprintln!("could not remove {}: {error}", self.dir.display());
        }
    }
}

/// Removes the folders that runs which did not end have left in `parent`, and says how many.
pub fn remove_leftovers(parent: &Path) -> usize {
    let Ok(entries) = fs::read_dir(parent) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_str().is_some_and(is_run_folder))
        .filter(|entry| remove_leftover(&entry.path()))
        .count()
}

fn remove_leftover(dir: &Path) -> bool {
    // Not followed: a link of our name is not a folder of ours.
    let real = fs::symlink_metadata(dir).is_ok_and(|metadata| {
        metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    });
    if !real {
        return false;
    }
    match read_marker(&dir.join(MARKER)) {
        // The marker may be cut short: the run was stopped while writing it.
        Ok(text) if MARKER_TEXT.starts_with(&text) => remove_tree(dir).is_ok(),
        // Stopped before the marker was made. Only an empty folder goes.
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::remove_dir(dir).is_ok(),
        _ => false,
    }
}

/// Fails while the run that made the marker holds it.
fn read_marker(path: &Path) -> io::Result<String> {
    let file = OpenOptions::new().read(true).share_mode(0).open(path)?;
    let mut text = String::new();
    file.take(MARKER_TEXT.len() as u64 + 1)
        .read_to_string(&mut text)?;
    Ok(text)
}

/// Whether the name is one that [`Scratch::create`] gives.
fn is_run_folder(name: &str) -> bool {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(process, time)| number(process) && number(time))
}

/// Removes a folder of ours with its content; links in it are removed, never followed.
fn remove_tree(dir: &Path) -> io::Result<()> {
    if_there(fs::remove_dir_all(dir))
}

fn if_there(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn patiently(mut attempt: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match attempt() {
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    fn folder(parent: &Path, name: &str, marker: Option<&str>) -> std::path::PathBuf {
        let dir = parent.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("precious"), b"keep").unwrap();
        if let Some(marker) = marker {
            fs::write(dir.join(MARKER), marker).unwrap();
        }
        dir
    }

    #[test]
    fn only_names_of_our_own_shape_are_ours() {
        assert!(is_run_folder("unhoard-bench-12-345"));
        for name in [
            "unhoard-bench-",
            "unhoard-bench-12",
            "unhoard-bench-12-",
            "unhoard-bench--345",
            "unhoard-bench-12-345-6",
            "unhoard-bench-12-345.old",
            "unhoard-bench-a-345",
            "Unhoard",
            "my-unhoard-bench-12-345",
        ] {
            assert!(!is_run_folder(name), "{name}");
        }
    }

    #[test]
    fn everything_a_run_made_is_removed() {
        let parent = TempDir::new().unwrap();
        let dir;
        {
            let mut scratch = Scratch::create(parent.path()).unwrap();
            dir = scratch.dir().to_path_buf();
            let store = scratch.store();
            // What the program that is measured writes there.
            fs::create_dir_all(&store).unwrap();
            fs::write(store.join("0000000000000001.unhd"), b"names").unwrap();
            let files = scratch.make_dir("files").unwrap();
            scratch.make_file(&files.join("a"), b"1").unwrap();
            scratch.make_file(&files.join("b"), b"2").unwrap();
            assert!(files.join("b").is_file());
        }
        assert!(!dir.exists());
        assert!(parent.path().exists());
    }

    #[test]
    fn the_files_can_be_deleted_and_made_again() {
        let parent = TempDir::new().unwrap();
        let mut scratch = Scratch::create(parent.path()).unwrap();
        let files = scratch.make_dir("files").unwrap();
        for _ in 0..2 {
            scratch.make_file(&files.join("a"), b"1").unwrap();
            scratch.delete_files().unwrap();
            assert!(!files.join("a").exists());
        }
    }

    #[test]
    fn a_file_the_run_did_not_make_is_not_deleted() {
        let parent = TempDir::new().unwrap();
        let mut scratch = Scratch::create(parent.path()).unwrap();
        let files = scratch.make_dir("files").unwrap();
        scratch.make_file(&files.join("a"), b"1").unwrap();
        fs::write(files.join("foreign"), b"keep").unwrap();
        fs::write(files.join("taken"), b"keep").unwrap();

        assert!(scratch.make_file(&files.join("taken"), b"2").is_err());
        assert!(scratch.remove().is_err());

        assert!(!files.join("a").exists());
        assert_eq!(fs::read(files.join("foreign")).unwrap(), b"keep");
        assert_eq!(fs::read(files.join("taken")).unwrap(), b"keep");
    }

    #[test]
    fn folders_left_by_earlier_runs_are_removed() {
        let parent = TempDir::new().unwrap();
        let whole = folder(parent.path(), "unhoard-bench-1-2", Some(MARKER_TEXT));
        // Stopped while the marker was being written.
        let cut = folder(parent.path(), "unhoard-bench-3-4", Some(&MARKER_TEXT[..5]));
        let empty = parent.path().join("unhoard-bench-5-6");
        fs::create_dir(&empty).unwrap();

        assert_eq!(remove_leftovers(parent.path()), 3);

        for dir in [whole, cut, empty] {
            assert!(!dir.exists(), "{}", dir.display());
        }
    }

    #[test]
    fn what_is_not_ours_is_left_alone() {
        let parent = TempDir::new().unwrap();
        let other_name = folder(parent.path(), "unhoard-bench-old", Some(MARKER_TEXT));
        let no_marker = folder(parent.path(), "unhoard-bench-1-2", None);
        let other_marker = folder(parent.path(), "unhoard-bench-3-4", Some("something else"));
        fs::write(parent.path().join("unhoard-bench-5-6"), b"a file").unwrap();
        // A junction of our name that leads to a folder that looks like ours.
        let target = folder(parent.path(), "target", Some(MARKER_TEXT));
        let link = parent.path().join("unhoard-bench-7-8");
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success());

        assert_eq!(remove_leftovers(parent.path()), 0);

        for dir in [other_name, no_marker, other_marker, target, link] {
            assert_eq!(fs::read(dir.join("precious")).unwrap(), b"keep");
        }
        assert!(parent.path().join("unhoard-bench-5-6").is_file());
    }

    #[test]
    fn the_folder_of_a_run_that_is_going_on_is_left_alone() {
        let parent = TempDir::new().unwrap();
        let mut scratch = Scratch::create(parent.path()).unwrap();
        let files = scratch.make_dir("files").unwrap();
        scratch.make_file(&files.join("a"), b"1").unwrap();

        assert_eq!(remove_leftovers(parent.path()), 0);

        assert!(files.join("a").is_file());
    }
}
