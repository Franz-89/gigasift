//! `cargo xtask try-actions <new folder>`: a trial of the actions on files that it makes itself,
//! for a person to watch and to check in the Recycle Bin. `cargo xtask look-at <folder>` only
//! says whether a folder that exists would be acted on.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::ExitCode;

use gigasift_actions::{
    Action, Choice, Done, Failure, Freeing, Guard, Irrevocable, Item, Kind, NoBin, Place, Plan,
    Request, Size, Skip, Status, Stop,
};
use gigasift_archive::{ErrorKind, estimate, survey};
use gigasift_core::scan::{Method, Progress, Scanner};
use gigasift_core::tree::{NodeId, Tree, TreeBuilder};
use gigasift_dupes::{Group, Options, find};
use gigasift_win::act::places::protected_places;
use gigasift_win::act::{
    ArchivePlatform, DupeSource, Held, Operated, Receipt, WinPlatform, free, journal_path,
    left_without_copy, operate,
};
use gigasift_win::volume::{is_elevated, is_substituted, volume_of};
use gigasift_win::walk::{self, WalkScanner};
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

mod made;
mod target;
mod words;

use made::Made;
use target::{is_local, new_folder, one};
use words::{drive_kind, failure, no_bin, refused, told, why_stopped};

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

    /// The bytes an archive of `folder` would take, as far as can be told before making it.
    fn archive_size(&self, folder: &Path) -> Result<u64, gigasift_archive::Error>;

    /// Whether the Bin would take what `held` has open.
    fn bin_accepts(&self, platform: &WinPlatform, held: &Held, size: &Size) -> Result<(), NoBin>;
}

/// The terminal, or what stands for it.
struct Terminal<R, W> {
    input: R,
    output: W,
}

impl<R: BufRead, W: Write> Talk for Terminal<R, W> {
    fn say(&mut self, text: &str) {
        // Nobody to tell is no reason to stop in the middle of an operation.
        _ = writeln!(self.output, "{text}");
    }

    /// Nothing is read for a question that could not be shown, and a line that did not end is
    /// no answer: the input can end in the middle of one.
    fn ask(&mut self, question: &str) -> Option<String> {
        writeln!(self.output, "{question}")
            .and_then(|()| self.output.flush())
            .ok()?;
        let mut line = String::new();
        self.input.read_line(&mut line).ok()?;
        let line = line.strip_suffix('\n')?;
        Some(line.strip_suffix('\r').unwrap_or(line).to_owned())
    }
}

fn terminal() -> Terminal<io::StdinLock<'static>, io::Stdout> {
    Terminal {
        input: io::stdin().lock(),
        output: io::stdout(),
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

    fn archive_size(&self, folder: &Path) -> Result<u64, gigasift_archive::Error> {
        archive_size(folder)
    }

    fn bin_accepts(&self, platform: &WinPlatform, held: &Held, size: &Size) -> Result<(), NoBin> {
        platform.bin_accepts(held, size)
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

fn exit(fine: bool) -> ExitCode {
    match fine {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    }
}

pub fn run(args: &[OsString]) -> ExitCode {
    exit(try_actions(args, &mut terminal(), &mut Windows))
}

pub fn look_at(args: &[OsString]) -> ExitCode {
    exit(look(args, &mut terminal(), &Windows))
}

/// How this process runs and on what, as the trial is made in more than one way.
fn say_where(talk: &mut impl Talk) {
    talk.say(match is_elevated() {
        true => "Running as administrator: yes",
        false => "Running as administrator: no",
    });
    match windows_version() {
        Some(number) => talk.say(&format!("Windows version: {number}")),
        None => talk.say("Windows version: not known"),
    }
}

/// Asked of Windows itself: no other program is started.
fn windows_version() -> Option<String> {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is writable and says its size.
    let status = unsafe { RtlGetVersion(&mut info) };
    let OSVERSIONINFOW {
        dwMajorVersion: major,
        dwMinorVersion: minor,
        dwBuildNumber: build,
        ..
    } = info;
    (status == 0).then(|| format!("{major}.{minor}.{build}"))
}

fn archive_size(folder: &Path) -> Result<u64, gigasift_archive::Error> {
    let survey = survey(folder, &ArchivePlatform, &Progress::default())?;
    Ok(estimate(&survey, &Progress::default())?.archive_bytes)
}

const PLAIN: &str = "plain.txt";
const FOLDER: &str = "folder";
const EQUAL: [&str; 2] = ["equal-a.txt", "equal-b.txt"];
const ZIPPED: &str = "to-zip";
const NEIGHBOUR: &str = "stays.txt";

/// Makes the folder and all that the trial acts on.
fn make(folder: &Path) -> io::Result<Made> {
    let mut made = Made::default();
    made.folder(folder)?;
    let mut write =
        |name: &str, content: &str| made.file(&folder.join(name), content.as_bytes()).map(drop);
    write(PLAIN, "A plain file, to restore from the Recycle Bin.\n")?;
    write(NEIGHBOUR, "A neighbour that must stay.\n")?;
    for name in EQUAL {
        write(name, "Two files hold this same text. One of them stays.\n")?;
    }
    let inner = folder.join(FOLDER);
    made.folder(&inner)?;
    made.folder(&inner.join("nested"))?;
    let deep = inner.join("nested").join("deeper");
    made.folder(&deep)?;
    made.file(&deep.join("deep.txt"), b"Far down.\n")?;
    // Long, and still short enough for the Bin below a folder of a person.
    let long = format!("{}.txt", "è un nome lungo, però ".repeat(6));
    made.file(&inner.join(long), b"A long name.\n")?;
    let kept = made.file(&inner.join("read-only.txt"), b"This one is read-only.\n")?;
    let mut permissions = kept.metadata()?.permissions();
    permissions.set_readonly(true);
    kept.set_permissions(permissions)?;
    let zipped = folder.join(ZIPPED);
    made.folder(&zipped)?;
    for number in 1..=3 {
        let text = format!("Line {number} of a text that compresses well.\n").repeat(200);
        made.file(&zipped.join(format!("text-{number}.txt")), text.as_bytes())?;
    }
    Ok(made)
}

/// How one phase of the trial ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Done, and all that was checked holds.
    Done,
    /// The person did not go on.
    Declined,
    Failed,
}

/// The checks of one phase.
struct Checks(bool);

impl Checks {
    fn new() -> Self {
        Self(true)
    }

    /// Says `ok` or that a check failed, and notes it.
    fn check(&mut self, talk: &mut impl Talk, holds: bool, what: &str) {
        match holds {
            true => talk.say(&format!("  ok: {what}")),
            false => {
                self.0 = false;
                talk.say(&format!("  CHECK FAILED: {what}"));
            }
        }
    }

    fn phase(&self) -> Phase {
        match self.0 {
            true => Phase::Done,
            false => Phase::Failed,
        }
    }
}

fn gone(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

/// The content of a regular file, and of nothing else.
fn content(path: &Path) -> Option<Vec<u8>> {
    let found = fs::symlink_metadata(path).ok()?;
    found.is_file().then(|| fs::read(path).ok()).flatten()
}

fn holds(path: &Path, expected: &[u8]) -> bool {
    content(path).is_some_and(|found| found == expected)
}

/// The path of `node` below the folder of the trial.
fn name(tree: &Tree, node: NodeId) -> String {
    let names = tree.path(node);
    let below: Vec<_> = names
        .iter()
        .skip(1)
        .map(|name| String::from_utf8_lossy(name))
        .collect();
    below.join("\\")
}

/// The folder of the trial, made and scanned.
struct Scanned {
    folder: PathBuf,
    made: Made,
    tree: Tree,
    platform: WinPlatform,
    places: Vec<Place>,
    groups: Vec<Group>,
}

fn scanned(folder: &Path, talk: &mut impl Talk) -> Result<Scanned, String> {
    let shown = folder.display();
    let made = make(folder).map_err(|error| format!("{shown} could not be made: {error}"))?;
    talk.say(&format!("Made {shown} and what is in it."));

    let scanner = WalkScanner {
        root: folder.to_owned(),
        threads: 2,
    };
    let scan = scanner
        .scan(&Progress::default())
        .map_err(|error| format!("The scan failed: {error}"))?;
    let tree = scan.tree;
    let platform = WinPlatform::new(folder, &tree, scan.meta.volume_id, scan.method)
        .map_err(|error| format!("The folder cannot be acted on: {error}"))?;
    made.on_disk(folder)?;
    made.in_tree(folder, &tree, |file_id| platform.lasting_id(file_id))?;
    let protected = protected_places(&tree, folder)
        .map_err(|error| format!("The protected places cannot be told: {error}"))?;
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
    Ok(Scanned {
        folder: folder.to_owned(),
        made,
        tree,
        platform,
        places: protected.places,
        groups,
    })
}

/// What will be done, and what has to stay.
struct Planned<'t> {
    plan: Plan<'t>,
    /// The folder to be zipped is not in the plan.
    without_zip: bool,
    /// Files that must not change, with their content.
    stay: [(&'static str, Vec<u8>); 2],
    plain: Vec<u8>,
}

fn planned<'t>(
    trial: &'t Scanned,
    guard: &Guard<'t>,
    talk: &mut impl Talk,
    actions: &impl Actions,
) -> Result<Planned<'t>, String> {
    let tree = &trial.tree;
    let node = |name: &str| {
        let mut children = tree.children(tree.root());
        children
            .find(|&child| tree.name(child) == name.as_bytes())
            .ok_or_else(|| format!("The scan does not have {name}."))
    };
    let equal = [node(EQUAL[0])?, node(EQUAL[1])?];
    let group = trial
        .groups
        .iter()
        .find(|group| equal.iter().all(|node| group.members.contains(node)))
        .ok_or("The two equal files were not found to be duplicates.")?;
    let (kept, other) = match group.keep == equal[1] {
        true => (EQUAL[1], equal[0]),
        false => (EQUAL[0], equal[1]),
    };

    let mut left_out = None;
    let archive = match actions.archive_size(&trial.folder.join(ZIPPED)) {
        Ok(bytes) => Some(bytes),
        // Gigasift does not zip where a change to a file could not be ruled out.
        Err(gigasift_archive::Error {
            kind: ErrorKind::Io { source, .. },
            ..
        }) if source.kind() == io::ErrorKind::Unsupported => {
            left_out = Some(source.to_string());
            None
        }
        Err(error) => return Err(format!("{ZIPPED} cannot be archived: {error}")),
    };
    let recycled = [node(PLAIN)?, node(FOLDER)?, other];
    let mut requests: Vec<_> = recycled
        .into_iter()
        .map(|node| Request {
            node,
            choice: Choice::Recycle,
        })
        .collect();
    if let Some(archive) = archive {
        requests.push(Request {
            node: node(ZIPPED)?,
            choice: Choice::Zip { archive },
        });
    }
    let plan = Plan::new(guard, &requests);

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
            name(tree, item.node),
            item.logical,
            item.entries
        ));
    }
    for item in plan.refused() {
        let why = refused(item.reason);
        talk.say(&format!("  {} is refused: {why}", name(tree, item.node)));
    }
    if let Some(why) = &left_out {
        talk.say(&format!(
            "  {ZIPPED} is left out, as Gigasift does not zip it: {why}."
        ));
    }
    talk.say(&format!(
        "What stays: {NEIGHBOUR}, and {kept} as the copy of its duplicate."
    ));
    if plan.items().len() != requests.len() {
        return Err("Not all of it may be acted on here.".to_owned());
    }
    let lost = left_without_copy(&trial.platform, &plan, &trial.groups);
    if !lost.map_err(|error| error.to_string())?.is_empty() {
        return Err("No copy of a duplicate would stay.".to_owned());
    }

    let read = |name: &str| {
        content(&trial.folder.join(name)).ok_or_else(|| format!("{name} cannot be read."))
    };
    Ok(Planned {
        plan,
        without_zip: archive.is_none(),
        stay: [(NEIGHBOUR, read(NEIGHBOUR)?), (kept, read(kept)?)],
        plain: read(PLAIN)?,
    })
}

/// What the move to the Bin left behind.
struct Moved<M> {
    phase: Phase,
    /// For [`Actions::free`].
    kept: M,
    /// The names of the items that are in the Bin.
    in_bin: Vec<String>,
    /// Each archive with its content right after it was made.
    archives: Vec<(PathBuf, Vec<u8>)>,
}

/// An `Err` is why nothing was moved.
fn move_phase<T: Talk, A: Actions>(
    trial: &Scanned,
    planned: &Planned<'_>,
    talk: &mut T,
    actions: &mut A,
) -> Result<Moved<A::Moved>, String> {
    let question = "\nType yes to move these items to the Recycle Bin:";
    if talk.ask(question).as_deref() != Some("yes") {
        return Err("Stopped here: not a complete trial.".to_owned());
    }
    // The person can have taken long to answer.
    trial.made.on_disk(&trial.folder)?;
    let plan = &planned.plan;
    let (ran, kept) = actions
        .operate(&trial.platform, plan, &trial.groups)
        .map_err(|error| format!("The operation did not start: {error}."))?;

    let items: Vec<(&Item, String)> = plan
        .items()
        .iter()
        .map(|item| (item, name(&trial.tree, item.node)))
        .collect();
    talk.say("\nWhat happened:");
    for ((_, name), done) in items.iter().zip(&ran.results) {
        talk.say(&format!("  {name}: {}", told(&done.status)));
    }
    let mut checks = Checks::new();
    if let Some(stop) = &ran.stopped {
        checks.0 = false;
        talk.say(&why_stopped(stop));
    }
    talk.say("\nChecks:");
    let complete = ran.results.len() == items.len() && ran.archives.len() == items.len();
    checks.check(talk, complete, "one result for each item");
    let mut in_bin = Vec::new();
    let mut archives = Vec::new();
    for (index, (item, name)) in items.iter().enumerate() {
        let status = ran.results.get(index).map(|done| &done.status);
        let archive = ran.archives.get(index).and_then(Option::as_ref);
        let moved = matches!(status, Some(Status::InBin));
        checks.0 &= moved;
        if moved {
            in_bin.push(name.clone());
            let shown = format!("{name} is gone from the folder");
            checks.check(talk, gone(&trial.folder.join(name)), &shown);
            if matches!(item.action, Action::Zip { .. }) {
                let shown = format!("{name} has an archive");
                checks.check(talk, archive.is_some(), &shown);
            }
        }
        if !matches!(item.action, Action::Zip { .. }) {
            let shown = format!("{name} has no archive, as it was not to be zipped");
            checks.check(talk, archive.is_none(), &shown);
        } else if let Some(archive) = archive {
            let found = content(archive).unwrap_or_default();
            let shown = format!("the archive {} is there and not empty", archive.display());
            checks.check(talk, !found.is_empty(), &shown);
            archives.push((archive.clone(), found));
        }
    }
    for (name, expected) in &planned.stay {
        let same = holds(&trial.folder.join(name), expected);
        checks.check(talk, same, &format!("{name} is the same to the byte"));
    }
    Ok(Moved {
        phase: checks.phase(),
        kept,
        in_bin,
        archives,
    })
}

/// Waits for the person to restore the plain file. Also whether something is back at its path.
fn restore_phase(
    trial: &Scanned,
    plain: &[u8],
    in_bin: &[String],
    talk: &mut impl Talk,
) -> (Phase, bool) {
    if !in_bin.iter().any(|name| name == PLAIN) {
        talk.say(&format!(
            "\n{PLAIN} is not in the Recycle Bin: nothing to restore."
        ));
        return (Phase::Failed, false);
    }
    let question = format!(
        "\nOpen the Recycle Bin and look at what is in it. Restore {PLAIN} with Explorer \
         (its original location is {}), then press Enter.",
        trial.folder.display()
    );
    if talk.ask(&question).is_none() {
        talk.say("Nothing more was done: what was moved is in the Recycle Bin.");
        return (Phase::Declined, false);
    }
    let path = trial.folder.join(PLAIN);
    if gone(&path) {
        talk.say(&format!(
            "{PLAIN} is not back at {}. Deleting for good now would delete it for good too.",
            path.display()
        ));
        (Phase::Failed, false)
    } else if holds(&path, plain) {
        talk.say(&format!("{PLAIN} is back, the same to the byte."));
        (Phase::Done, true)
    } else {
        talk.say(&format!("{PLAIN} is back but not the same to the byte."));
        (Phase::Failed, true)
    }
}

fn free_phase<T: Talk, A: Actions>(
    trial: &Scanned,
    kept: A::Moved,
    in_bin: &[String],
    restored: bool,
    talk: &mut T,
    actions: &mut A,
) -> Phase {
    if in_bin.is_empty() {
        talk.say("\nNothing is in the Recycle Bin to delete.");
        return Phase::Failed;
    }
    let question = "\nType yes to delete for good from the Recycle Bin what this trial put there:";
    if talk.ask(question).as_deref() != Some("yes") {
        talk.say("Nothing was deleted for good: it stays in the Recycle Bin.");
        return Phase::Declined;
    }
    let emptied = actions.free(&trial.platform, kept, Irrevocable::confirmed_by_user());
    talk.say("\nWhat became of what was in the Recycle Bin:");
    let mut told_of = Vec::new();
    for freeing in &emptied.results {
        let last = freeing
            .path
            .last()
            .map(|name| String::from_utf8_lossy(name));
        let last = last.unwrap_or_default().into_owned();
        talk.say(&format!("  {last}: {}", told(&freeing.status)));
        told_of.push((last, &freeing.status));
    }
    talk.say(&format!("Freed: {} bytes.", emptied.freed));
    let mut checks = Checks::new();
    if let Some(stop) = &emptied.stopped {
        checks.0 = false;
        talk.say(&why_stopped(stop));
    }
    talk.say("\nChecks:");
    let mut answered: Vec<&str> = told_of.iter().map(|(name, _)| name.as_str()).collect();
    let mut expected: Vec<&str> = in_bin.iter().map(String::as_str).collect();
    answered.sort_unstable();
    expected.sort_unstable();
    let shown = "one result for each item in the Recycle Bin";
    checks.check(talk, answered == expected, shown);
    for (name, status) in told_of {
        // What was restored is not in the Bin any more, and nothing else may be missing there.
        let (right, what) = match restored && name == PLAIN {
            true => (
                matches!(status, Status::Skipped(Skip::Missing)),
                "was not in the Recycle Bin any more",
            ),
            false => (matches!(status, Status::Deleted), "was deleted for good"),
        };
        checks.check(talk, right, &format!("{name} {what}"));
    }
    checks.phase()
}

/// The whole trial; whether it was complete and all was as expected.
fn try_actions<T: Talk, A: Actions>(args: &[OsString], talk: &mut T, actions: &mut A) -> bool {
    say_where(talk);
    let cwd = env::current_dir().unwrap_or_default();
    let done = new_folder(args, &cwd).and_then(|folder| course(&folder, talk, actions));
    done.unwrap_or_else(|why| {
        talk.say(&why);
        false
    })
}

/// An `Err` is why the trial ended with nothing moved.
fn course<T: Talk, A: Actions>(
    folder: &Path,
    talk: &mut T,
    actions: &mut A,
) -> Result<bool, String> {
    let nothing = |why: String| format!("{why}\nNothing was moved.");
    let trial = scanned(folder, talk).map_err(nothing)?;
    let guard = Guard::new(&trial.tree, &trial.places)
        .map_err(|_| nothing("A protected place is not in the scan.".to_owned()))?;
    let planned = planned(&trial, &guard, talk, actions).map_err(nothing)?;
    let moved = move_phase(&trial, &planned, talk, actions).map_err(nothing)?;

    let (restore, restored) = restore_phase(&trial, &planned.plain, &moved.in_bin, talk);
    let freed = match restore {
        Phase::Declined => Phase::Declined,
        _ => free_phase(&trial, moved.kept, &moved.in_bin, restored, talk, actions),
    };

    talk.say("\nChecks at the end:");
    let mut checks = Checks::new();
    if restored {
        let same = holds(&folder.join(PLAIN), &planned.plain);
        checks.check(
            talk,
            same,
            &format!("{PLAIN} is still there, the same to the byte"),
        );
    }
    for (name, expected) in &planned.stay {
        let same = holds(&folder.join(name), expected);
        checks.check(talk, same, &format!("{name} is the same to the byte"));
    }
    for (archive, expected) in &moved.archives {
        let shown = format!("the archive {} is the same as before", archive.display());
        checks.check(talk, holds(archive, expected), &shown);
    }

    match actions.log() {
        Some(log) => talk.say(&format!("\nThe log is {}.", log.display())),
        None => talk.say("\nWindows does not say where the log is."),
    }
    talk.say(&format!(
        "{} with what is left in it can be deleted by hand.",
        folder.display()
    ));
    let phases = [moved.phase, restore, freed, checks.phase()];
    if phases.contains(&Phase::Failed) {
        talk.say("The trial failed: see above.");
    }
    if phases.contains(&Phase::Declined) {
        talk.say("Stopped here: not a complete trial.");
    }
    if planned.without_zip {
        talk.say(&format!("{ZIPPED} was left out: not a complete trial."));
    }
    Ok(!planned.without_zip && phases.iter().all(|&phase| phase == Phase::Done))
}

/// Changes nothing. Whether the folder was accepted and all that was asked could be.
fn look<T: Talk, A: Actions>(args: &[OsString], talk: &mut T, actions: &A) -> bool {
    say_where(talk);
    match accepted(args, talk, actions) {
        Ok(()) => true,
        Err(why) => {
            talk.say(&why);
            false
        }
    }
}

/// The platform for `folder`, without anything in it having been listed: making it refuses a
/// path of this computer that leads to a server through a link.
fn platform_of(folder: &Path) -> Result<WinPlatform, String> {
    let shown = folder.display();
    let root = folder.as_os_str().as_encoded_bytes();
    // Only the name of the root of the tree is asked for, so an empty tree serves.
    let tree = TreeBuilder::new(u64::MAX - 1, root).finish();
    let not_accepted = |error: io::Error| match error.kind() {
        io::ErrorKind::NotADirectory => format!("{shown} is not a folder"),
        io::ErrorKind::NotFound => format!("{shown} cannot be looked at: {error}"),
        _ => format!("The folder is not accepted: {error}"),
    };
    let volume = |path: &Path| {
        volume_of(path).map_err(|error| format!("The volume of {shown} is not told: {error}"))
    };
    // The volume of the drive or share is asked for first, as that follows no link.
    let first = volume(folder.ancestors().last().unwrap_or(folder))?;
    on_its_volume(
        folder,
        first.volume_id,
        || volume_of(folder).ok().map(|volume| volume.volume_id),
        |id| WinPlatform::new(folder, &tree, id, Method::Walk),
        is_local,
    )
    .map_err(not_accepted)
}

/// What `make` makes for the folder with the id of its volume: that of its drive or share,
/// `first`, or else `own`, for a volume mounted on the way.
fn on_its_volume<P>(
    folder: &Path,
    first: u64,
    own: impl FnOnce() -> Option<u64>,
    make: impl Fn(u64) -> io::Result<P>,
    local: impl Fn(char) -> bool,
) -> io::Result<P> {
    let made = make(first);
    // Asking for the volume of a folder follows the links on the way to it.
    let drive = folder.ancestors().last().and_then(Path::to_str);
    if made.is_ok() || drive.is_some_and(is_substituted) || leads_to_server(folder, &local) {
        return made;
    }
    match own() {
        Some(own) if own != first => make(own),
        _ => made,
    }
}

/// Whether a link on the way to `folder` leads to a server, or to what cannot be told to be
/// on this computer, as what cannot be looked at. Each link is read, not followed, and a drive that one leads to is touched
/// only if `local` says it is of this computer. The drive of `folder` itself was named by the
/// user.
fn leads_to_server(folder: &Path, local: &dyn Fn(char) -> bool) -> bool {
    let letter = |path: &Path| match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(char::from(letter)),
            _ => None,
        },
        _ => None,
    };
    let named = letter(folder);
    let mut path = folder.to_owned();
    // As many links in a row as Windows itself follows, and more.
    for _ in 0..64 {
        let link = match first_link(&path) {
            Ok(Some(link)) => link,
            Ok(None) => return false,
            Err(_) => return true,
        };
        let (Ok(target), Some(parent), Ok(rest)) = (
            fs::read_link(&link),
            link.parent(),
            path.strip_prefix(&link),
        ) else {
            return true;
        };
        let target = parent.join(target);
        let Some(drive) = letter(&target) else {
            return true;
        };
        if named != Some(drive) && !local(drive) {
            return true;
        }
        path = target.join(rest);
    }
    true
}

/// The first link from the top of `path`. A mounted volume is none: it leads to a volume of
/// this computer.
fn first_link(path: &Path) -> io::Result<Option<PathBuf>> {
    let mut above: Vec<&Path> = path.ancestors().collect();
    above.reverse();
    for folder in above {
        let found = match fs::symlink_metadata(folder) {
            Ok(found) => found,
            // Nothing is below what is not there.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            // Nothing below what cannot be looked at is looked at.
            Err(error) => return Err(error),
        };
        let mounted = || {
            fs::read_link(folder).is_ok_and(|target| {
                let target = target.to_string_lossy().into_owned();
                target.starts_with(r"\\?\Volume{")
            })
        };
        if found.file_type().is_symlink() && !mounted() {
            return Ok(Some(folder.to_owned()));
        }
    }
    Ok(None)
}

fn accepted<T: Talk, A: Actions>(
    args: &[OsString],
    talk: &mut T,
    actions: &A,
) -> Result<(), String> {
    let given = one(args)?;
    let folder = walk::absolute(given)
        .map_err(|error| format!("{} cannot be looked at: {error}", given.display()))?;
    let shown = folder.display();
    let platform = platform_of(&folder)?;
    talk.say("The folder is accepted for actions.");
    let volume = volume_of(&folder)
        .map_err(|error| format!("The volume of {shown} is not told: {error}"))?;
    talk.say(&format!(
        "Volume: {}, {}, {}.",
        volume.root,
        volume.file_system,
        drive_kind(volume.kind)
    ));

    // Only the names at the top: the folder may be large, and on a slow server.
    let (mut files, mut folders, mut others) = (0u64, 0u64, 0u64);
    let mut smallest: Option<(u64, OsString)> = None;
    let listed =
        fs::read_dir(&folder).map_err(|error| format!("{shown} cannot be listed: {error}"))?;
    for entry in listed {
        let Ok((entry, found)) = entry.and_then(|entry| {
            let found = entry.metadata()?;
            Ok((entry, found))
        }) else {
            others += 1;
            continue;
        };
        if found.is_file() {
            files += 1;
            let size = (found.len(), entry.file_name());
            if smallest.as_ref().is_none_or(|smallest| size < *smallest) {
                smallest = Some(size);
            }
        } else if found.is_dir() {
            folders += 1;
        } else {
            others += 1;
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
    let Some((_, name)) = smallest else {
        talk.say("No file is at the top, so the Recycle Bin was not asked.");
        return Ok(());
    };
    ask_the_bin(&platform, &folder, &name, talk, actions)
}

fn ask_the_bin<T: Talk, A: Actions>(
    platform: &WinPlatform,
    folder: &Path,
    name: &OsString,
    talk: &mut T,
    actions: &A,
) -> Result<(), String> {
    let file = name.to_string_lossy();
    let root = folder.as_os_str().as_encoded_bytes();
    let held = platform
        .open(&[root, name.as_encoded_bytes()])
        .map_err(|why: Failure| format!("{file} cannot be opened: {}", failure(&why)))?;
    let state = platform
        .state(&held)
        .map_err(|why| format!("{file} cannot be asked what it is: {}", failure(&why)))?;
    if state.kind != Kind::File {
        return Err(format!("{file} is not a file any more."));
    }
    let size = Size {
        logical: state.logical,
        entries: 1,
        longest: 0,
        cloud: state.cloud,
    };
    match actions.bin_accepts(platform, &held, &size) {
        Ok(()) => talk.say(&format!("The Recycle Bin would take {file}.")),
        Err(why) => talk.say(&format!(
            "The Recycle Bin would not take {file}: {}.",
            no_bin(why)
        )),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
