//! `unhoard suggest`: what could be removed, and why. It reads only: nothing is carried out.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_rules::{Action, Answer, Level, Outcome, Question, Suggestion, Thresholds, suggest};
use unhoard_win::act::places::protected_places;
use unhoard_win::facts::Known;
use unhoard_win::scanner::Target;
use unhoard_win::store::Store;
use unhoard_win::volume::is_elevated;

use super::args::SuggestArgs;
use super::scan::{full_path, open_watched, save_watched, target_of};
use super::{Exit, Failure};
use crate::show::{envelope, printable, size};
use crate::terminal::{progress, say, watch_saying};
use crate::words;

/// How long all the questions about use may take together, from the first one.
const IN_USE_TIME: Duration = Duration::from_secs(30);
/// And how long the estimates of the zips may take together: past it, the one that is running
/// is given up and no further one begins.
const ZIP_TIME: Duration = Duration::from_secs(60);

/// What the rules say once nothing more is to be asked.
struct Settled {
    outcome: Outcome,
    /// The folders that could have been zipped and were not estimated.
    not_estimated: usize,
}

/// A question told apart from the others.
fn key(question: &Question) -> (u8, NodeId, Vec<NodeId>) {
    match question {
        &Question::InUse(node) => (0, node, Vec::new()),
        &Question::Versioned(folder) => (1, folder, Vec::new()),
        Question::ZipSaving { folder, without } => (2, *folder, without.clone()),
    }
}

/// The bytes that asking about the use of `node` may settle, for each entry to be asked about.
fn worth(tree: &Tree, node: NodeId) -> u64 {
    let totals = tree.totals(node);
    totals.allocated / totals.files.saturating_add(totals.dirs).max(1)
}

/// The entry a question is about.
fn subject(question: &Question) -> NodeId {
    match *question {
        Question::InUse(node) | Question::Versioned(node) => node,
        Question::ZipSaving { folder, .. } => folder,
    }
}

fn largest_first(tree: &Tree, nodes: &[NodeId]) -> Vec<NodeId> {
    let mut nodes = nodes.to_vec();
    nodes.sort_by_key(|&node| Reverse(tree.totals(node).allocated));
    nodes
}

/// How far the estimates of the zips have got.
#[derive(Default)]
struct ZipCount {
    seen: HashSet<NodeId>,
    begun: usize,
}

impl ZipCount {
    fn seen(&mut self, questions: &[Question]) {
        // One without an answer is asked for again, and is still one.
        self.seen
            .extend(questions.iter().filter_map(|question| match question {
                Question::ZipSaving { folder, .. } => Some(*folder),
                _ => None,
            }));
    }

    /// Which one begins, and out of how many.
    fn begin(&mut self) -> (usize, usize) {
        self.begun += 1;
        (self.begun, self.seen.len())
    }
}

/// Answers what the rules ask until there is nothing new. `None` if stopped.
fn settle(
    tree: &Tree,
    suggest: impl Fn(&[Answer]) -> Outcome,
    mut in_use: impl FnMut(&[NodeId], Instant) -> Vec<Answer>,
    mut answer: impl FnMut(&Question, Option<Instant>) -> Option<Answer>,
    now: impl Fn() -> Instant,
    stopped: impl Fn() -> bool,
) -> Option<Settled> {
    let mut answers = Vec::new();
    let mut asked = HashSet::new();
    let mut in_use_until = None;
    let mut zips_until = None;
    let mut not_estimated = 0;
    let mut outcome = suggest(&answers);
    loop {
        if stopped() {
            return None;
        }
        let new: Vec<&Question> = outcome
            .questions
            .iter()
            .filter(|&question| !asked.contains(&key(question)))
            .collect();
        // A zip leaves out what the other answers have settled, so it is estimated after them.
        let (zips, mut batch): (Vec<_>, Vec<_>) = new
            .into_iter()
            .partition(|question| matches!(question, Question::ZipSaving { .. }));
        if batch.is_empty() {
            batch = zips;
        }
        if batch.is_empty() {
            return Some(Settled {
                outcome,
                not_estimated,
            });
        }
        batch.sort_by_key(|&question| Reverse(tree.totals(subject(question)).allocated));
        let before = answers.len();
        let mut used = Vec::new();
        for question in batch {
            if stopped() {
                return None;
            }
            asked.insert(key(question));
            match *question {
                Question::InUse(node) => used.push(node),
                Question::ZipSaving { .. } => {
                    let until = *zips_until.get_or_insert_with(|| now() + ZIP_TIME);
                    let found = (now() < until)
                        .then(|| answer(question, Some(until)))
                        .flatten();
                    // Not begun, or cut short.
                    if found.is_none() && now() >= until {
                        not_estimated += 1;
                    }
                    answers.extend(found);
                }
                // Git has no time of its own.
                Question::Versioned(_) => answers.extend(answer(question, None)),
            }
        }
        if !used.is_empty() {
            // So that many small entries do not take the time of a few large ones.
            used.sort_by_key(|&node| Reverse(worth(tree, node)));
            let until = *in_use_until.get_or_insert_with(|| now() + IN_USE_TIME);
            answers.extend(in_use(&used, until));
        }
        // The rules take seconds on a large volume.
        if stopped() {
            return None;
        }
        // The same answers would only bring the same questions back.
        if answers.len() > before {
            outcome = suggest(&answers);
        }
    }
}

/// What is told of a scan.
struct Report<'a> {
    tree: &'a Tree,
    settled: &'a Settled,
    /// The places the scan could not read.
    unreadable: u64,
    elevated: bool,
    cloud_drive: bool,
    whole_volume: bool,
    /// The most paths of a suggestion that the text names.
    top: usize,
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

/// The sum of what is proposed at a level.
fn sum(suggestions: &[Suggestion], level: Level) -> u64 {
    suggestions
        .iter()
        .filter(|suggestion| suggestion.level == level)
        .fold(0, |sum, suggestion| sum.saturating_add(suggestion.bytes))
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
    let suggestions = &report.settled.outcome.suggestions;
    if suggestions.is_empty() {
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
    if suggestions.iter().any(|s| s.level != Level::Info) {
        writeln!(out)?;
        writeln!(out, "{}", words::NOTHING_REMOVED)?;
        let proposed = |action| suggestions.iter().any(|s| s.action == action);
        let deletes = proposed(Action::Delete) || proposed(Action::Choose);
        let lines = [
            (deletes, words::HOW_TO_DELETE),
            (proposed(Action::Zip), words::HOW_TO_ZIP),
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
            Ok::<_, String>((settled, protected.cloud_drive, known.whole_volume()))
        },
    );
    let (settled, cloud_drive, whole_volume) = match asked {
        Ok(asked) => asked,
        Err(why) => return Ok(failed(&why)),
    };
    let Some(settled) = settled else {
        say(&format!("unhoard: {}", words::SUGGESTING_STOPPED));
        return Ok(Exit::NotConfirmed);
    };

    let report = Report {
        tree,
        settled: &settled,
        unreadable: outcome.unreadable,
        elevated: is_elevated(),
        cloud_drive,
        whole_volume,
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

fn warn(text: &str) {
    say(&format!("unhoard: warning: {}", printable(text)));
}

fn failed(why: &str) -> Exit {
    say(&format!("unhoard: {}", printable(why)));
    Exit::Failed
}

#[cfg(test)]
mod tests;
