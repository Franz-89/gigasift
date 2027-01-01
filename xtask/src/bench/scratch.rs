//! The folder of a run of the benchmark, and its removal.
//!
//! The run is elevated and what is in the folder is created and deleted by path. So there is one
//! folder, at the root of the measured drive, that from its first moment only administrators and
//! the system can change. Where the root of the drive lets others delete what is in it, they
//! could still put a link in its place, so anything is deleted by path only while the folder is
//! held and has been found to be ours. The one exception to who may change it is the
//! folder of the saved scans, which `gigasift` makes for the user as it does its own, and which
//! is only ever removed as a whole, without following links.

use std::ffi::c_void;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::mem;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process;
use std::ptr;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{ERROR_SHARING_VIOLATION, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo, READ_CONTROL,
    SetFileInformationByHandle,
};

const PREFIX: &str = "gigasift-bench-";
/// Says that a folder of that name is one of ours. A run holds it open while it goes on.
const MARKER: &str = "gigasift-bench.marker";
const MARKER_TEXT: &str = "A folder of the Gigasift benchmark, which removes it.\n";
/// The small files that are made and deleted.
const FILES: &str = "files";
/// The folder `gigasift` makes for its saved scans, and the one it makes in it.
const STORE: &str = "Gigasift";
const SCANS: &str = "scans";
/// Owned by the administrators, open to them and the system only, passed on to what is made
/// inside, and nothing inherited.
const ACCESS: &str = "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)";
/// How long a virus scanner or the like may hold what is to be removed.
const PATIENCE: Duration = Duration::from_secs(5);

/// The folder of one run, removed when it is dropped.
pub struct Scratch {
    dir: PathBuf,
    /// Held so that neither folder can be renamed or removed while the run goes on.
    held: Option<File>,
    held_files: Option<File>,
    marker: Option<File>,
    files: Vec<PathBuf>,
    removed: bool,
}

impl Scratch {
    /// Makes the folder of a run in `parent`, the root of the measured drive.
    pub fn create(parent: &Path) -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let dir = parent.join(format!("{PREFIX}{}-{nanos}", process::id()));
        create_closed(&dir)?;
        Self::adopt(dir)
    }

    /// Takes charge of the folder just made, if it can be held and is closed. Only then may
    /// anything in it be deleted.
    fn adopt(dir: PathBuf) -> io::Result<Self> {
        // A file system without access lists takes the request and keeps nothing of it.
        let checked = hold(&dir).and_then(|held| match is_closed(&access_list_of(&held)?) {
            true => Ok(held),
            false => Err(io::Error::other("the drive does not keep access lists")),
        });
        let held = match checked {
            Ok(held) => held,
            Err(error) => {
                let left = match remove_if_empty(&dir) {
                    Ok(()) => "removed",
                    Err(_) => "left there",
                };
                let dir = dir.display();
                return Err(io::Error::other(format!("{error}; {dir} is {left}")));
            }
        };
        let mut scratch = Self {
            dir,
            held: Some(held),
            held_files: None,
            marker: None,
            files: Vec::new(),
            removed: false,
        };
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(FILE_GENERIC_WRITE | DELETE)
            .share_mode(FILE_SHARE_READ)
            .open(scratch.dir.join(MARKER))?;
        marker.write_all(MARKER_TEXT.as_bytes())?;
        scratch.marker = Some(marker);
        let files = scratch.dir.join(FILES);
        fs::create_dir(&files)?;
        scratch.held_files = Some(hold(&files)?);
        // Made here: `gigasift` would make it open to the user.
        fs::create_dir(scratch.dir.join(STORE))?;
        Ok(scratch)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where `gigasift` is to keep its saved scans.
    pub fn store(&self) -> PathBuf {
        self.dir.join(STORE).join(SCANS)
    }

    /// Makes a new file among the small ones: one that is there already is not ours.
    pub fn make_file(&mut self, name: &str, content: &[u8]) -> io::Result<()> {
        let path = self.dir.join(FILES).join(name);
        let mut file = File::create_new(&path)?;
        self.files.push(path);
        file.write_all(content)
    }

    /// Deletes the files made so far. Those that cannot be deleted stay on record.
    pub fn delete_files(&mut self) -> io::Result<()> {
        let mut failed = Ok(());
        self.files
            .retain(|file| match if_there(fs::remove_file(file)) {
                Ok(()) => false,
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
        // Only while the folder is held is anything in it deleted by path: once it is not, its
        // path may lead anywhere. It stays held until it is empty, for another try.
        if self.held.is_none() {
            remove_if_empty(&self.dir)?;
            self.removed = true;
            return Ok(());
        }
        // The saved scans first: they hold names, and must go whatever else stays.
        let store = patiently(|| remove_tree(&self.dir.join(STORE)));
        let files = patiently(|| self.delete_files());
        self.held_files = None;
        let folder = patiently(|| if_there(fs::remove_dir(self.dir.join(FILES))));
        store.and(files).and(folder)?;
        // Last, so that a folder that could not be emptied is still known as ours.
        if let Some(marker) = &self.marker {
            delete_on_close(marker)?;
        }
        self.marker = None;
        self.held = None;
        patiently(|| remove_if_empty(&self.dir))?;
        self.removed = true;
        Ok(())
    }

    /// Ends as a run that is killed does: the handles close and everything stays.
    #[cfg(test)]
    fn abandon(mut self) {
        self.removed = true;
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = self.remove() {
            eprintln!("could not remove {}: {error}", self.dir.display());
        }
    }
}

/// What became of the folders that earlier runs have left.
pub struct Leftovers {
    pub removed: usize,
    /// Those that are still there, and why.
    pub left: Vec<(PathBuf, String)>,
}

/// Removes the folders that runs which did not end have left in `parent`.
pub fn remove_leftovers(parent: &Path) -> Leftovers {
    let mut found = Leftovers {
        removed: 0,
        left: Vec::new(),
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return found;
    };
    for entry in entries.filter_map(Result::ok) {
        if !entry.file_name().to_str().is_some_and(is_run_folder) {
            continue;
        }
        match remove_leftover(&entry.path()) {
            Ok(()) => found.removed += 1,
            Err(reason) => found.left.push((entry.path(), reason)),
        }
    }
    found
}

/// Removes a folder only if everything about it is as a run leaves it.
fn remove_leftover(dir: &Path) -> Result<(), String> {
    let failed = |error: io::Error| error.to_string();
    // A link of our name is refused here, not followed.
    let held = hold(dir).map_err(failed)?;
    if !is_closed(&access_list_of(&held).map_err(failed)?) {
        return Err("its owner or access list is not that of the benchmark".to_string());
    }
    let marker = open_marker(&dir.join(MARKER))?;
    let files = known_files(dir).map_err(failed)?.ok_or_else(|| {
        "it holds something that the benchmark does not make, or a link".to_string()
    })?;

    for file in files {
        if_there(fs::remove_file(file)).map_err(failed)?;
    }
    if_there(fs::remove_dir(dir.join(FILES))).map_err(failed)?;
    // Removes links as links, also one put there since the look above.
    remove_tree(&dir.join(STORE)).map_err(failed)?;
    delete_on_close(&marker).map_err(failed)?;
    drop(marker);
    drop(held);
    fs::remove_dir(dir).map_err(failed)
}

/// The marker of a folder of ours, open for its deletion. Fails while a run holds it.
fn open_marker(path: &Path) -> Result<File, String> {
    let failed = |error: io::Error| match error.raw_os_error() {
        Some(code) if code == ERROR_SHARING_VIOLATION as i32 => {
            "a benchmark is using it".to_string()
        }
        _ if error.kind() == io::ErrorKind::NotFound => "it has no marker".to_string(),
        _ => error.to_string(),
    };
    let mut marker = OpenOptions::new()
        .read(true)
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(failed)?;
    let ordinary = is_file(&marker.metadata().map_err(failed)?);
    let mut text = Vec::new();
    Read::by_ref(&mut marker)
        .take(MARKER_TEXT.len() as u64 + 1)
        .read_to_end(&mut text)
        .map_err(failed)?;
    // It may be cut short: the run was stopped while writing it.
    if !ordinary || !MARKER_TEXT.as_bytes().starts_with(&text) {
        return Err("its marker is not that of the benchmark".to_string());
    }
    Ok(marker)
}

/// The small files of a folder, if it holds nothing but what a run makes; `None` otherwise.
fn known_files(dir: &Path) -> io::Result<Option<Vec<PathBuf>>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        // Of the entry itself, whatever it leads to.
        let metadata = entry.metadata()?;
        let known = match entry.file_name().to_str() {
            Some(MARKER) => is_file(&metadata),
            Some(FILES) if is_folder(&metadata) => {
                for file in fs::read_dir(entry.path())? {
                    let file = file?;
                    let name = file.file_name();
                    let numbered = name.to_str().is_some_and(|name| {
                        name.len() == 5 && name.bytes().all(|b| b.is_ascii_digit())
                    });
                    if !numbered || !is_file(&file.metadata()?) {
                        return Ok(None);
                    }
                    files.push(file.path());
                }
                true
            }
            Some(STORE) if is_folder(&metadata) => holds_only_scans(&entry.path())?,
            _ => false,
        };
        if !known {
            return Ok(None);
        }
    }
    Ok(Some(files))
}

fn holds_only_scans(store: &Path) -> io::Result<bool> {
    for folder in fs::read_dir(store)? {
        let folder = folder?;
        if folder.file_name() != SCANS || !is_folder(&folder.metadata()?) {
            return Ok(false);
        }
        for file in fs::read_dir(folder.path())? {
            let file = file?;
            let saved = file.file_name().to_str().is_some_and(is_saved_scan);
            if !saved || !is_file(&file.metadata()?) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// A saved scan, or one that was being written.
fn is_saved_scan(name: &str) -> bool {
    name.ends_with(".unhd") || (name.contains(".unhd.") && name.ends_with(".tmp"))
}

fn is_file(metadata: &Metadata) -> bool {
    metadata.file_attributes() & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0
}

fn is_folder(metadata: &Metadata) -> bool {
    let attributes = metadata.file_attributes();
    attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

/// Whether the name is one that [`Scratch::create`] gives.
fn is_run_folder(name: &str) -> bool {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(process, time)| number(process) && number(time))
}

/// Makes a folder that has [`ACCESS`] from the moment it exists.
fn create_closed(dir: &Path) -> io::Result<()> {
    let wide = |text: &[u16]| -> Vec<u16> { text.iter().copied().chain([0]).collect() };
    let access = wide(&ACCESS.encode_utf16().collect::<Vec<_>>());
    let path = wide(&dir.as_os_str().encode_wide().collect::<Vec<_>>());
    let mut descriptor = ptr::null_mut();
    // SAFETY: `access` is null-terminated, `descriptor` is writable and its size is not wanted.
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            access.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    };
    if converted == 0 {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: `path` is null-terminated and the descriptor is alive.
    let made = unsafe { CreateDirectoryW(path.as_ptr(), &attributes) };
    let made = match made {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    };
    // SAFETY: allocated by the conversion, and not used again.
    unsafe { LocalFree(descriptor) };
    made
}

/// Opens a folder that is not a link, so that it cannot be renamed or removed meanwhile.
fn hold(dir: &Path) -> io::Result<File> {
    let folder = OpenOptions::new()
        // The sharing is only enforced for a handle that can read or write.
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)?;
    if !is_folder(&folder.metadata()?) {
        return Err(io::Error::other("it is a link or not a folder"));
    }
    Ok(folder)
}

/// Owner and access list as text.
fn access_list_of(file: &File) -> io::Result<String> {
    const WANTED: u32 = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut descriptor: *mut c_void = ptr::null_mut();
    // SAFETY: the handle is open with the right to read this, and only the descriptor is asked.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            WANTED,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let mut text = ptr::null_mut();
    let mut length = 0;
    // SAFETY: the descriptor is valid and both results are writable.
    let converted = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            WANTED,
            &mut text,
            &mut length,
        )
    };
    let result = if converted == 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: the call returned `length` readable units.
        let units = unsafe { std::slice::from_raw_parts(text, length as usize) };
        let end = units.iter().position(|&unit| unit == 0);
        let list = String::from_utf16_lossy(&units[..end.unwrap_or(units.len())]);
        // SAFETY: allocated by the conversion, and not used again.
        unsafe { LocalFree(text.cast()) };
        // Whether Windows also notes that nothing is inherited automatically does not matter.
        Ok(list.replace("D:PAI(", "D:P("))
    };
    // SAFETY: allocated by GetSecurityInfo, and not used again.
    unsafe { LocalFree(descriptor) };
    result
}

/// Whether the access list is [`ACCESS`], with the system as owner at most.
fn is_closed(list: &str) -> bool {
    list == ACCESS || list.strip_prefix("O:SY") == ACCESS.strip_prefix("O:BA")
}

/// Has the file go when its handle closes.
fn delete_on_close(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the handle is open with the right to delete and the structure is of the size said.
    let set = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    match set {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Removes a folder that holds nothing and is not a link: all that may be done to one that is
/// not held.
fn remove_if_empty(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) if !is_folder(&metadata) => Err(io::Error::other("it is not a folder")),
        Ok(_) => if_there(fs::remove_dir(dir)),
        Err(error) => if_there(Err(error)),
    }
}

/// Removes a folder with its content; links in it are removed, never followed.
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
fn access_list(path: &Path) -> io::Result<String> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    access_list_of(&file)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use gigasift_win::volume::is_elevated;
    use tempfile::TempDir;

    use super::*;

    /// The folders are made for administrators only, which takes being one.
    fn root() -> Option<TempDir> {
        if !is_elevated() {
            // Where the tests are what is relied on, they do not pass without having run.
            assert!(
                std::env::var_os("CI").is_none(),
                "needs administrator rights"
            );
            eprintln!("skipped: needs administrator rights");
            return None;
        }
        Some(TempDir::new().unwrap())
    }

    fn junction(link: &Path, target: &Path) {
        let made = Command::new("cmd")
            .args(["/d", "/C", "mklink", "/J"])
            .args([link, target])
            .output()
            .unwrap();
        assert!(made.status.success());
    }

    /// A run that was killed: its folder with all that a run makes in it.
    fn killed(parent: &Path) -> PathBuf {
        let mut scratch = Scratch::create(parent).unwrap();
        let dir = scratch.dir().to_path_buf();
        scratch.make_file("00000", b"1").unwrap();
        let store = scratch.store();
        fs::create_dir(&store).unwrap();
        fs::write(store.join("0000000000000001.unhd"), b"names").unwrap();
        fs::write(store.join("0000000000000001.unhd.1-2-3.tmp"), b"names").unwrap();
        scratch.abandon();
        dir
    }

    fn assert_left(parent: &Path, dir: &Path) {
        let found = remove_leftovers(parent);
        assert_eq!(found.removed, 0, "{}", dir.display());
        assert_eq!(found.left.len(), 1, "{}", dir.display());
        assert_eq!(found.left[0].0, dir);
        assert!(dir.exists());
    }

    #[test]
    fn only_names_of_our_own_shape_are_ours() {
        assert!(is_run_folder("gigasift-bench-12-345"));
        for name in [
            "gigasift-bench-",
            "gigasift-bench-12",
            "gigasift-bench-12-",
            "gigasift-bench--345",
            "gigasift-bench-12-345-6",
            "gigasift-bench-12-345.old",
            "gigasift-bench-a-345",
            "Gigasift",
            "my-gigasift-bench-12-345",
        ] {
            assert!(!is_run_folder(name), "{name}");
        }
    }

    #[test]
    fn the_folders_are_closed_to_all_but_administrators_from_the_start() {
        let Some(root) = root() else { return };
        let mut scratch = Scratch::create(root.path()).unwrap();
        scratch.make_file("00000", b"1").unwrap();
        let dir = scratch.dir().to_path_buf();

        assert_eq!(
            access_list(&dir).unwrap(),
            "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)"
        );
        for inside in ["files", "Gigasift", "files/00000", MARKER] {
            let list = access_list(&dir.join(inside)).unwrap();
            let entries = &list[list.find('(').unwrap()..];
            let trustees: Vec<&str> = entries
                .split(['(', ')'])
                .filter_map(|entry| entry.rsplit(';').next().filter(|who| !who.is_empty()))
                .collect();
            assert_eq!(trustees, ["BA", "SY"], "{inside}: {list}");
        }
    }

    #[test]
    fn the_folders_cannot_be_moved_while_a_run_goes_on() {
        let Some(root) = root() else { return };
        let scratch = Scratch::create(root.path()).unwrap();
        let dir = scratch.dir().to_path_buf();

        for held in [dir.join("files"), dir] {
            assert!(
                fs::rename(&held, held.with_extension("moved")).is_err(),
                "{}",
                held.display()
            );
        }
    }

    #[test]
    fn everything_a_run_made_is_removed() {
        let Some(root) = root() else { return };
        let dir;
        {
            let mut scratch = Scratch::create(root.path()).unwrap();
            dir = scratch.dir().to_path_buf();
            let store = scratch.store();
            // What the program that is measured writes there.
            fs::create_dir(&store).unwrap();
            fs::write(store.join("0000000000000001.unhd"), b"names").unwrap();
            scratch.make_file("a", b"1").unwrap();
            scratch.make_file("b", b"2").unwrap();
            assert!(dir.join("files").join("b").is_file());
        }
        assert!(!dir.exists());
        assert!(root.path().exists());
    }

    #[test]
    fn the_files_can_be_deleted_and_made_again() {
        let Some(root) = root() else { return };
        let mut scratch = Scratch::create(root.path()).unwrap();
        for _ in 0..2 {
            scratch.make_file("a", b"1").unwrap();
            scratch.delete_files().unwrap();
            assert!(!scratch.dir().join("files").join("a").exists());
        }
    }

    #[test]
    fn a_file_the_run_did_not_make_is_not_deleted() {
        let Some(root) = root() else { return };
        let mut scratch = Scratch::create(root.path()).unwrap();
        let files = scratch.dir().join("files");
        scratch.make_file("a", b"1").unwrap();
        fs::write(files.join("foreign"), b"keep").unwrap();
        fs::write(files.join("taken"), b"keep").unwrap();

        assert!(scratch.make_file("taken", b"2").is_err());
        assert!(scratch.remove().is_err());

        assert!(!files.join("a").exists());
        assert_eq!(fs::read(files.join("foreign")).unwrap(), b"keep");
        assert_eq!(fs::read(files.join("taken")).unwrap(), b"keep");
    }

    #[test]
    fn a_folder_that_fails_the_check_loses_nothing() {
        let Some(root) = root() else { return };
        // Not closed: it has the usual access list.
        let usual = root.path().join("usual");
        fs::create_dir_all(usual.join(STORE)).unwrap();
        fs::write(usual.join(STORE).join("precious"), b"keep").unwrap();
        // A link put where the folder was made.
        let link = root.path().join("link");
        junction(&link, &usual);

        for dir in [&usual, &link] {
            let error = Scratch::adopt(dir.clone()).err().expect("refused");

            assert!(error.to_string().contains(dir.to_str().unwrap()), "{error}");
            assert!(dir.exists(), "{}", dir.display());
            assert_eq!(
                fs::read(usual.join(STORE).join("precious")).unwrap(),
                b"keep"
            );
        }

        // One with nothing in it is not left behind.
        let empty = root.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert!(Scratch::adopt(empty.clone()).is_err());
        assert!(!empty.exists());
    }

    #[test]
    fn a_folder_that_could_not_be_emptied_stays_held_for_another_try() {
        let Some(root) = root() else { return };
        let mut scratch = Scratch::create(root.path()).unwrap();
        let dir = scratch.dir().to_path_buf();
        let foreign = dir.join(FILES).join("foreign");
        fs::write(&foreign, b"keep").unwrap();

        assert!(scratch.remove().is_err());

        assert!(fs::rename(&dir, dir.with_extension("moved")).is_err());
        fs::remove_file(foreign).unwrap();
        scratch.remove().unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn a_folder_that_is_no_longer_held_loses_nothing() {
        let Some(root) = root() else { return };
        let mut scratch = Scratch::create(root.path()).unwrap();
        // As after the emptying, when only the folder itself could not be removed: what is
        // there now is not to be trusted.
        scratch.marker = None;
        scratch.held_files = None;
        scratch.held = None;
        let store = scratch.dir().join(STORE);
        fs::write(store.join("precious"), b"keep").unwrap();

        assert!(scratch.remove().is_err());

        assert_eq!(fs::read(store.join("precious")).unwrap(), b"keep");
    }

    #[test]
    fn the_folder_of_a_killed_run_is_removed() {
        let Some(root) = root() else { return };
        let dir = killed(root.path());

        let found = remove_leftovers(root.path());

        assert_eq!(
            (found.removed, found.left.len()),
            (1, 0),
            "{:?}",
            found.left
        );
        assert!(!dir.exists());
    }

    #[test]
    fn a_leftover_with_anything_unknown_is_left_alone() {
        let Some(root) = root() else { return };
        for unknown in [
            "note",
            "files/note",
            "Gigasift/note",
            "Gigasift/scans/note.txt",
        ] {
            let parent = root.path().join(unknown.replace('/', "_"));
            fs::create_dir(&parent).unwrap();
            let dir = killed(&parent);
            fs::write(dir.join(unknown), b"keep").unwrap();

            assert_left(&parent, &dir);

            assert_eq!(fs::read(dir.join(unknown)).unwrap(), b"keep", "{unknown}");
            // Nothing is taken from a folder that is left.
            assert!(dir.join("files").join("00000").exists(), "{unknown}");
        }
    }

    #[test]
    fn a_link_in_a_leftover_is_not_followed() {
        let Some(root) = root() else { return };
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("00000"), b"keep").unwrap();
        fs::write(target.join("0000000000000001.unhd"), b"keep").unwrap();
        for (at, name) in ["files", "Gigasift", "Gigasift/scans"].iter().enumerate() {
            let parent = root.path().join(at.to_string());
            fs::create_dir(&parent).unwrap();
            let dir = killed(&parent);
            // `mklink` takes no forward slashes.
            let link: PathBuf = dir.join(name).components().collect();
            fs::remove_dir_all(&link).unwrap();
            junction(&link, &target);

            assert_left(&parent, &dir);

            for file in ["00000", "0000000000000001.unhd"] {
                assert_eq!(fs::read(target.join(file)).unwrap(), b"keep", "{name}");
            }
        }
    }

    #[test]
    fn a_folder_that_is_not_one_of_ours_is_left_alone() {
        let Some(root) = root() else { return };
        // Made by someone else: the marker is right, the access list is the usual one.
        let parent = root.path().join("usual");
        let dir = parent.join("gigasift-bench-1-2");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(MARKER), MARKER_TEXT).unwrap();
        assert_left(&parent, &dir);

        // Ours in all but the marker.
        for (at, marker) in [None, Some("something else")].into_iter().enumerate() {
            let parent = root.path().join(format!("marker{at}"));
            fs::create_dir(&parent).unwrap();
            let dir = killed(&parent);
            match marker {
                Some(text) => fs::write(dir.join(MARKER), text).unwrap(),
                None => fs::remove_file(dir.join(MARKER)).unwrap(),
            }
            assert_left(&parent, &dir);
        }

        // A junction of our name that leads to a folder of ours.
        let real = root.path().join("real");
        fs::create_dir(&real).unwrap();
        let target = killed(&real);
        let parent = root.path().join("linked");
        fs::create_dir(&parent).unwrap();
        let link = parent.join("gigasift-bench-7-8");
        junction(&link, &target);
        assert_left(&parent, &link);
        assert!(target.join("files").join("00000").exists());

        // Other names are none of our business.
        let parent = root.path().join("others");
        fs::create_dir_all(parent.join("gigasift-bench-old")).unwrap();
        let found = remove_leftovers(&parent);
        assert_eq!((found.removed, found.left.len()), (0, 0));
    }

    #[test]
    fn the_folder_of_a_run_that_is_going_on_is_left_alone() {
        let Some(root) = root() else { return };
        let mut scratch = Scratch::create(root.path()).unwrap();
        scratch.make_file("a", b"1").unwrap();
        let dir = scratch.dir().to_path_buf();

        assert_left(root.path(), &dir);

        assert!(dir.join("files").join("a").is_file());
    }
}
