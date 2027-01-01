//! `gigasift compress` and `gigasift decompress`: what would change, the question, and what did.
//! Nothing is taken away here, and so neither the Recycle Bin nor a review has a part.

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use gigasift_actions::{
    Choice, InPlace, InPlaceItem, InPlacePlan, InPlaceStop, Left, LeftFiles, ROOM_TO_LEAVE,
    Resized, Stop, Unfit, Way,
};
use gigasift_app::removal::RemovalEngine;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_win::act::{WinPlatform, estimate_item, operate_in_place};
use gigasift_win::locate;
use serde_json::{Value, json};

use super::engine::{Engine, Windows};
use super::scanned::{Found, Trouble, scan_around};
use super::{Desk, YES, save_scans};
use crate::cli::args::InPlaceArgs;
use crate::cli::{Exit, Failure};
use crate::show::{envelope, joined, printable, size, spelled};
use crate::terminal::{self, Talk, terminal, watch};
use crate::words;

pub fn run(args: &InPlaceArgs, out: &mut impl Write) -> Result<Exit, Failure> {
    let mut desk = Desk {
        talk: &mut terminal(),
        out,
        err: io::stderr(),
        out_is_seen: io::stdout().is_terminal(),
        json: args.json,
        progress: &terminal::progress,
    };
    press(args, &mut desk)
}

/// A folder or file, and what is known of it so far.
struct Entry {
    path: String,
    /// How many files would be changed, and what they take.
    files: u64,
    before: u64,
    /// What they would take, as far as that can be told.
    expected: u64,
    left: LeftFiles,
    done: Option<Resized>,
    /// Why nothing was begun.
    not_begun: Option<(&'static str, String)>,
}

struct Refused {
    path: String,
    reason: &'static str,
    text: String,
}

struct Report {
    way: Way,
    dry_run: bool,
    entries: Vec<Entry>,
    refused: Vec<Refused>,
    missing: Vec<String>,
    stopped: Option<&'static str>,
}

/// What is to be done on one disk, and where its entries begin in the report.
struct Job<'t> {
    platform: &'t WinPlatform,
    plan: InPlacePlan<'t>,
    first: usize,
}

impl Report {
    fn refuse(&mut self, path: String, reason: &'static str, text: String) {
        self.refused.push(Refused { path, reason, text });
    }

    fn leaves_out(&self) -> bool {
        !self.refused.is_empty() || !self.missing.is_empty()
    }

    fn has_work(&self) -> bool {
        self.entries.iter().any(|entry| entry.files > 0)
    }

    /// What all files took, and what they take now.
    fn sums(&self) -> (u64, u64) {
        let done = self.entries.iter().filter_map(|entry| entry.done.as_ref());
        done.fold((0, 0), |(before, after), done| {
            (before + done.before, after + done.after)
        })
    }

    /// Whether all that could be expected was done.
    fn is_whole(&self) -> bool {
        let fine = |done: &Resized| {
            let missed = done.left.keys().any(|&why| is_trouble(why));
            done.not_reached == 0 && !missed
        };
        let mut entries = self.entries.iter().filter(|entry| entry.files > 0);
        let fine = |entry: &Entry| entry.done.as_ref().is_some_and(fine);
        !self.leaves_out() && entries.all(fine)
    }

    fn exit(&self) -> Exit {
        let changed = self.entries.iter().filter_map(|entry| entry.done.as_ref());
        let changed: u64 = changed.map(|done| done.files).sum();
        if self.stopped == Some(words::CANCELLED_NAME) {
            Exit::NotConfirmed
        } else if self.is_whole() && self.stopped.is_none() {
            Exit::Done
        } else if changed > 0 {
            Exit::Partly
        } else {
            Exit::Failed
        }
    }

    /// How the command ends if nothing is to be begun: with nothing asked that can be done, or
    /// with nothing left to do.
    fn idle_exit(&self) -> Exit {
        match (self.leaves_out(), self.entries.is_empty()) {
            (false, _) => Exit::Done,
            (true, false) => Exit::Partly,
            (true, true) => Exit::Failed,
        }
    }

    fn list(&self) -> String {
        let mut text = String::new();
        if !self.entries.is_empty() {
            text.push_str(&format!("{}\n", words::to_resize(self.way)));
        }
        for entry in &self.entries {
            text.push_str(&format!("  {}\n", printable(&entry.path)));
            let line = match entry.files {
                0 => words::nothing_to_resize(self.way).to_string(),
                files => words::would_take(
                    self.way,
                    &words::files(Some(files)),
                    entry.before,
                    entry.expected,
                    size,
                ),
            };
            text.push_str(&format!("      {line}\n"));
            text.push_str(&left_line(self.way, &entry.left));
        }
        text.push_str(&self.left_alone());
        let work = self.entries.iter().filter(|entry| entry.files > 0);
        let count = work.clone().count();
        if count > 1 {
            let (before, expected) = work.fold((0, 0), |(before, expected), entry| {
                (before + entry.before, expected + entry.expected)
            });
            let line = words::resize_in_all(self.way, before, expected, size);
            text.push_str(&format!("\n{line}\n"));
        }
        text
    }

    fn left_alone(&self) -> String {
        if !self.leaves_out() {
            return String::new();
        }
        let missing = self.missing.iter().map(|path| (path, words::NOT_THERE));
        let refused = self.refused.iter();
        let refused = refused.map(|refused| (&refused.path, refused.text.as_str()));
        let lines = refused.chain(missing).map(|(path, why)| {
            let (path, why) = (printable(path), printable(why));
            format!("  {path}\n      {why}\n")
        });
        format!("{}\n{}", words::LEFT_ALONE, lines.collect::<String>())
    }

    fn results(&self) -> String {
        let mut text = String::new();
        for entry in self.entries.iter().filter(|entry| entry.files > 0) {
            text.push_str(&format!("{}\n", printable(&entry.path)));
            if let Some((_, why)) = &entry.not_begun {
                text.push_str(&format!("  {}\n", printable(why)));
            }
            let Some(done) = &entry.done else {
                continue;
            };
            let files = words::files(Some(done.files));
            let line = words::resized_now(self.way, &files, done.before, done.after, size);
            text.push_str(&format!("  {line}\n"));
            text.push_str(&left_line(self.way, &done.left));
            if done.not_reached > 0 {
                let line = words::files_not_reached(done.not_reached);
                text.push_str(&format!("      {line}\n"));
            }
        }
        let (before, after) = self.sums();
        let line = words::space_change(before, after, size);
        text.push_str(&format!("\n{line}\n"));
        text
    }

    fn json(&self) -> Value {
        let counts = |left: &LeftFiles| {
            let counts = left.iter();
            let counts =
                counts.map(|(&why, &count)| (words::left_why_name(why).into(), json!(count)));
            Value::Object(counts.collect())
        };
        let items = self.entries.iter().map(|entry| {
            let done = entry.done.as_ref();
            let not_begun = entry.not_begun.as_ref();
            json!({
                "path": entry.path,
                "files": entry.files,
                "before": done.map_or(entry.before, |done| done.before),
                "expected": entry.expected,
                "after": done.map(|done| done.after),
                "changed": done.map(|done| done.files),
                "not_reached": done.map(|done| done.not_reached),
                "left": counts(done.map_or(&entry.left, |done| &done.left)),
                "reason": not_begun.map(|(reason, _)| reason),
                "detail": not_begun.map(|(_, text)| text),
            })
        });
        let refused = self
            .refused
            .iter()
            .map(|left| json!({ "path": left.path, "reason": left.reason, "detail": left.text }));
        let (before, after) = self.sums();
        envelope(
            words::way_name(self.way),
            [
                ("dry_run", json!(self.dry_run)),
                ("items", items.collect()),
                ("refused", refused.collect()),
                ("missing", json!(self.missing)),
                ("before", json!(before)),
                ("after", json!(after)),
                ("stopped", json!(self.stopped)),
            ],
        )
    }
}

/// Whether the file was to be changed and something was in the way.
fn is_trouble(why: Left) -> bool {
    match why {
        Left::Small
        | Left::Cloud
        | Left::Driver
        | Left::Already
        | Left::NotSmaller
        | Left::Special => false,
        Left::InUse | Left::Denied | Left::Changed | Left::Missing | Left::Failed => true,
    }
}

fn left_line(way: Way, left: &LeftFiles) -> String {
    if left.is_empty() {
        return String::new();
    }
    let reasons = left.iter();
    let reasons = reasons.map(|(&why, &count)| format!("{count} {}", words::left_why(way, why)));
    let reasons: Vec<_> = reasons.collect();
    format!("      {}\n", words::left_as_they_are(&reasons.join(", ")))
}

fn press<T: Talk, O: Write, W: Write>(
    args: &InPlaceArgs,
    desk: &mut Desk<'_, T, O, W>,
) -> Result<Exit, Failure> {
    let mut report = Report {
        way: args.way,
        dry_run: args.dry_run,
        entries: Vec::new(),
        refused: Vec::new(),
        missing: Vec::new(),
        stopped: None,
    };
    let (located, failed) = Windows.roots(&args.paths);
    let wildcard = failed
        .iter()
        .find(|(_, error)| words::locate_refusal(error) == Some(locate::Refusal::Wildcard));
    if let Some((typed, error)) = wildcard {
        desk.say(&format!("gigasift: {}: {error}", spelled(typed)));
        return Ok(Exit::Usage);
    }
    for (typed, error) in &failed {
        let path = spelled(typed);
        if words::locate_refusal(error) == Some(locate::Refusal::Nothing) {
            report.missing.push(path);
        } else {
            report.refuse(path, words::unlocated_name(error), error.to_string());
        }
    }
    let mut found = Vec::new();
    for located in located {
        // The choice has no part in it.
        match scan_around(&Windows, desk, located, Choice::Recycle) {
            Ok(all) => found.push(all),
            Err((Trouble::Cancelled, _)) => return cancelled_early(&mut report, desk),
            Err((trouble, items)) => {
                for item in items {
                    report.refuse(spelled(&item), trouble.name(), trouble.text());
                }
            }
        }
    }
    let mut jobs = Vec::new();
    for found in &found {
        match planned(&mut report, desk, found) {
            Ok(Some(job)) => jobs.push(job),
            Ok(None) => {}
            Err(Cancelled) => return cancelled_early(&mut report, desk),
        }
    }
    if let Some(exit) = stops_at_the_list(args, &mut report, desk, &found)? {
        return finish(&report, desk, exit);
    }

    // Kept until the results are printed: Ctrl+C must not end the program before.
    let work = (desk.progress)();
    for job in &jobs {
        let count = job.plan.items().len();
        let entries = &mut report.entries[job.first..][..count];
        if report.stopped.is_some() || entries.iter().all(|entry| entry.files == 0) {
            continue;
        }
        let done = watch(&work, words::resizing(args.way), || {
            operate_in_place(job.platform, &job.plan, &work)
        });
        match done {
            Ok(outcome) => {
                for (entry, done) in entries.iter_mut().zip(outcome.results) {
                    entry.done = Some(done);
                }
                if let Some(stop) = outcome.stopped {
                    let (name, text) = stopped(stop);
                    report.stopped = Some(name);
                    if let Some(text) = text {
                        desk.say(&format!("gigasift: {text}"));
                    }
                }
            }
            Err(error) => {
                let why = words::not_begun_error(&error);
                for entry in entries {
                    entry.not_begun = Some((words::not_begun_error_name(&error), why.clone()));
                }
            }
        }
    }
    desk.tell(&format!("\n{}", report.results()), false);
    if report.stopped == Some(words::CANCELLED_NAME) {
        desk.say(words::CANCELLED);
    }
    let exit = report.exit();
    finish(&report, desk, exit)
}

struct Cancelled;

/// What would be done on one disk, with what it would take. Everything that is left out of it is
/// told in the report.
fn planned<'t, T: Talk, O: Write, W: Write>(
    report: &mut Report,
    desk: &mut Desk<'_, T, O, W>,
    found: &'t Found<WinPlatform>,
) -> Result<Option<Job<'t>>, Cancelled> {
    let Found { scanned, items } = found;
    let tree = scanned.tree();
    let platform = &scanned.platform;
    let mut chosen: Vec<NodeId> = Vec::new();
    for item in items {
        match item {
            Ok(request) => match Windows.unopenable(tree, request.node) {
                Some(why) => {
                    let path = joined(tree.path(request.node));
                    report.refuse(path, words::UNOPENABLE_NAME, why);
                }
                None => chosen.push(request.node),
            },
            Err(path) => refuse_unseen(report, path),
        }
    }
    let refuse_all = |report: &mut Report, name, text: String| {
        for &node in &chosen {
            report.refuse(joined(tree.path(node)), name, text.clone());
        }
    };
    if !platform.compresses_in_place() {
        refuse_all(report, words::NOT_NTFS_NAME, words::NOT_NTFS.to_string());
        return Ok(None);
    }
    let plan = match InPlacePlan::new(tree, &scanned.places, report.way, &chosen) {
        Ok(plan) => plan,
        Err(why) => {
            refuse_all(report, words::SCAN_OUTDATED_NAME, why.to_string());
            return Ok(None);
        }
    };
    for &(node, why) in plan.refused() {
        let (name, text) = match why {
            Unfit::Guard(why) => (words::refusal_name(why), words::not_resized(why)),
            Unfit::Synced(_) => (words::SYNCED_NAME, words::SYNCED.to_string()),
            Unfit::Link => (words::LINK_NAME, words::IS_A_LINK.to_string()),
        };
        report.refuse(joined(tree.path(node)), name, text);
    }
    if report.way == Way::Decompress && plan.growth() > 0 {
        let needed = plan.growth().saturating_add(ROOM_TO_LEAVE);
        let free = platform.free_space().unwrap_or(0);
        if free < needed {
            let text = words::no_room(&size(free), &size(needed));
            for item in plan.items() {
                let path = joined(tree.path(item.node));
                report.refuse(path, words::NO_ROOM_NAME, text.clone());
            }
            return Ok(None);
        }
    }
    let first = report.entries.len();
    let work = (desk.progress)();
    for item in plan.items() {
        let expected = match report.way {
            Way::Decompress => item.logical,
            Way::Compress => watch(&work, words::ESTIMATING_IN_PLACE, || {
                estimate_item(&plan, item, &work)
            })
            .ok_or(Cancelled)?
            .min(item.allocated),
        };
        report.entries.push(entry(tree, item, expected));
    }
    Ok(Some(Job {
        platform,
        plan,
        first,
    }))
}

fn entry(tree: &Tree, item: &InPlaceItem, expected: u64) -> Entry {
    Entry {
        path: joined(tree.path(item.node)),
        files: item.files.len() as u64,
        before: item.allocated,
        expected,
        left: item.left.clone(),
        done: None,
        not_begun: None,
    }
}

fn refuse_unseen(report: &mut Report, path: &Path) {
    let why = gigasift_actions::Refusal::NotInTree;
    report.refuse(spelled(path), words::refusal_name(why), words::refusal(why));
}

/// Shows the list and asks. `None` if the work is to begin.
fn stops_at_the_list<T: Talk, O: Write, W: Write>(
    args: &InPlaceArgs,
    report: &mut Report,
    desk: &mut Desk<'_, T, O, W>,
    found: &[Found<WinPlatform>],
) -> Result<Option<Exit>, Failure> {
    let works = report.has_work();
    let asks = works && !args.dry_run && !args.yes && desk.talk.is_interactive();
    let mut list = report.list();
    if args.dry_run {
        list.push_str(&format!("{}\n", words::DRY_RUN));
    }
    if let Err(error) = desk.list(&list, asks) {
        if args.dry_run && !desk.json {
            return Err(error.into());
        }
        if !args.dry_run {
            report.stopped = Some(words::LIST_NOT_SHOWN_NAME);
            let why = words::list_not_shown(&error.to_string());
            desk.say(&format!("gigasift: {why}"));
            return Ok(Some(Exit::Failed));
        }
    }
    save_scans(&Windows, desk, found);
    if args.yes && report.leaves_out() {
        desk.say(match args.dry_run {
            true => words::YES_WOULD_STOP,
            false => words::YES_STOPS,
        });
        if !args.dry_run {
            report.stopped = Some(words::NOT_CONFIRMED_NAME);
        }
        return Ok(Some(Exit::Failed));
    }
    if args.dry_run || !works {
        return Ok(Some(report.idle_exit()));
    }
    if args.yes {
        return Ok(None);
    }
    if !asks {
        report.stopped = Some(words::NOT_ASKED_NAME);
        desk.say(words::no_terminal(!report.leaves_out()));
        return Ok(Some(Exit::NotConfirmed));
    }
    let answer = desk.is_answered(words::resize_question(args.way), YES);
    if matches!(answer, Ok(true)) {
        return Ok(None);
    }
    if (desk.progress)().is_cancelled() {
        report.stopped = Some(words::CANCELLED_NAME);
        desk.say(words::CANCELLED_EARLY);
    } else if let Err(error) = answer {
        report.stopped = Some(words::NOT_ASKED_NAME);
        desk.say(&words::not_asked(&error.to_string()));
    } else {
        report.stopped = Some(words::NOT_CONFIRMED_NAME);
        desk.say(words::NOTHING_DONE);
    }
    Ok(Some(Exit::NotConfirmed))
}

/// What to say of it, unless it was asked for.
fn stopped(stop: InPlaceStop) -> (&'static str, Option<String>) {
    match stop {
        InPlaceStop::Cancelled => (words::CANCELLED_NAME, None),
        InPlaceStop::NoRoom => (
            words::NO_ROOM_NAME,
            Some(words::NO_ROOM_ANY_MORE.to_owned()),
        ),
        InPlaceStop::Ledger { error, unrecorded } => {
            let stop = Stop::Ledger { error, unrecorded };
            (words::stop_name(&stop), Some(words::stop(&stop)))
        }
    }
}

fn cancelled_early<T: Talk, O: Write, W: Write>(
    report: &mut Report,
    desk: &mut Desk<'_, T, O, W>,
) -> Result<Exit, Failure> {
    report.stopped = Some(words::CANCELLED_NAME);
    desk.say(words::CANCELLED_EARLY);
    finish(report, desk, Exit::NotConfirmed)
}

/// Prints the one object, if that is what was asked for.
fn finish<T: Talk, O: Write, W: Write>(
    report: &Report,
    desk: &mut Desk<'_, T, O, W>,
    exit: Exit,
) -> Result<Exit, Failure> {
    if !desk.json {
        return Ok(exit);
    }
    let object = format!("{:#}\n", report.json());
    if let Err(error) = desk.print(&object) {
        if report.dry_run && error.kind() != io::ErrorKind::BrokenPipe {
            return Err(error.into());
        }
        // What was done has to be told.
        _ = desk.print_aside(&object);
    }
    Ok(exit)
}
