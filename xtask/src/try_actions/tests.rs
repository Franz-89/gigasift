use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::rc::Rc;

use tempfile::TempDir;
use unhoard_actions::{Action, NoBin, Status};

use super::*;

/// Answers as told, and writes down all that is said. Something can be done at an answer.
#[derive(Default)]
struct Script {
    answers: Vec<Box<dyn FnOnce() -> Option<String>>>,
    said: String,
}

impl Script {
    fn answer(mut self, answer: &'static str) -> Self {
        self.answers.push(Box::new(move || Some(answer.to_owned())));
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
                fs::write(&archive, b"archive").unwrap();
                archive
            });
            let kept = self.bin.path().join(index.to_string());
            fs::rename(&path, &kept).unwrap();
            self.held.borrow_mut().insert(name, kept);
            results.push(Done {
                status: Status::InBin,
                written: 0,
            });
            archives.push(archive);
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
        let results = self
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
                    Err(_) => Status::Skipped(unhoard_actions::Skip::Missing),
                };
                Freeing {
                    path: vec![name.clone().into_bytes()],
                    status,
                }
            })
            .collect();
        Emptied {
            results,
            freed: 1,
            stopped: None,
        }
    }

    fn log(&self) -> Option<PathBuf> {
        Some(self.bin.path().join("operations.log"))
    }

    fn accepts(&self, _: &WinPlatform, _: &[u8], name: &[u8]) -> Result<(), String> {
        match name == self.refuses.as_bytes() {
            true => Err("the Bin is off".to_owned()),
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
    fs::write(temp.path().join("file"), "x").unwrap();
    let before = tree(temp.path());
    let root = temp.path().components().take(2).collect::<PathBuf>();
    let letter = PathBuf::from(&root.to_str().unwrap()[..2]);
    let new = temp.path().join("new");
    let refused: [(Vec<OsString>, &str); 11] = [
        (args([]), "one folder"),
        (args([&new, &temp.path().join("other")]), "one folder"),
        (args([Path::new("")]), "one folder"),
        (args([temp.path()]), "exists already"),
        (args([&temp.path().join("file")]), "exists already"),
        (args([&temp.path().join("none").join("new")]), "parent"),
        (args([&temp.path().join("file").join("new")]), "parent"),
        (args([&root]), "root of a volume"),
        (args([&letter]), "root of a volume"),
        (args([Path::new(r"..\new")]), "leaves the current folder"),
        (
            args([Path::new(r"a\..\..\new")]),
            "leaves the current folder",
        ),
    ];
    for (given, why) in refused {
        let mut stand = Stand::new();
        let mut script = Script::default().answer("yes");

        let fine = try_actions(&given, &mut script, &mut stand);

        assert!(!fine, "{given:?}");
        assert!(script.said.contains(why), "{given:?}: {}", script.said);
        assert_eq!(stand.operated.get(), 0);
        assert_eq!(tree(temp.path()), before, "{given:?}");
    }
    assert!(!Path::new("new").exists() && !Path::new(r"..\new").exists());
}

#[test]
fn a_relative_path_that_stays_in_the_current_folder_is_taken() {
    let folder = new_folder(&args([Path::new(r"a\..\no-such-folder")])).unwrap();

    assert!(
        folder.is_absolute() && folder.ends_with("no-such-folder"),
        "{folder:?}"
    );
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
fn anything_but_yes_frees_nothing() {
    let (_temp, folder) = place();
    let mut stand = Stand::new();
    let script = Script::default()
        .answer("yes")
        .then(stand.restore(&folder, "plain.txt"))
        .answer("no");

    let (_, said) = tried(&folder, script, &mut stand);

    assert_eq!(stand.freed.get(), 0);
    assert!(said.contains("Nothing was deleted for good"), "{said}");
    assert!(said.contains("can be deleted by hand"), "{said}");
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
    stand.refuses = "small.bin";
    let mut script = Script::default();
    look(&args([temp.path()]), &mut script, &stand);
    assert!(script.said.contains("the Bin is off"), "{}", script.said);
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
