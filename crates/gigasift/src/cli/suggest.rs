//! `gigasift suggest`: what could be removed, and why. It reads only: nothing is carried out.

use std::cell::RefCell;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use gigasift_actions::{InPlaceItem, InPlacePlan, Place};
use gigasift_app::programs::Programs as _;
use gigasift_app::settings::nodes_at;
use gigasift_app::shrink::advice::{Advised, Least, Step, Within, advise};
use gigasift_app::suggest::{Settled, ZipCount, largest_first, settle, sum};
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};
use gigasift_rules::{Action, Level, Question, Suggestion, Thresholds, suggest};
use gigasift_win::act::estimate_item;
use gigasift_win::act::places::protected_places;
use gigasift_win::facts::Known;
use gigasift_win::programs::{WinPrograms, program_folders};
use gigasift_win::scanner::Target;
use gigasift_win::store::Store;
use gigasift_win::volume::{is_elevated, volume_of};
use serde_json::{Value, json};

use super::args::SuggestArgs;
use super::scan::{full_path, open_watched, save_watched, target_of};
use super::{Exit, Failure};
use crate::show::{envelope, printable, size};
use crate::terminal::{progress, say, watch_saying};
use crate::words;

/// What is told of a scan.
struct Report<'a> {
    tree: &'a Tree,
    settled: &'a Settled,
    /// The places the scan could not read.
    unreadable: u64,
    elevated: bool,
    cloud_drive: bool,
    whole_volume: bool,
    compress: &'a Compress,
    /// The most paths of a suggestion that the text names.
    top: usize,
}

/// The folders of programs that are worth compressing where they are.
#[derive(Default)]
struct Compress {
    /// The largest first.
    found: Vec<Advised>,
    not_estimated: u64,
}

impl Compress {
    fn saving(&self) -> u64 {
        let savings = self.found.iter().map(Advised::saving);
        savings.fold(0, u64::saturating_add)
    }
}

/// The paths of `nodes`, the largest first, at most `top` of them and how many are left.
fn list(tree: &Tree, nodes: &[NodeId], top: usize, out: &mut impl Write) -> io::Result<()> {
    let nodes = largest_first(tree, nodes);
    for &node in nodes.iter().take(top) {
        writeln!(out, "      {}", printable(&full_path(tree, node)))?;
    }
    match nodes.len().saturating_sub(top) {
        0 => Ok(()),
        more => writeln!(out, "      and {more} more"),
    }
}

fn write_suggestion(
    report: &Report<'_>,
    suggestion: &Suggestion,
    out: &mut impl Write,
) -> io::Result<()> {
    let title = words::rule_title(suggestion.rule);
    writeln!(out, "\n  {title}, {}", size(suggestion.bytes))?;
    let why = words::why(suggestion, &Thresholds::default(), size);
    writeln!(out, "    {}", printable(&why))?;
    writeln!(out, "    {}", printable(&words::what_happens(suggestion)))?;
    if report.top == 0 {
        return Ok(());
    }
    if !suggestion.after.is_empty() {
        writeln!(out, "    {}", words::REMOVE_FIRST)?;
        list(report.tree, &suggestion.after, report.top, out)?;
        writeln!(out, "    {}", words::THEN_ZIP)?;
    }
    list(report.tree, &suggestion.nodes, report.top, out)
}

fn write_text(report: &Report<'_>, out: &mut impl Write) -> io::Result<()> {
    if report.cloud_drive {
        return writeln!(out, "{}", words::CLOUD_DRIVE);
    }
    if !report.whole_volume {
        writeln!(out, "{}", words::ONLY_A_FOLDER)?;
    }
    if report.unreadable > 0 {
        writeln!(
            out,
            "{}",
            words::not_seen(report.unreadable, report.elevated)
        )?;
    }
    if report.settled.not_estimated > 0 {
        let not_estimated = words::not_estimated(report.settled.not_estimated);
        writeln!(out, "{not_estimated}")?;
    }
    let compress = report.compress;
    if compress.not_estimated > 0 {
        let not_estimated = words::not_estimated_in_place(compress.not_estimated);
        writeln!(out, "{not_estimated}")?;
    }
    let suggestions = &report.settled.outcome.suggestions;
    if suggestions.is_empty() && compress.found.is_empty() {
        return writeln!(out, "{}", words::NOTHING_SUGGESTED);
    }
    let parts = [
        (Level::Safe, words::SAFE_HEADING),
        (Level::Review, words::REVIEW_HEADING),
        (Level::Info, words::INFORMATION_HEADING),
    ];
    for (level, heading) in parts {
        let mut part = suggestions.iter().filter(|s| s.level == level).peekable();
        if part.peek().is_none() {
            continue;
        }
        match level {
            Level::Info => writeln!(out, "\n{heading}")?,
            _ => writeln!(out, "\n{heading}: {}", size(sum(suggestions, level)))?,
        }
        for suggestion in part {
            write_suggestion(report, suggestion, out)?;
        }
    }
    write_compress(report, out)?;
    if !compress.found.is_empty() || suggestions.iter().any(|s| s.level != Level::Info) {
        writeln!(out)?;
        writeln!(out, "{}", words::NOTHING_REMOVED)?;
        let proposed = |action| suggestions.iter().any(|s| s.action == action);
        let deletes = proposed(Action::Delete) || proposed(Action::Choose);
        let lines = [
            (deletes, words::HOW_TO_DELETE),
            (proposed(Action::Zip), words::HOW_TO_ZIP),
            (!compress.found.is_empty(), words::HOW_TO_COMPRESS),
            (true, words::HOW_TO_FIND_COPIES),
        ];
        for line in lines
            .iter()
            .filter(|(shown, _)| *shown)
            .flat_map(|(_, said)| *said)
        {
            writeln!(out, "{line}")?;
        }
    }
    Ok(())
}

/// Out of every sum: nothing is removed.
fn write_compress(report: &Report<'_>, out: &mut impl Write) -> io::Result<()> {
    let compress = report.compress;
    if compress.found.is_empty() {
        return Ok(());
    }
    let heading = words::COMPRESS_HEADING;
    writeln!(out, "\n{heading}: about {} less", size(compress.saving()))?;
    writeln!(out, "  {}", words::COMPRESS_WHY)?;
    if report.top == 0 {
        return Ok(());
    }
    for advised in compress.found.iter().take(report.top) {
        let path = printable(&full_path(report.tree, advised.node));
        let would = words::worth_compressing(advised.before, advised.expected, size);
        writeln!(out, "      {path}, {would}")?;
    }
    match compress.found.len().saturating_sub(report.top) {
        0 => Ok(()),
        more => writeln!(out, "      and {more} more"),
    }
}

fn compress_json(tree: &Tree, advised: &Advised) -> Value {
    json!({
        "path": full_path(tree, advised.node),
        "files": advised.files,
        "bytes": advised.before,
        "expected": advised.expected,
        "saving": advised.saving(),
    })
}

fn suggestion_json(tree: &Tree, suggestion: &Suggestion) -> Value {
    let paths = |nodes: &[NodeId]| -> Vec<String> {
        largest_first(tree, nodes)
            .into_iter()
            .map(|node| full_path(tree, node))
            .collect()
    };
    json!({
        "rule": words::rule_name(suggestion.rule),
        "level": words::level_name(suggestion.level),
        "app": suggestion.evidence.app,
        "action": words::proposed_action_name(suggestion.action),
        "bytes": suggestion.bytes,
        "why": words::why(suggestion, &Thresholds::default(), size),
        "what_happens": words::what_happens(suggestion),
        "paths": paths(&suggestion.nodes),
        "after": paths(&suggestion.after),
        "synced": suggestion.synced,
        "days_still": suggestion.evidence.days_still,
        "use_unchecked": suggestion.evidence.use_unchecked,
    })
}

fn write_json(report: &Report<'_>, out: &mut impl Write) -> io::Result<()> {
    let suggestions = &report.settled.outcome.suggestions;
    let value = envelope(
        "suggest",
        [
            (
                "suggestions",
                suggestions
                    .iter()
                    .map(|suggestion| suggestion_json(report.tree, suggestion))
                    .collect(),
            ),
            (
                "sums",
                json!({
                    "safe": sum(suggestions, Level::Safe),
                    "review": sum(suggestions, Level::Review),
                }),
            ),
            ("not_estimated", json!(report.settled.not_estimated)),
            (
                "compress",
                (report.compress.found.iter())
                    .map(|advised| compress_json(report.tree, advised))
                    .collect(),
            ),
            (
                "compress_not_estimated",
                json!(report.compress.not_estimated),
            ),
            ("unreadable", json!(report.unreadable)),
            ("cloud_drive", json!(report.cloud_drive)),
            ("whole_volume", json!(report.whole_volume)),
        ],
    );
    serde_json::to_writer_pretty(&mut *out, &value)?;
    writeln!(out)
}

pub fn run(args: &SuggestArgs, out: &mut impl Write) -> Result<Exit, Failure> {
    let (target, _) = target_of(&args.target)?;
    let root = match &target {
        Target::Volume(volume) => PathBuf::from(&volume.root),
        Target::Folder(folder) => folder.clone(),
    };
    let can_compress = match &target {
        Target::Volume(volume) => volume.compresses_in_place(),
        Target::Folder(folder) => volume_of(folder).is_ok_and(|on| on.compresses_in_place()),
    };
    let store = Store::for_user();
    let mut opened = open_watched(&args.target, &target, store.as_ref(), false)?;
    if let Some(why) = save_watched(&mut opened, store.as_ref()) {
        warn(&words::scan_not_saved(&why));
    }

    // Held to the end, so that Ctrl+C stops the command in its own words.
    let watched = progress();
    let outcome = &opened.outcome;
    let tree = &outcome.tree;
    let doing = Mutex::new(Doing::Looking(Instant::now()));
    // One line on the screen from here to the end of the asking.
    let asked = watch_saying(
        || Some(lock(&doing).line(Instant::now())),
        || {
            let protected =
                protected_places(tree, &root).map_err(|error| words::places_error(&error))?;
            let known = Known::of(tree, &root, &protected, &outcome.unreadable_folders)
                .map_err(|error| error.to_string())?
                .stopping_with(watched.clone());
            let settled = ask(tree, &known, &doing, || watched.is_cancelled());
            let compress = if protected.cloud_drive || !can_compress {
                Compress::default()
            } else {
                worth_compressing(tree, &protected.places, &doing, &watched)
            };
            // Stopped here too, it tells nothing.
            let settled = settled.filter(|_| !watched.is_cancelled());
            let about = (protected.cloud_drive, known.whole_volume());
            Ok::<_, String>((settled, compress, about))
        },
    );
    let (settled, compress, (cloud_drive, whole_volume)) = match asked {
        Ok(asked) => asked,
        Err(why) => return Ok(failed(&why)),
    };
    let Some(settled) = settled else {
        say(&format!("gigasift: {}", words::SUGGESTING_STOPPED));
        return Ok(Exit::NotConfirmed);
    };

    let report = Report {
        tree,
        settled: &settled,
        unreadable: outcome.unreadable,
        elevated: is_elevated(),
        cloud_drive,
        whole_volume,
        compress: &compress,
        top: args.top,
    };
    if args.json {
        write_json(&report, out)?;
    } else {
        write_text(&report, out)?;
    }
    out.flush()?;
    Ok(Exit::Done)
}

/// What the asking is busy with, for the line on the screen.
enum Doing {
    /// The rules, or what they are to be told of this PC, since the moment they began.
    Looking(Instant),
    Saying(String),
    Estimating {
        number: usize,
        of: usize,
        counted: Arc<Progress>,
    },
}

impl Doing {
    fn line(&self, now: Instant) -> String {
        match self {
            Self::Looking(since) => words::looking(now.duration_since(*since).as_secs()),
            Self::Saying(said) => said.clone(),
            Self::Estimating {
                number,
                of,
                counted,
            } => words::estimating_zip(
                *number,
                *of,
                counted.items(),
                counted.bytes_done(),
                counted.bytes_total(),
                size,
            ),
        }
    }
}

fn lock(doing: &Mutex<Doing>) -> std::sync::MutexGuard<'_, Doing> {
    doing.lock().unwrap_or_else(PoisonError::into_inner)
}

/// [`settle`] with the rules and this PC, telling in `doing` what is being looked at.
fn ask(
    tree: &Tree,
    known: &Known,
    doing: &Mutex<Doing>,
    stopped: impl Fn() -> bool,
) -> Option<Settled> {
    let show = |now: Doing| *lock(doing) = now;
    let zips = RefCell::new(ZipCount::default());
    settle(
        tree,
        |answers| {
            show(Doing::Looking(Instant::now()));
            let outcome = known.with_facts(answers, |facts| suggest(tree, facts));
            zips.borrow_mut().seen(&outcome.questions);
            outcome
        },
        |nodes, until| {
            show(Doing::Saying(words::checking_use(nodes.len())));
            known.answers_in_use(tree, nodes, until)
        },
        |question, until| {
            let until = until.unwrap_or_else(Instant::now);
            if !matches!(question, Question::ZipSaving { .. }) {
                show(Doing::Saying(words::ASKING_GIT.to_string()));
                return known.answer(tree, question, until);
            }
            let (number, of) = zips.borrow_mut().begin();
            let counted = Arc::new(Progress::default());
            show(Doing::Estimating {
                number,
                of,
                counted: Arc::clone(&counted),
            });
            known.answer_counted(tree, question, until, &counted)
        },
        Instant::now,
        stopped,
    )
}

/// The folders of programs worth compressing, with the limits of a new installation.
fn worth_compressing(
    tree: &Tree,
    places: &[Place],
    doing: &Mutex<Doing>,
    stop: &Progress,
) -> Compress {
    *lock(doing) = Doing::Looking(Instant::now());
    let listed = WinPrograms::default().list(stop).unwrap_or_default();
    let folders = listed.iter().filter_map(|program| program.folder.as_ref());
    let programs: Vec<_> = folders.flat_map(|folder| nodes_at(tree, folder)).collect();
    let within = Within {
        places,
        program_folders: &program_folders(),
        programs: &programs,
        ignored: &[],
    };
    let mut compress = Compress::default();
    let tell = |step| match step {
        Step::Estimating { number, of } => {
            let line = words::estimating_in_place(number, of);
            *lock(doing) = Doing::Saying(line);
        }
        Step::Found(advised) => compress.found.push(advised),
    };
    let expected = |plan: &InPlacePlan<'_>, item: &InPlaceItem| estimate_item(plan, item, stop);
    let left = advise(
        tree,
        &within,
        Least::default(),
        expected,
        tell,
        Instant::now,
    );
    // Without all the places that are protected nothing is proposed.
    compress.not_estimated = left.unwrap_or(0);
    compress
}

fn warn(text: &str) {
    say(&format!("gigasift: warning: {}", printable(text)));
}

fn failed(why: &str) -> Exit {
    say(&format!("gigasift: {}", printable(why)));
    Exit::Failed
}

#[cfg(test)]
mod tests;
