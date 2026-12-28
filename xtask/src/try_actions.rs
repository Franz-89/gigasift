//! `cargo xtask try-actions <new folder>`: a trial of the actions on files that it makes itself,
//! for a person to watch and to check in the Recycle Bin. `cargo xtask look-at <folder>` only
//! says whether a folder that exists would be acted on.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf, absolute};
use std::process::{Command, ExitCode};

use unhoard_actions::{
    Action, Choice, Done, Failure, Freeing, Guard, Irrevocable, NoBin, Plan, Request, Size, Skip,
    Status, Stop,
};
use unhoard_archive::{estimate, survey};
use unhoard_core::scan::{Method, Progress, Scanner};
use unhoard_core::tree::TreeBuilder;
use unhoard_dupes::{Group, Options, find};
use unhoard_win::act::places::protected_places;
use unhoard_win::act::{
    ArchivePlatform, DupeSource, Operated, Receipt, WinPlatform, free, journal_path,
    left_without_copy, operate,
};
use unhoard_win::volume::{is_elevated, volume_of};
use unhoard_win::walk::WalkScanner;

/// The person at the terminal.
trait Talk {
    fn say(&mut self, text: &str);
    /// The line typed in answer, without its end; `None` if nothing more can be read.
    fn ask(&mut self, question: &str) -> Option<String>;
}

/// What an operation did.
struct Ran {
    /// One for each item of the plan.
    results: Vec<Done>,
    /// The archive made for each item of the plan.
    archives: Vec<Option<PathBuf>>,
    stopped: Option<Stop>,
}

/// What became of what was in the Bin.
struct Emptied {
    results: Vec<Freeing>,
    freed: u64,
    stopped: Option<Stop>,
}

/// What uses the Recycle Bin and the log, which tests must not.
trait Actions {
    /// What [`free`](Self::free) needs of an operation.
    type Moved;

    fn operate(
        &mut self,
        platform: &WinPlatform,
        plan: &Plan<'_>,
        groups: &[Group],
    ) -> io::Result<(Ran, Self::Moved)>;

    fn free(&mut self, platform: &WinPlatform, moved: Self::Moved, consent: Irrevocable)
    -> Emptied;

    fn log(&self) -> Option<PathBuf>;

    /// Whether the Bin would take the file `name` at the top of what `platform` was made for.
    fn accepts(&self, platform: &WinPlatform, root: &[u8], name: &[u8]) -> Result<(), String>;
}

/// The terminal, on standard input and output.
struct Terminal;

impl Talk for Terminal {
    fn say(&mut self, text: &str) {
        // Nobody to tell is no reason to stop in the middle of an operation.
        _ = writeln!(io::stdout(), "{text}");
    }

    fn ask(&mut self, question: &str) -> Option<String> {
        self.say(question);
        let mut line = String::new();
        match io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_owned()),
        }
    }
}

/// The Recycle Bin of this PC, and the log of the program.
struct Windows;

impl Actions for Windows {
    type Moved = Operated<Receipt>;

    fn operate(
        &mut self,
        platform: &WinPlatform,
        plan: &Plan<'_>,
        groups: &[Group],
    ) -> io::Result<(Ran, Self::Moved)> {
        let operated = operate(platform, plan, groups, &Progress::default())?;
        let outcome = operated.outcome();
        let results = outcome.results.iter().map(|done| Done {
            status: copied(&done.status),
            written: done.written,
        });
        let archives = plan.items().iter();
        let ran = Ran {
            results: results.collect(),
            archives: archives
                .map(|item| operated.archive(&plan.tree().path(item.node)))
                .collect(),
            stopped: outcome.stopped.as_ref().map(stopped_again),
        };
        Ok((ran, operated))
    }

    fn free(
        &mut self,
        platform: &WinPlatform,
        moved: Self::Moved,
        consent: Irrevocable,
    ) -> Emptied {
        let released = free(platform, moved, consent, &Progress::default());
        Emptied {
            results: released.results,
            freed: released.freed,
            stopped: released.stopped,
        }
    }

    fn log(&self) -> Option<PathBuf> {
        journal_path()
    }

    fn accepts(&self, platform: &WinPlatform, root: &[u8], name: &[u8]) -> Result<(), String> {
        let failed = |why: Failure| format!("the file cannot be opened: {}", failure(&why));
        let held = platform.open(&[root, name]).map_err(failed)?;
        let state = platform.state(&held).map_err(failed)?;
        let size = Size {
            logical: state.logical,
            entries: 1,
            longest: 0,
            cloud: state.cloud,
        };
        platform
            .bin_accepts(&held, &size)
            .map_err(|why| no_bin(why).to_owned())
    }
}

/// The library gives its results only by reference.
fn copied(status: &Status) -> Status {
    match status {
        Status::InBin => Status::InBin,
        Status::Deleted => Status::Deleted,
        Status::Partial { left } => Status::Partial { left: *left },
        Status::SetAside(why) => Status::SetAside(*why),
        Status::Skipped(why) => Status::Skipped(why.clone()),
        Status::Failed(why) => Status::Failed(why.clone()),
        Status::NotReached => Status::NotReached,
    }
}

fn stopped_again(stop: &Stop) -> Stop {
    match stop {
        Stop::Cancelled => Stop::Cancelled,
        Stop::Ledger { error, unrecorded } => Stop::Ledger {
            error: io::Error::new(error.kind(), error.to_string()),
            unrecorded: *unrecorded,
        },
    }
}

fn no_bin(why: NoBin) -> &'static str {
    match why {
        NoBin::Disabled => "the Recycle Bin is turned off for this drive",
        NoBin::TooLarge => "it is too large for the Recycle Bin",
        NoBin::Full => "the Recycle Bin has no room left for it",
        NoBin::PathTooLong => "its path is too long for the Recycle Bin",
        NoBin::Unsupported => "this drive has no Recycle Bin",
        NoBin::CloudOnly => "its content is only in the cloud",
        NoBin::Unknown => "it cannot be told that the Recycle Bin would keep it",
    }
}

fn failure(why: &Failure) -> &str {
    match why {
        Failure::Missing => "it is missing",
        Failure::InUse => "another program uses it",
        Failure::Denied => "access is denied",
        Failure::Other(why) => why,
    }
}

fn skipped(why: &Skip) -> String {
    let text = match why {
        Skip::Missing => "it is not there any more",
        Skip::Replaced => "something else is in its place",
        Skip::Changed => "it was written to since the scan",
        Skip::Unexpected => "the folder holds something that the scan did not see",
        Skip::ContentChanged => "something in the folder is not as the scan saw it",
        Skip::Ambiguous => "two entries have one path and cannot be told apart",
        Skip::Unreadable(why) => return format!("it cannot be listed: {}", failure(why)),
        Skip::NotCleared => "what had to go first did not",
        Skip::Refused(why) => return why.to_string(),
        Skip::NoBin(why) => no_bin(*why),
        Skip::Cancelled => "cancelled",
        Skip::NoReceipt => "it cannot be found in the Recycle Bin again",
    };
    text.to_owned()
}

fn told(status: &Status) -> String {
    match status {
        Status::InBin => "moved to the Recycle Bin".to_owned(),
        Status::Deleted => "deleted for good".to_owned(),
        Status::Partial { left } => format!("deleted only in part, {left} entries are left"),
        Status::SetAside(why) => format!("left where it is: {}", no_bin(*why)),
        Status::Skipped(why) => format!("left alone: {}", skipped(why)),
        Status::Failed(why) => format!("failed: {}", failure(why)),
        Status::NotReached => "not reached".to_owned(),
    }
}

fn why_stopped(stop: &Stop) -> String {
    match stop {
        Stop::Cancelled => "It was cancelled.".to_owned(),
        Stop::Ledger { error, unrecorded } => {
            let last = match unrecorded {
                true => " The last item acted on is not written down.",
                false => "",
            };
            format!("It stopped, as the log cannot be written: {error}.{last}")
        }
    }
}

fn exit(fine: bool) -> ExitCode {
    match fine {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    }
}

pub fn run(args: &[OsString]) -> ExitCode {
    exit(try_actions(args, &mut Terminal, &mut Windows))
}

pub fn look_at(args: &[OsString]) -> ExitCode {
    exit(look(args, &mut Terminal, &Windows))
}

/// How this process runs and on what, as the trial is made in more than one way.
fn say_where(talk: &mut impl Talk) {
    talk.say(match is_elevated() {
        true => "Running as administrator: yes",
        false => "Running as administrator: no",
    });
    let version = Command::new("cmd").args(["/c", "ver"]).output();
    // The words around the number are in the language of Windows.
    let number = version.ok().and_then(|output| {
        let text = String::from_utf8_lossy(&output.stdout);
        let (_, inside) = text.split_once('[')?;
        let (inside, _) = inside.split_once(']')?;
        inside.split_whitespace().last().map(str::to_owned)
    });
    match number {
        Some(number) => talk.say(&format!("Windows version: {number}")),
        None => talk.say("Windows version: not known"),
    }
}

/// The folder to make, if the arguments name one that can be made.
fn new_folder(args: &[OsString]) -> Result<PathBuf, String> {
    let given = one(args)?;
    let shown = given.display();
    // `C:` alone is the current folder of the drive to Windows, and the drive to whoever types it.
    let drive = matches!(given.as_os_str().as_encoded_bytes(), [_, b':']);
    if !given.is_absolute() && !drive {
        let mut depth = 0usize;
        for part in given.components() {
            match part {
                Component::Normal(_) => depth += 1,
                Component::ParentDir => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| format!("{shown} leaves the current folder by `..`"))?;
                }
                Component::Prefix(_) => {
                    return Err(format!("{shown}: give the full path, with its `\\`"));
                }
                Component::RootDir | Component::CurDir => {}
            }
        }
    }
    let full = absolute(given).map_err(|error| format!("{shown} is no path: {error}"))?;
    let parent = match full.parent() {
        Some(parent) if !drive => parent,
        _ => return Err(format!("{shown} is the root of a volume")),
    };
    match fs::symlink_metadata(&full) {
        Ok(_) => return Err(format!("{shown} exists already")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{shown} cannot be looked at: {error}")),
    }
    match fs::metadata(parent) {
        Ok(found) if found.is_dir() => Ok(full),
        _ => Err(format!("the parent of {shown} is not a folder that exists")),
    }
}

/// The only argument.
fn one(args: &[OsString]) -> Result<&Path, String> {
    match args {
        [given] if !given.is_empty() => Ok(Path::new(given)),
        _ => Err("Give exactly one folder.".to_owned()),
    }
}

const PLAIN: &str = "plain.txt";
const FOLDER: &str = "folder";
const EQUAL: [&str; 2] = ["equal-a.txt", "equal-b.txt"];
const ZIPPED: &str = "to-zip";
const NEIGHBOUR: &str = "stays.txt";

/// Makes the folder and all that the trial acts on.
fn make(folder: &Path) -> io::Result<()> {
    fs::create_dir(folder)?;
    let write = |name: &str, content: &str| fs::write(folder.join(name), content);
    write(PLAIN, "A plain file, to restore from the Recycle Bin.\n")?;
    write(NEIGHBOUR, "A neighbour that must stay.\n")?;
    for name in EQUAL {
        write(name, "Two files hold this same text. One of them stays.\n")?;
    }
    let deep = folder.join(FOLDER).join("nested").join("deeper");
    fs::create_dir_all(&deep)?;
    fs::write(deep.join("deep.txt"), "Far down.\n")?;
    // Long, and still short enough for the Bin below a folder of a person.
    let long = format!("{}.txt", "è un nome lungo, però ".repeat(6));
    fs::write(folder.join(FOLDER).join(long), "A long name.\n")?;
    let kept = folder.join(FOLDER).join("read-only.txt");
    fs::write(&kept, "This one is read-only.\n")?;
    let mut permissions = fs::metadata(&kept)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&kept, permissions)?;
    let zipped = folder.join(ZIPPED);
    fs::create_dir(&zipped)?;
    for number in 1..=3 {
        let text = format!("Line {number} of a text that compresses well.\n").repeat(200);
        fs::write(zipped.join(format!("text-{number}.txt")), text)?;
    }
    Ok(())
}

/// Says `ok` or that a check failed, and notes it.
fn check(talk: &mut impl Talk, fine: &mut bool, holds: bool, what: &str) {
    match holds {
        true => talk.say(&format!("  ok: {what}")),
        false => {
            *fine = false;
            talk.say(&format!("  CHECK FAILED: {what}"));
        }
    }
}

fn gone(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

fn holds(path: &Path, content: &[u8]) -> bool {
    fs::read(path).is_ok_and(|found| found == content)
}

/// The whole trial; whether everything was as expected.
fn try_actions<T: Talk, A: Actions>(args: &[OsString], talk: &mut T, actions: &mut A) -> bool {
    say_where(talk);
    let done = new_folder(args).and_then(|folder| course(&folder, talk, actions));
    done.unwrap_or_else(|why| {
        talk.say(&why);
        false
    })
}

/// An `Err` is why the trial ended early, with nothing moved.
fn course<T: Talk, A: Actions>(
    folder: &Path,
    talk: &mut T,
    actions: &mut A,
) -> Result<bool, String> {
    let shown = folder.display();
    make(folder).map_err(|error| format!("{shown} could not be made: {error}"))?;
    talk.say(&format!("Made {shown} and what is in it."));

    let progress = Progress::default();
    let scanner = WalkScanner {
        root: folder.to_owned(),
        threads: 2,
    };
    let scan = scanner
        .scan(&progress)
        .map_err(|error| format!("The scan failed: {error}"))?;
    let tree = scan.tree;
    let platform = WinPlatform::new(folder, &tree, scan.meta.volume_id, scan.method)
        .map_err(|error| format!("The folder cannot be acted on: {error}"))?;
    let protected = protected_places(&tree, folder)
        .map_err(|error| format!("The protected places cannot be told: {error}"))?;
    let guard = Guard::new(&tree, &protected.places)
        .map_err(|error| format!("The protected places do not fit the scan: {error:?}"))?;
    let groups = {
        let source = DupeSource::new(&platform, &tree);
        // Without `excluded_from_duplicates`, which leaves out all app data: all that is searched
        // here was just made, wherever the person asked for it.
        let options = Options {
            min_size: 1,
            ..Options::default()
        };
        find(&tree, &source, &options, &[], &Progress::default())
            .map_err(|_| "The search for duplicates was cancelled.".to_owned())?
            .groups
    };

    let node = |name: &str| {
        let mut children = tree.children(tree.root());
        children
            .find(|&child| tree.name(child) == name.as_bytes())
            .ok_or_else(|| format!("The scan does not have {name}."))
    };
    let equal = [node(EQUAL[0])?, node(EQUAL[1])?];
    let group = groups
        .iter()
        .find(|group| equal.iter().all(|node| group.members.contains(node)))
        .ok_or("The two equal files were not found to be duplicates.")?;
    let (kept, other) = match group.keep == equal[1] {
        true => (EQUAL[1], equal[0]),
        false => (EQUAL[0], equal[1]),
    };

    let survey = survey(&folder.join(ZIPPED), &ArchivePlatform, &Progress::default());
    let archive = survey
        .and_then(|survey| estimate(&survey, &Progress::default()))
        .map_err(|error| format!("{ZIPPED} cannot be archived: {error}"))?
        .archive_bytes;
    let recycled = [node(PLAIN)?, node(FOLDER)?, other];
    let mut requests: Vec<_> = recycled
        .into_iter()
        .map(|node| Request {
            node,
            choice: Choice::Recycle,
        })
        .collect();
    requests.push(Request {
        node: node(ZIPPED)?,
        choice: Choice::Zip { archive },
    });
    let plan = Plan::new(&guard, &requests);

    // The path below the folder of the trial.
    let name = |node| {
        let names = tree.path(node);
        let below: Vec<_> = names[1..]
            .iter()
            .map(|name| String::from_utf8_lossy(name))
            .collect();
        below.join("\\")
    };
    talk.say("\nThe plan:");
    for item in plan.items() {
        let what = match item.action {
            Action::Zip { archive } => format!(
                "zip into an archive of about {archive} bytes beside it, then to the Recycle Bin"
            ),
            _ => "to the Recycle Bin".to_owned(),
        };
        talk.say(&format!(
            "  {} ({} bytes, entries: {}): {what}",
            name(item.node),
            item.logical,
            item.entries
        ));
    }
    for refused in plan.refused() {
        let why = refused.reason;
        talk.say(&format!("  {} is refused: {why:?}", name(refused.node)));
    }
    talk.say(&format!(
        "What stays: {NEIGHBOUR}, and {kept} as the copy of its duplicate."
    ));
    for index in left_without_copy(&platform, &plan, &groups) {
        talk.say(&format!("No copy would stay of the group {index}."));
    }
    if plan.items().len() != requests.len() {
        return Err("Not all of it may be acted on here. Nothing was moved.".to_owned());
    }

    let read = |file: PathBuf| {
        fs::read(&file).map_err(|error| format!("{} cannot be read: {error}", file.display()))
    };
    let plain = read(folder.join(PLAIN))?;
    let stay = [
        (NEIGHBOUR, read(folder.join(NEIGHBOUR))?),
        (kept, read(folder.join(kept))?),
    ];
    let question = "\nType yes to move these items to the Recycle Bin:";
    if talk.ask(question).as_deref() != Some("yes") {
        return Err("Nothing was moved.".to_owned());
    }

    let mut fine = true;
    let (ran, moved) = actions
        .operate(&platform, &plan, &groups)
        .map_err(|error| format!("The operation did not start: {error}. Nothing was moved."))?;
    talk.say("\nWhat happened:");
    for (item, done) in plan.items().iter().zip(&ran.results) {
        talk.say(&format!("  {}: {}", name(item.node), told(&done.status)));
        fine &= matches!(done.status, Status::InBin);
    }
    if let Some(stop) = &ran.stopped {
        fine = false;
        talk.say(&why_stopped(stop));
    }
    talk.say("\nChecks:");
    let mut archives = Vec::new();
    let mut plain_moved = false;
    let mut in_bin = false;
    for ((item, done), archive) in plan.items().iter().zip(&ran.results).zip(&ran.archives) {
        let name = name(item.node);
        if let Some(archive) = archive {
            let there = archive.is_file();
            let shown = format!("the archive {} is there", archive.display());
            check(talk, &mut fine, there, &shown);
            archives.push(archive);
        }
        if matches!(done.status, Status::InBin) {
            in_bin = true;
            plain_moved |= name == PLAIN;
            let shown = format!("{name} is gone from the folder");
            check(talk, &mut fine, gone(&folder.join(&name)), &shown);
        }
    }
    for (name, content) in &stay {
        let same = holds(&folder.join(name), content);
        check(
            talk,
            &mut fine,
            same,
            &format!("{name} is the same to the byte"),
        );
    }

    let path = folder.join(PLAIN);
    let mut restored = false;
    if plain_moved {
        let question = format!(
            "\nOpen the Recycle Bin and look at what is in it. Restore {PLAIN} with Explorer \
             (its original location is {shown}), then press Enter."
        );
        if talk.ask(&question).is_none() {
            return Err("Nothing more was done: what was moved is in the Recycle Bin.".to_owned());
        }
        if gone(&path) {
            fine = false;
            talk.say(&format!(
                "{PLAIN} is not back at {}. Deleting for good now would delete it for good too.",
                path.display()
            ));
        } else if holds(&path, &plain) {
            restored = true;
            talk.say(&format!("{PLAIN} is back, the same to the byte."));
        } else {
            fine = false;
            talk.say(&format!("{PLAIN} is back but not the same to the byte."));
        }
    }

    if in_bin {
        let question = "\nType yes to delete for good from the Recycle Bin what this trial put \
                        there:";
        if talk.ask(question).as_deref() == Some("yes") {
            let emptied = actions.free(&platform, moved, Irrevocable::confirmed_by_user());
            talk.say("\nWhat became of what was in the Recycle Bin:");
            for freeing in &emptied.results {
                let last = freeing
                    .path
                    .last()
                    .map(|name| String::from_utf8_lossy(name));
                let last = last.unwrap_or_default();
                talk.say(&format!("  {last}: {}", told(&freeing.status)));
                // What was restored is not in the Bin any more.
                fine &= matches!(freeing.status, Status::Deleted) || (restored && last == PLAIN);
            }
            talk.say(&format!("Freed: {} bytes.", emptied.freed));
            if let Some(stop) = &emptied.stopped {
                fine = false;
                talk.say(&why_stopped(stop));
            }
        } else {
            talk.say("Nothing was deleted for good: it stays in the Recycle Bin.");
        }
    }

    talk.say("\nChecks:");
    if restored {
        let same = holds(&path, &plain);
        check(
            talk,
            &mut fine,
            same,
            &format!("{PLAIN} is still there, the same to the byte"),
        );
    }
    for (name, content) in &stay {
        let same = holds(&folder.join(name), content);
        check(
            talk,
            &mut fine,
            same,
            &format!("{name} is the same to the byte"),
        );
    }
    for archive in archives {
        let shown = format!("the archive {} is there", archive.display());
        check(talk, &mut fine, archive.is_file(), &shown);
    }

    match actions.log() {
        Some(log) => talk.say(&format!("\nThe log is {}.", log.display())),
        None => talk.say("\nWindows does not say where the log is."),
    }
    talk.say(&format!(
        "{shown} with what is left in it can be deleted by hand."
    ));
    Ok(fine)
}

/// Changes nothing. Whether the folder was accepted.
fn look<T: Talk, A: Actions>(args: &[OsString], talk: &mut T, actions: &A) -> bool {
    say_where(talk);
    accepted(args, talk, actions).unwrap_or_else(|why| {
        talk.say(&why);
        false
    })
}

fn accepted<T: Talk, A: Actions>(
    args: &[OsString],
    talk: &mut T,
    actions: &A,
) -> Result<bool, String> {
    let given = one(args)?;
    let shown = given.display();
    let cannot = |error: io::Error| format!("{shown} cannot be looked at: {error}");
    let folder = absolute(given).map_err(cannot)?;
    if !fs::metadata(&folder).map_err(cannot)?.is_dir() {
        return Err(format!("{shown} is not a folder"));
    }
    // Only the names at the top: the folder may be large, and on a slow server.
    let (mut files, mut folders, mut others) = (0u64, 0u64, 0u64);
    let mut smallest: Option<(u64, OsString)> = None;
    for entry in fs::read_dir(&folder).map_err(cannot)? {
        let entry = entry.map_err(cannot)?;
        match entry.metadata() {
            Ok(found) if found.is_file() => {
                files += 1;
                let size = (found.len(), entry.file_name());
                if smallest.as_ref().is_none_or(|smallest| size < *smallest) {
                    smallest = Some(size);
                }
            }
            Ok(found) if found.is_dir() => folders += 1,
            _ => others += 1,
        }
    }
    let many = |count: u64, what: &str| match count {
        1 => format!("1 {what}"),
        _ => format!("{count} {what}s"),
    };
    talk.say(&format!(
        "At the top of {shown}: {}, {}, {}.",
        many(files, "file"),
        many(folders, "folder"),
        many(others, "other"),
    ));
    let volume = volume_of(&folder).map_err(|error| format!("The volume is not told: {error}"))?;
    talk.say(&format!(
        "Volume: {}, {}, {:?}.",
        volume.root, volume.file_system, volume.kind
    ));
    // The platform asks only the name of the root of the tree, so an empty one serves.
    let root = folder.as_os_str().as_encoded_bytes();
    let tree = TreeBuilder::new(u64::MAX - 1, root).finish();
    let platform = WinPlatform::new(&folder, &tree, volume.volume_id, Method::Walk)
        .map_err(|error| format!("The folder is not accepted: {error}"))?;
    talk.say("The folder is accepted for actions.");
    let Some((_, name)) = smallest else {
        talk.say("No file is at the top, so the Recycle Bin was not asked.");
        return Ok(true);
    };
    let file = name.to_string_lossy();
    match actions.accepts(&platform, root, name.as_encoded_bytes()) {
        Ok(()) => talk.say(&format!("The Recycle Bin would take {file}.")),
        Err(why) => talk.say(&format!("The Recycle Bin would not take {file}: {why}.")),
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
