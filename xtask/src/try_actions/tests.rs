use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::rc::Rc;

use gigasift_actions::{Action, Failure, NoBin, Skip, Status};
use gigasift_win::act::Held;
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

use super::*;

type Later = Box<dyn FnOnce()>;

/// Answers as told, and writes down all that is said. Something can be done at an answer.
#[derive(Default)]
struct Script {
    answers: Vec<Box<dyn FnOnce() -> Option<String>>>,
    said: String,
    /// Done the first time that something with these words is said.
    on: Vec<(&'static str, Later)>,
}

impl Script {
    fn yes_after(mut self, done: impl FnOnce() + 'static) -> Self {
        self.answers.push(Box::new(move || {
            done();
            Some("yes".to_owned())
        }));
        self
    }

    fn answer(mut self, answer: &'static str) -> Self {
        self.answers.push(Box::new(move || Some(answer.to_owned())));
        self
    }

    fn on(mut self, words: &'static str, done: impl FnOnce() + 'static) -> Self {
        self.on.push((words, Box::new(done)));
        self
    }

    fn then(mut self, done: impl FnOnce() + 'static) -> Self {
        self.answers.push(Box::new(move || {
            done();
            Some(String::new())
        }));
        self
    }
}

impl Talk for Script {
    fn say(&mut self, text: &str) {
        self.said.push_str(text);
        self.said.push('\n');
        if let Some(found) = self.on.iter().position(|(words, _)| text.contains(words)) {
            self.on.remove(found).1();
        }
    }

    fn ask(&mut self, question: &str) -> Option<String> {
        self.say(question);
        match self.answers.is_empty() {
            true => None,
            false => self.answers.remove(0)(),
        }
    }
}

/// Moves into a folder of its own instead of the Bin.
struct Stand {
    bin: TempDir,
    /// Where each item in the Bin was, and where it is.
    held: Rc<RefCell<BTreeMap<String, PathBuf>>>,
    operated: Cell<u32>,
    freed: Cell<u32>,
    /// The Bin takes no item of this name.
    refuses: &'static str,
    fails: bool,
    /// The Bin takes nothing that it is asked about.
    off: bool,
    /// The sizes it was asked about.
    asked: RefCell<Vec<u64>>,
    odd: Odd,
    archives: Vec<PathBuf>,
    /// Why the archive platform refuses the folder to be zipped, as unsupported.
    no_zip: Option<&'static str>,
}

/// What the stand-in does wrong.
#[derive(Default, Clone, Copy, PartialEq)]
enum Odd {
    #[default]
    Nothing,
    NoArchive,
    EmptyArchive,
    /// An archive for an item that was not to be zipped.
    ArchiveTooMany,
    ResultMissing,
    FreeingMissing,
    ArchiveLostInFree,
    /// What it says of the file that was restored.
    RestoredFails,
    RestoredDeleted,
}

impl Stand {
    fn new() -> Self {
        Self {
            bin: tempfile::tempdir().unwrap(),
            held: Rc::default(),
            operated: Cell::new(0),
            freed: Cell::new(0),
            refuses: "",
            fails: false,
            off: false,
            asked: RefCell::default(),
            odd: Odd::Nothing,
            archives: Vec::new(),
            no_zip: None,
        }
    }

    /// Puts back what was at `name`, as Explorer would.
    fn restore(&self, folder: &Path, name: &'static str) -> impl FnOnce() + 'static {
        let held = Rc::clone(&self.held);
        let to = folder.join(name);
        move || {
            let from = held.borrow()[name].clone();
            fs::rename(from, to).unwrap();
        }
    }
}

fn joined(names: &[&[u8]]) -> PathBuf {
    names
        .iter()
        .map(|name| str::from_utf8(name).unwrap())
        .collect()
}

impl Actions for Stand {
    type Moved = ();

    fn operate(&mut self, _: &WinPlatform, plan: &Plan<'_>, _: &[Group]) -> io::Result<(Ran, ())> {
        self.operated.set(self.operated.get() + 1);
        if self.fails {
            return Err(io::Error::other("the log cannot be written"));
        }
        let mut results = Vec::new();
        let mut archives = Vec::new();
        for (index, item) in plan.items().iter().enumerate() {
            let names = plan.tree().path(item.node);
            let path = joined(&names);
            let name = str::from_utf8(names[names.len() - 1]).unwrap().to_owned();
            if name == self.refuses {
                results.push(Done {
                    status: Status::SetAside(NoBin::TooLarge),
                    written: 0,
                });
                archives.push(None);
                continue;
            }
            let archive = matches!(item.action, Action::Zip { .. }).then(|| {
                let archive = path.with_extension("zip");
                let content: &[u8] = match self.odd {
                    Odd::EmptyArchive => b"",
                    _ => b"archive",
                };
                fs::write(&archive, content).unwrap();
                archive
            });
            self.archives.extend(archive.clone());
            let kept = self.bin.path().join(index.to_string());
            fs::rename(&path, &kept).unwrap();
            self.held.borrow_mut().insert(name, kept);
            results.push(Done {
                status: Status::InBin,
                written: 0,
            });
            archives.push(archive.filter(|_| self.odd != Odd::NoArchive));
        }
        if self.odd == Odd::ArchiveTooMany {
            let other = self.bin.path().join("other.zip");
            fs::write(&other, b"archive").unwrap();
            archives[0] = Some(other);
        }
        if self.odd == Odd::ResultMissing {
            results.pop();
        }
        let ran = Ran {
            results,
            archives,
            stopped: None,
        };
        Ok((ran, ()))
    }

    fn free(&mut self, _: &WinPlatform, (): (), _: Irrevocable) -> Emptied {
        self.freed.set(self.freed.get() + 1);
        let mut results: Vec<Freeing> = self
            .held
            .borrow()
            .iter()
            .map(|(name, kept)| {
                let status = match fs::symlink_metadata(kept) {
                    Ok(found) if found.is_dir() => {
                        fs::remove_dir_all(kept).unwrap();
                        Status::Deleted
                    }
                    Ok(_) => {
                        fs::remove_file(kept).unwrap();
                        Status::Deleted
                    }
                    Err(_) => match self.odd {
                        Odd::RestoredFails => Status::Failed(Failure::Denied),
                        Odd::RestoredDeleted => Status::Deleted,
                        _ => Status::Skipped(Skip::Missing),
                    },
                };
                Freeing {
                    path: vec![name.clone().into_bytes()],
                    status,
                }
            })
            .collect();
        if self.odd == Odd::FreeingMissing {
            results.pop();
        }
        if self.odd == Odd::ArchiveLostInFree {
            for archive in &self.archives {
                fs::write(archive, b"other").unwrap();
            }
        }
        Emptied {
            results,
            freed: 1,
            stopped: None,
        }
    }

    fn log(&self) -> Option<PathBuf> {
        Some(self.bin.path().join("operations.log"))
    }

    fn archive_size(&self, folder: &Path) -> Result<u64, gigasift_archive::Error> {
        match self.no_zip {
            Some(reason) => Err(gigasift_archive::ErrorKind::Io {
                path: folder.to_owned(),
                source: io::Error::new(io::ErrorKind::Unsupported, reason),
            }
            .into()),
            None => archive_size(folder),
        }
    }

    fn bin_accepts(&self, _: &WinPlatform, _: &Held, size: &Size) -> Result<(), NoBin> {
        self.asked.borrow_mut().push(size.logical);
        match self.off {
            true => Err(NoBin::Disabled),
            false => Ok(()),
        }
    }
}

fn args<const N: usize>(given: [&Path; N]) -> Vec<OsString> {
    given.iter().map(|path| path.as_os_str().into()).collect()
}

/// A temporary folder, and the path of the one to make in it.
fn place() -> (TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("trial");
    (temp, folder)
}

/// Every file and folder below `folder`, with the content of each file.
fn tree(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    let mut pending = vec![folder.to_owned()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            let content = match path.is_dir() {
                true => {
                    pending.push(path.clone());
                    Vec::new()
                }
                false => fs::read(&path).unwrap(),
            };
            all.insert(path, content);
        }
    }
    all
}

/// The trial with these answers.
fn tried(folder: &Path, mut script: Script, stand: &mut Stand) -> (bool, String) {
    let fine = try_actions(&args([folder]), &mut script, stand);
    (fine, script.said)
}

#[test]
fn a_path_that_cannot_be_made_is_refused_before_anything_is_made() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().to_str().unwrap().to_owned();
    fs::write(temp.path().join("file"), "x").unwrap();
    fs::create_dir(temp.path().join("existing")).unwrap();
    fs::create_dir(temp.path().join("behind")).unwrap();
    junction(&temp.path().join("link"), &temp.path().join("behind"));
    let before = tree(temp.path());
    let drive = &base[..2];
    let rooted = base[2..].to_owned();
    let unused = ('D'..='Z')
        .find(|letter| !Path::new(&format!(r"{letter}:\")).exists())
        .unwrap();
    let below = |name: &str| format!(r"{base}\{name}");
    let refused: Vec<(String, &str)> = vec![
        (base.clone(), "exists already"),
        (below("file"), "exists already"),
        (below(r"none\new"), "parent"),
        (below(r"file\new"), "parent"),
        (format!(r"{drive}\"), "root of a volume"),
        (drive.to_owned(), "root of a volume"),
        (r"..\new".to_owned(), "`..`"),
        (r"a\..\new".to_owned(), "`..`"),
        (below(r"existing\..\new"), "`..`"),
        (format!(r"{rooted}\new"), "drive letter"),
        (r"\new".to_owned(), "drive letter"),
        (format!("{drive}new"), "drive letter"),
        (format!(r"\\?\{}", below("new")), "drive letter"),
        (format!(r"\\?\{}", below("existing.")), "drive letter"),
        (format!(r"\\.\{}", below("new")), "drive letter"),
        (r"\\server\share\new".to_owned(), "drive letter"),
        ("//server/share/new".to_owned(), "drive letter"),
        (below("existing."), "dot or a space"),
        (below("existing "), "dot or a space"),
        (below(r"new.\"), "dot or a space"),
        (below(r"existing.\new"), "dot or a space"),
        (below(r"existing \new"), "dot or a space"),
        (below("NUL"), "device"),
        (below("con.txt"), "device"),
        (below(r"COM1\new"), "device"),
        (below("Lpt9 .log"), "device"),
        (below("new:stream"), "`:`"),
        (below(r"link\new"), "link"),
        (format!(r"{unused}:\new"), "not on a local drive"),
    ];
    for (given, why) in refused {
        let mut stand = Stand::new();
        let mut script = Script::default().answer("yes");

        let fine = try_actions(&args([Path::new(&given)]), &mut script, &mut stand);

        assert!(!fine, "{given}");
        assert!(script.said.contains(why), "{given}: {}", script.said);
        assert!(!script.said.contains("Made "), "{given}: {}", script.said);
        assert_eq!(stand.operated.get(), 0);
        assert_eq!(tree(temp.path()), before, "{given}");
    }
    for (given, why) in [
        (args([]), "one folder"),
        (args([Path::new("a"), Path::new("b")]), "one folder"),
        (args([Path::new("")]), "one folder"),
    ] {
        let mut script = Script::default();
        assert!(!try_actions(&given, &mut script, &mut Stand::new()));
        assert!(script.said.contains(why), "{}", script.said);
    }
}

/// A junction, which needs no rights. Removing the temporary folder does not follow it.
fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .args([link, target])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[test]
fn a_relative_path_is_taken_from_the_current_folder() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("in")).unwrap();

    for given in ["new", r".\new", r"in\new", "in/new"] {
        let folder = new_folder(&args([Path::new(given)]), temp.path()).unwrap();
        assert!(folder.starts_with(temp.path()), "{given}: {folder:?}");
        assert!(folder.ends_with("new"), "{given}: {folder:?}");
    }
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[test]
fn a_name_that_is_there_already_is_left_as_it_is() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file");
    let folder = temp.path().join("folder");
    fs::write(&file, "mine").unwrap();
    fs::create_dir(&folder).unwrap();

    let mut made = Made::default();
    assert!(made.file(&file, b"other").is_err());
    assert!(made.folder(&folder).is_err());

    assert_eq!(fs::read(&file).unwrap(), b"mine");
}

/// Whether a scan made now is of what `made` has.
fn seen_by_a_scan(made: &Made, folder: &Path, undo: impl FnOnce()) -> Result<(), String> {
    let scanner = WalkScanner {
        root: folder.to_owned(),
        threads: 1,
    };
    let scan = scanner.scan(&Progress::default()).unwrap();
    undo();
    made.on_disk(folder).unwrap();
    made.in_tree(folder, &scan.tree, |_| true)
}

/// The disk can be as it was made again by the time it is looked at: the scan is held to it too.
#[test]
fn what_the_scan_saw_is_held_to_what_was_made() {
    let (_temp, folder) = place();
    let mut made = Made::default();
    made.folder(&folder).unwrap();
    made.file(&folder.join("a"), b"mine").unwrap();
    assert_eq!(seen_by_a_scan(&made, &folder, || {}), Ok(()));

    let more = folder.join("more");
    fs::write(&more, "x").unwrap();
    assert!(seen_by_a_scan(&made, &folder, || fs::remove_file(&more).unwrap()).is_err());

    // Another file under the same name, of the same size, only while the scan runs.
    let aside = folder.with_file_name("aside");
    fs::rename(folder.join("a"), &aside).unwrap();
    fs::write(folder.join("a"), "your").unwrap();
    let back = || fs::rename(&aside, folder.join("a")).unwrap();
    assert!(seen_by_a_scan(&made, &folder, back).is_err());
}

#[test]
fn an_identity_that_cannot_be_had_ends_the_trial() {
    let (_temp, folder) = place();
    let mut blind = Made::identified_by(|_| None);
    assert!(blind.folder(&folder).is_err());
    assert!(blind.file(&folder.join("a"), b"a").is_err());

    // Had at the creation, and not at the check: nothing is taken for the same.
    fs::remove_dir_all(&folder).unwrap();
    let mut made = Made::default();
    made.folder(&folder).unwrap();
    made.file(&folder.join("a"), b"a").unwrap();
    made.on_disk(&folder).unwrap();
    made.identify_by(|_| None);
    assert!(made.on_disk(&folder).is_err());
}

#[test]
fn a_zip_that_is_left_out_says_the_reason_that_was_given() {
    for reason in [
        "the disk keeps no time of the last change, so no change could be ruled out",
        "it is, or may be, on a network volume, where no change could be ruled out",
    ] {
        let (_temp, folder) = place();
        let mut stand = Stand::new();
        stand.no_zip = Some(reason);
        let script = Script::default()
            .answer("yes")
            .then(stand.restore(&folder, "plain.txt"))
            .answer("yes");

        let (fine, said) = tried(&folder, script, &mut stand);

        assert!(!fine);
        assert_eq!(stand.operated.get(), 1, "{said}");
        assert_eq!(stand.freed.get(), 1, "{said}");
        assert!(folder.join("to-zip").join("text-1.txt").exists());
        let expected = format!("to-zip is left out, as Gigasift does not zip it: {reason}.");
        assert!(said.contains(&expected), "{said}");
        assert_eq!(
            said.contains("time of the last change"),
            reason.contains("time of the last change"),
            "{said}"
        );
        assert!(said.contains("not a complete trial"), "{said}");
        assert!(!said.contains("The trial failed"), "{said}");
    }
}

/// What a sync program keeps in the cloud is a reparse point too, and leads nowhere else.
#[test]
fn a_reparse_point_that_leads_nowhere_else_may_be_above_the_folder() {
    let temp = tempfile::tempdir().unwrap();
    let synced = temp.path().join("synced");
    fs::create_dir(&synced).unwrap();
    // A tag of no one, for a folder that may have content, which stands for no other name.
    set_reparse(&synced, 0x1000_0055);

    let given = synced.join("new");
    let folder = new_folder(&args([&given]), temp.path());

    let made = folder.and_then(|folder| {
        let mut made = Made::default();
        made.folder(&folder).map_err(|error| error.to_string())?;
        made.file(&folder.join("a"), b"a")
            .map_err(|error| error.to_string())?;
        made.on_disk(&folder)
    });
    assert_eq!(made, Ok(()));
}

fn set_reparse(path: &Path, tag: u32) {
    let file = fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap();
    // The tag, the length of the data, the name of its owner and the data.
    let mut data = Vec::new();
    data.extend(tag.to_le_bytes());
    data.extend(4u16.to_le_bytes());
    data.extend(0u16.to_le_bytes());
    data.extend([7u8; 16]);
    data.extend([0u8; 4]);
    let mut written = 0;
    // SAFETY: the handle is open for writing and `data` is readable for its length.
    let set = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            data.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(set, 0, "{}", io::Error::last_os_error());
}

#[test]
fn the_volume_of_a_folder_is_not_told_by_the_words_of_an_error() {
    let temp = tempfile::tempdir().unwrap();
    let make = |id: u64| match id {
        2 => Ok(id),
        _ => Err(io::Error::other("said otherwise")),
    };

    let made = on_its_volume(temp.path(), 1, || Some(2), make, |_| true);

    assert!(matches!(made, Ok(2)));
}

/// The volume of what a link to a server leads to is not asked for.
#[test]
fn a_link_to_a_server_on_the_way_is_told_without_following_it() {
    let temp = tempfile::tempdir().unwrap();
    let plain = temp.path().join("plain");
    fs::create_dir(&plain).unwrap();
    let local = temp.path().join("local");
    junction(&local, &plain);
    assert!(!leads_to_server(&plain, &|_| true));
    assert!(!leads_to_server(&local, &|_| true));

    let link = plain.join("link");
    if std::os::windows::fs::symlink_dir(r"\\localhost\no-such-share", &link).is_err() {
        eprintln!("skipped: no right to make a symbolic link");
        return;
    }
    for given in [link.clone(), link.join("below"), local.join("link")] {
        assert!(leads_to_server(&given, &|_| true), "{}", given.display());
    }
    let made = on_its_volume(
        &link,
        1,
        || panic!("the volume was asked for"),
        |_| Err::<(), _>(io::Error::other("leads to a server")),
        |_| true,
    );
    assert!(made.is_err());
}

/// Nothing is asked of a drive that a link leads to before the kind of the drive is known. The
/// stand-in answers for a letter that no drive has, so nothing can be asked of one.
#[test]
fn a_drive_that_a_link_leads_to_is_asked_about_before_it_is_touched() {
    let temp = tempfile::tempdir().unwrap();
    let named = temp.path().to_str().unwrap().chars().next().unwrap();
    let other = ('D'..='Z')
        .find(|letter| !Path::new(&format!(r"{letter}:\")).exists())
        .unwrap();
    let link = temp.path().join("link");
    if std::os::windows::fs::symlink_dir(format!(r"{other}:\photos"), &link).is_err() {
        eprintln!("skipped: no right to make a symbolic link");
        return;
    }
    let asked = RefCell::new(Vec::new());
    let answer = |kind: bool| {
        let asked = &asked;
        move |letter: char| {
            asked.borrow_mut().push(letter);
            kind
        }
    };

    assert!(leads_to_server(&link, &answer(false)));
    assert_eq!(*asked.borrow(), [other]);
    assert!(!leads_to_server(&link, &answer(true)));
    let made = on_its_volume(
        &link,
        1,
        || panic!("the volume was asked for"),
        |_| Err::<(), _>(io::Error::other("leads to a server")),
        answer(false),
    );
    assert!(made.is_err());

    // The drive that was named is the user's own choice, through a link or not.
    let plain = temp.path().join("plain");
    fs::create_dir(&plain).unwrap();
    let local = temp.path().join("local");
    junction(&local, &plain);
    asked.borrow_mut().clear();
    assert!(!leads_to_server(&local, &answer(false)));
    assert!(!leads_to_server(
        Path::new(&format!(r"{named}:\")),
        &answer(false)
    ));
    assert!(asked.borrow().is_empty());
}

/// It may be a link to a server: only that it is not there says that there is nothing to follow.
#[test]
fn what_cannot_be_looked_at_on_the_way_is_a_refusal_before_any_volume_is_asked() {
    let temp = tempfile::tempdir().unwrap();
    // Windows answers for such a name with an error that is not that nothing is there.
    let folder = temp.path().join("a<b").join("below");
    assert!(!leads_to_server(&temp.path().join("absent"), &|_| true));

    let made = on_its_volume(
        &folder,
        1,
        || panic!("the volume was asked for"),
        |_| Err::<(), _>(io::Error::other("cannot be looked at")),
        |_| true,
    );

    assert!(made.is_err());
}

/// Takes rights away from everyone, as `icacls` writes them, until dropped.
struct Denied<'a>(&'a Path);

impl<'a> Denied<'a> {
    fn new(path: &'a Path, rights: &str) -> Self {
        icacls(path, &["/deny", &format!("*S-1-1-0:{rights}"), "/L"]);
        Self(path)
    }
}

impl Drop for Denied<'_> {
    fn drop(&mut self) {
        icacls(self.0, &["/remove:d", "*S-1-1-0", "/L"]);
    }
}

fn icacls(path: &Path, arguments: &[&str]) {
    let output = std::process::Command::new("icacls")
        .arg(path)
        .args(arguments)
        .output()
        .unwrap();
    assert!(output.status.success(), "icacls {arguments:?}");
}

/// Where it leads cannot be known, so it may be to a server.
#[test]
fn a_link_that_may_not_be_read_is_a_refusal_before_any_volume_is_asked() {
    let temp = tempfile::tempdir().unwrap();
    let plain = temp.path().join("plain");
    let closed = temp.path().join("closed");
    fs::create_dir(&plain).unwrap();
    fs::create_dir(&closed).unwrap();
    let link = closed.join("link");
    junction(&link, &plain);
    // The attributes of the link can also be read by whoever may list the folder around it.
    let _link = Denied::new(&link, "(S,RA)");
    let _around = Denied::new(&closed, "(RD)");
    if fs::symlink_metadata(&link).is_ok() {
        // As with the backup privilege of an elevated shell.
        assert!(
            std::env::var_os("GITHUB_ACTIONS").is_none(),
            "rights were not enforced"
        );
        eprintln!("skipped: rights do not stop this process");
        return;
    }

    let made = on_its_volume(
        &link.join("below"),
        1,
        || panic!("the volume was asked for"),
        |_| Err::<(), _>(io::Error::other("cannot be looked at")),
        |_| true,
    );

    assert!(made.is_err());
}

/// What another program does to the folder of the trial.
#[derive(Clone, Copy, Debug)]
enum Meddling {
    StrangerInItsPlace,
    StrangerInTheTrialsPlace,
    OneMoreFile,
    OneFileLess,
    HardLinkAtAName,
    OtherSize,
}

fn meddle(how: Meddling, folder: &Path) {
    let aside = folder.with_file_name("aside");
    let plain = folder.join("plain.txt");
    match how {
        Meddling::StrangerInItsPlace => {
            fs::rename(folder.join("folder"), &aside).unwrap();
            copy(&aside, &folder.join("folder"));
        }
        Meddling::StrangerInTheTrialsPlace => {
            fs::rename(folder, &aside).unwrap();
            copy(&aside, folder);
        }
        Meddling::OneMoreFile => fs::write(folder.join("folder").join("new"), "n").unwrap(),
        Meddling::OneFileLess => {
            fs::rename(folder.join("to-zip").join("text-1.txt"), aside).unwrap()
        }
        Meddling::HardLinkAtAName => {
            fs::write(&aside, fs::read(&plain).unwrap()).unwrap();
            fs::rename(&plain, folder.with_file_name("away")).unwrap();
            fs::hard_link(&aside, &plain).unwrap();
        }
        Meddling::OtherSize => fs::write(plain, "x").unwrap(),
    }
}

/// The same names and content, in files of their own.
fn copy(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copy(&entry.path(), &to),
            false => fs::write(to, fs::read(entry.path()).unwrap()).unwrap(),
        }
    }
}

#[test]
fn a_folder_that_is_not_as_it_was_made_ends_the_trial() {
    for how in [
        Meddling::StrangerInItsPlace,
        Meddling::StrangerInTheTrialsPlace,
        Meddling::OneMoreFile,
        Meddling::OneFileLess,
        Meddling::HardLinkAtAName,
        Meddling::OtherSize,
    ] {
        // Before the scan, and while the person reads the plan.
        for at_the_question in [false, true] {
            let (_temp, folder) = place();
            let mut stand = Stand::new();
            let made = folder.clone();
            let script = match at_the_question {
                false => Script::default()
                    .on("Made ", move || meddle(how, &made))
                    .answer("yes"),
                true => Script::default().yes_after(move || meddle(how, &made)),
            };

            let (fine, said) = tried(&folder, script, &mut stand);

            assert!(!fine, "{how:?}");
            assert_eq!(stand.operated.get(), 0, "{how:?}: {said}");
            assert!(said.contains("not as it was made"), "{how:?}: {said}");
            assert!(said.contains("Nothing was moved"), "{how:?}: {said}");
        }
    }
}

#[test]
fn the_whole_course_moves_restores_and_frees() {
    let (_temp, folder) = place();
    let mut stand = Stand::new();
    let script = Script::default()
        .answer("yes")
        .then(stand.restore(&folder, "plain.txt"))
        .answer("yes");

    let (fine, said) = tried(&folder, script, &mut stand);

    assert!(fine, "{said}");
    assert_eq!((stand.operated.get(), stand.freed.get()), (1, 1));
    let left: Vec<String> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    // One of the two equal files stays.
    assert_eq!(left.len(), 4, "{left:?}");
    for name in ["plain.txt", "stays.txt", "to-zip.zip"] {
        assert!(left.iter().any(|left| left == name), "{name}: {left:?}");
    }
    assert!(
        left.iter().any(|name| name.starts_with("equal-")),
        "{left:?}"
    );
    for expected in [
        "administrator",
        "Windows version: ",
        "plain.txt is back, the same to the byte",
        "plain.txt is still there",
        "operations.log",
        "can be deleted by hand",
    ] {
        assert!(said.contains(expected), "{expected}: {said}");
    }
    assert!(!said.contains("CHECK FAILED"), "{said}");
}

/// What is made, seen at the moment of the first question.
#[test]
fn what_is_made_has_the_hard_cases() {
    let (_temp, folder) = place();
    let seen = Rc::new(RefCell::new(BTreeMap::new()));
    let (kept, made) = (Rc::clone(&seen), folder.clone());
    let script = Script::default().then(move || *kept.borrow_mut() = tree(&made));

    let (_, said) = tried(&folder, script, &mut Stand::new());

    let seen = seen.borrow();
    let name = |path: &PathBuf| path.file_name().unwrap().to_str().unwrap().to_owned();
    assert!(
        seen.keys()
            .any(|path| name(path).len() > 100 && !name(path).is_ascii())
    );
    assert!(
        seen.keys()
            .any(|path| path.strip_prefix(&folder).unwrap().components().count() >= 4)
    );
    assert!(
        seen.keys()
            .any(|path| fs::metadata(path).unwrap().permissions().readonly()),
        "{said}"
    );
    assert_eq!(
        seen[&folder.join("equal-a.txt")],
        seen[&folder.join("equal-b.txt")]
    );
    let zipped = seen
        .keys()
        .filter(|path| path.parent() == Some(&folder.join("to-zip")));
    assert!(zipped.count() >= 3);
}

#[test]
fn anything_but_yes_moves_nothing() {
    for answer in ["", "y", "Yes", "no", "yes please"] {
        let (_temp, folder) = place();
        let mut stand = Stand::new();

        let (fine, said) = tried(&folder, Script::default().answer(answer), &mut stand);

        assert!(!fine, "{answer}");
        assert_eq!(stand.operated.get(), 0, "{answer}");
        assert!(said.contains("Nothing was moved"), "{said}");
        assert!(folder.join("plain.txt").exists() && folder.join("to-zip").exists());
    }
    // Nothing to read at all.
    let (_temp, folder) = place();
    let mut stand = Stand::new();
    tried(&folder, Script::default(), &mut stand);
    assert_eq!(stand.operated.get(), 0);
}

#[test]
fn anything_but_yes_frees_nothing_and_is_not_a_complete_trial() {
    for answer in [
        Some(""),
        Some("y"),
        Some("Yes"),
        Some("no"),
        Some("yes please"),
        None,
    ] {
        let (_temp, folder) = place();
        let mut stand = Stand::new();
        let mut script = Script::default()
            .answer("yes")
            .then(stand.restore(&folder, "plain.txt"));
        if let Some(answer) = answer {
            script = script.answer(answer);
        }

        let (fine, said) = tried(&folder, script, &mut stand);

        assert!(!fine, "{answer:?}");
        assert_eq!(stand.freed.get(), 0);
        assert!(said.contains("Nothing was deleted for good"), "{said}");
        assert!(said.contains("not a complete trial"), "{said}");
        assert!(said.contains("can be deleted by hand"), "{said}");
    }
}

#[test]
fn a_trial_stopped_at_the_restore_is_not_complete() {
    let (_temp, folder) = place();
    let mut stand = Stand::new();

    let (fine, said) = tried(&folder, Script::default().answer("yes"), &mut stand);

    assert!(!fine);
    assert_eq!(stand.freed.get(), 0);
    assert!(said.contains("not a complete trial"), "{said}");
}

/// The course with every answer given as it should be, and a stand-in that does `odd`.
fn with_odd(odd: Odd) -> (bool, String) {
    let (_temp, folder) = place();
    let mut stand = Stand::new();
    stand.odd = odd;
    let script = Script::default()
        .answer("yes")
        .then(stand.restore(&folder, "plain.txt"))
        .answer("yes");
    tried(&folder, script, &mut stand)
}

#[test]
fn what_an_operation_or_a_freeing_leaves_out_or_gets_wrong_fails_the_trial() {
    for (odd, expected) in [
        (Odd::NoArchive, "CHECK FAILED: to-zip has an archive"),
        (Odd::EmptyArchive, "CHECK FAILED: the archive"),
        (Odd::ArchiveLostInFree, "CHECK FAILED: the archive"),
        (
            Odd::ArchiveTooMany,
            "CHECK FAILED: plain.txt has no archive",
        ),
        (Odd::ResultMissing, "CHECK FAILED: one result for each item"),
        (
            Odd::FreeingMissing,
            "CHECK FAILED: one result for each item in the Recycle Bin",
        ),
        (Odd::RestoredFails, "CHECK FAILED: plain.txt"),
        (Odd::RestoredDeleted, "CHECK FAILED: plain.txt"),
    ] {
        let (fine, said) = with_odd(odd);

        assert!(!fine, "{expected}");
        assert!(said.contains(expected), "{expected}: {said}");
    }
}

#[test]
fn a_file_that_was_not_restored_is_told_of_before_freeing() {
    let (_temp, folder) = place();
    let mut stand = Stand::new();
    let script = Script::default().answer("yes").answer("").answer("no");

    let (fine, said) = tried(&folder, script, &mut stand);

    assert!(!fine);
    let told = said.find("plain.txt is not back").expect(&said);
    let asked = said.find("delete for good").expect(&said);
    assert!(told < asked, "{said}");
    assert!(said.contains("would delete it for good too"), "{said}");
}

#[test]
fn a_restored_file_that_changed_is_told_of() {
    let (_temp, folder) = place();
    let mut stand = Stand::new();
    let restore = stand.restore(&folder, "plain.txt");
    let path = folder.join("plain.txt");
    let script = Script::default()
        .answer("yes")
        .then(move || {
            restore();
            fs::write(path, "something else").unwrap();
        })
        .answer("no");

    let (fine, said) = tried(&folder, script, &mut stand);

    assert!(!fine);
    assert!(
        said.contains("plain.txt is back but not the same"),
        "{said}"
    );
}

#[test]
fn a_copy_or_neighbour_that_changed_fails_the_check() {
    let (_temp, folder) = place();
    let mut stand = Stand::new();
    let path = folder.join("stays.txt");
    let script = Script::default()
        .answer("yes")
        .then(move || fs::write(path, "something else").unwrap())
        .answer("yes");

    let (fine, said) = tried(&folder, script, &mut stand);

    assert!(!fine);
    assert!(said.contains("CHECK FAILED: stays.txt"), "{said}");
}

#[test]
fn what_the_bin_refuses_is_told_and_stays() {
    let (_temp, folder) = place();
    let mut stand = Stand::new();
    stand.refuses = "plain.txt";
    let script = Script::default().answer("yes").answer("yes");

    let (_, said) = tried(&folder, script, &mut stand);

    assert!(said.contains("too large"), "{said}");
    assert!(folder.join("plain.txt").exists());
    // Nothing to restore, and the rest can still be freed.
    assert!(!said.contains("press Enter"), "{said}");
    assert_eq!(stand.freed.get(), 1);
}

#[test]
fn an_operation_that_does_not_start_is_a_result() {
    let (_temp, folder) = place();
    let mut stand = Stand::new();
    stand.fails = true;

    let (fine, said) = tried(&folder, Script::default().answer("yes"), &mut stand);

    assert!(!fine);
    assert!(said.contains("the log cannot be written"), "{said}");
    assert!(folder.join("plain.txt").exists());
}

#[test]
fn looking_at_a_folder_changes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("folder")).unwrap();
    fs::write(temp.path().join("folder").join("deep"), "d").unwrap();
    fs::write(temp.path().join("big.bin"), [0; 100]).unwrap();
    fs::write(temp.path().join("small.bin"), [0; 3]).unwrap();
    let before = tree(temp.path());
    let mut stand = Stand::new();
    let mut script = Script::default();

    assert!(
        look(&args([temp.path()]), &mut script, &stand),
        "{}",
        script.said
    );

    assert_eq!(tree(temp.path()), before);
    for expected in ["2 files", "1 folder", "accepted", "would take small.bin"] {
        assert!(
            script.said.contains(expected),
            "{expected}: {}",
            script.said
        );
    }
    assert_eq!(*stand.asked.borrow(), [3]);
    stand.off = true;
    let mut script = Script::default();
    look(&args([temp.path()]), &mut script, &stand);
    assert!(script.said.contains("turned off"), "{}", script.said);
}

#[test]
fn a_folder_that_takes_the_place_of_the_file_is_not_asked_about() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("small.bin");
    fs::write(&file, "s").unwrap();
    let stand = Stand::new();
    let mut script = Script::default().on("At the top of", move || {
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
    });

    let fine = look(&args([temp.path()]), &mut script, &stand);

    assert!(!fine, "{}", script.said);
    assert!(script.said.contains("is not a file"), "{}", script.said);
    assert!(stand.asked.borrow().is_empty());
}

/// Nothing is listed through a folder that is not accepted.
#[test]
fn a_folder_that_is_not_accepted_is_not_listed() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("gone")).unwrap();
    junction(&temp.path().join("link"), &temp.path().join("gone"));
    fs::remove_dir(temp.path().join("gone")).unwrap();
    let mut script = Script::default();

    let fine = look(
        &args([&temp.path().join("link")]),
        &mut script,
        &Stand::new(),
    );

    assert!(!fine);
    assert!(!script.said.contains("At the top of"), "{}", script.said);
}

/// Making the link asks nothing of the server, and needs rights that not every run has.
#[test]
fn a_link_that_leads_to_a_server_is_refused_without_being_followed() {
    let temp = tempfile::tempdir().unwrap();
    let link = temp.path().join("link");
    if std::os::windows::fs::symlink_dir(r"\\localhost\no-such-share", &link).is_err() {
        eprintln!("skipped: no right to make a symbolic link");
        return;
    }
    let mut script = Script::default();

    let fine = look(&args([&link]), &mut script, &Stand::new());

    assert!(!fine);
    let said = &script.said;
    assert!(said.contains("The folder is not accepted"), "{said}");
    assert!(!said.contains("At the top of"), "{said}");
}

#[test]
fn the_letter_of_a_drive_alone_means_its_root() {
    let temp = tempfile::tempdir().unwrap();
    let letter = temp.path().to_str().unwrap()[..2].to_owned();
    let mut script = Script::default();

    look(&args([Path::new(&letter)]), &mut script, &Stand::new());

    let expected = format!(r"At the top of {letter}\:");
    assert!(script.said.contains(&expected), "{}", script.said);
}

/// The terminal on these bytes, asked once.
fn answered(input: &[u8]) -> Option<String> {
    let mut terminal = Terminal {
        input,
        output: Vec::new(),
    };
    let answer = terminal.ask("Well?");
    assert_eq!(terminal.output, b"Well?\n");
    answer
}

#[test]
fn only_a_whole_line_is_an_answer() {
    assert_eq!(answered(b"yes\n").as_deref(), Some("yes"));
    assert_eq!(answered(b"yes\r\n").as_deref(), Some("yes"));
    assert_eq!(answered(b"\r\n").as_deref(), Some(""));
    assert_eq!(answered(b" yes\n").as_deref(), Some(" yes"));
    for cut in [&b"yes"[..], b"yes\r", b"", b"\xff\n"] {
        assert_eq!(answered(cut), None, "{cut:?}");
    }
}

/// Takes what is written, or not, and cannot send it on.
struct Broken {
    writes: bool,
}

impl io::Write for Broken {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self.writes {
            true => Ok(data.len()),
            false => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

#[test]
fn a_question_that_was_not_shown_has_no_answer() {
    for writes in [false, true] {
        let mut terminal = Terminal {
            input: &b"yes\n"[..],
            output: Broken { writes },
        };

        assert_eq!(terminal.ask("Well?"), None, "{writes}");
        assert_eq!(terminal.input, b"yes\n", "{writes}");
    }
}

#[test]
fn the_version_of_windows_is_told_in_numbers() {
    let version = windows_version().unwrap();
    let parts: Vec<u32> = version
        .split('.')
        .map(|part| part.parse().unwrap())
        .collect();
    assert!(parts.len() == 3 && parts[0] >= 10, "{version}");
}

#[test]
fn looking_at_what_is_no_folder_says_why() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file");
    fs::write(&file, "x").unwrap();
    for (given, why) in [
        (args([]), "one folder"),
        (args([&file]), "not a folder"),
        (args([&temp.path().join("none")]), "cannot be looked at"),
    ] {
        let mut script = Script::default();
        assert!(!look(&given, &mut script, &Stand::new()), "{given:?}");
        assert!(script.said.contains(why), "{given:?}: {}", script.said);
    }
}
