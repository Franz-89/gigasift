//! What a removal shows to a person.

use std::fmt::Write;

use super::report::{Entry, Last, Now, Report, SharedSpace, Zip};
use crate::cli::args::Verb;
use crate::show::{printable, size};
use crate::words;

/// Notes below a path begin where the path does.
const INDENT: &str = "                            ";

fn add(text: &mut String, line: &str) {
    // Writing to a string does not fail.
    _ = writeln!(text, "{}", printable(line));
}

/// A heading with an empty line before it, unless it is the first.
fn heading(text: &mut String, line: &str) {
    if !text.is_empty() {
        text.push('\n');
    }
    add(text, line);
}

fn entry(text: &mut String, entry: &Entry) {
    let files = words::files(entry.files);
    add(
        text,
        &format!("{:>12}  {files:>12}  {}", size(entry.size), entry.path),
    );
}

fn note(text: &mut String, note: &str) {
    add(text, &format!("{INDENT}{note}"));
}

fn warnings(text: &mut String, entry: &Entry) {
    for &warning in &entry.warnings {
        note(text, &words::warned(words::item_warning(warning)));
    }
}

/// A path with what is to say of it below.
fn told(text: &mut String, path: &str, about: &str) {
    add(text, &format!("  {path}"));
    add(text, &format!("      {about}"));
}

fn shared<'s>(
    text: &mut String,
    report: &Report,
    groups: impl IntoIterator<Item = &'s SharedSpace>,
) {
    for shared in groups {
        heading(text, &words::shared_by(&size(shared.size)));
        for &at in &shared.items {
            add(text, &format!("  {}", report.items[at].path));
        }
    }
}

/// The paths that go with an item, with that.
fn included<'p>(text: &mut String, pairs: impl IntoIterator<Item = (&'p str, &'p str)>) {
    let mut pairs = pairs.into_iter().peekable();
    if pairs.peek().is_some() {
        heading(text, words::INSIDE_ANOTHER);
    }
    for (path, item) in pairs {
        told(text, path, &words::inside(item));
    }
}

/// The zip that a folder is to get.
fn planned(zip: &Zip) -> String {
    match &zip.expected {
        Ok(expected) => {
            let saved = zip.holds.saturating_sub(*expected);
            let saved = (saved > 0).then(|| size(saved));
            words::zip_to(&zip.to, &size(*expected), saved.as_deref())
        }
        Err(why) => words::zip_untold(&zip.to, why),
    }
}

/// The zips of these items, whatever became of their folders.
fn zips(text: &mut String, report: &Report, items: impl Iterator<Item = usize>) {
    let mut written = items
        .filter_map(|at| {
            let (path, bytes) = report.items[at].zip.as_ref()?.made.as_ref()?;
            Some((at, path, *bytes))
        })
        .peekable();
    if written.peek().is_some() {
        heading(text, words::ZIPS_WRITTEN);
    }
    for (at, path, bytes) in written {
        add(text, &format!("{:>12}  {path}", size(bytes)));
        if !report.is_at(at, Now::InBin) && !report.is_at(at, Now::Deleted) {
            note(text, words::BOTH_ARE_THERE);
        }
    }
}

/// Everything that will happen, before it does.
pub fn list(report: &Report) -> String {
    let mut text = String::new();
    if !report.items.is_empty() {
        let title = match report.verb {
            Verb::Delete => words::TO_BIN,
            Verb::Zip => words::TO_ZIP,
        };
        heading(&mut text, title);
        for item in &report.items {
            entry(&mut text, item);
            if let Some(zip) = &item.zip {
                note(&mut text, &planned(zip));
            }
            warnings(&mut text, item);
        }
    }
    shared(&mut text, report, &report.shared);
    let inside = report.included.iter();
    included(
        &mut text,
        inside.map(|(path, at)| (path.as_str(), report.items[*at].path.as_str())),
    );
    if report.leaves_out() {
        heading(&mut text, words::LEFT_ALONE);
        left_out(&mut text, report);
    }
    for short in &report.short_of_space {
        heading(&mut text, &words::warned(short));
    }
    let sum = match (report.verb, report.items.len()) {
        (Verb::Delete, 0) => words::NOTHING_TO_MOVE.to_owned(),
        (Verb::Delete, items) => words::to_bin_in_all(items, &size(report.to_bin)),
        (Verb::Zip, 0) => words::NOTHING_TO_ZIP.to_owned(),
        (Verb::Zip, items) => {
            let written = report.expected().map(|(_, bytes)| bytes);
            let written = written.fold(0, u64::saturating_add);
            let untold = report.expected().count() < items;
            words::to_zip_in_all(items, &size(report.to_bin), &size(written), untold)
        }
    };
    heading(&mut text, &sum);
    text
}

fn left_out(text: &mut String, report: &Report) {
    for path in &report.missing {
        let nothing = unhoard_win::locate::Refusal::Nothing.to_string();
        told(text, path, &nothing);
    }
    for left in &report.refused {
        told(text, &left.path, &left.text);
    }
}

/// What `--yes` does not go on with.
pub fn objections(report: &Report) -> String {
    let mut text = String::new();
    left_out(&mut text, report);
    for short in &report.short_of_space {
        add(&mut text, &format!("  {short}"));
    }
    for item in &report.items {
        for &warning in &item.warnings {
            told(&mut text, &item.path, words::item_warning(warning));
        }
    }
    text
}

/// What became of these items. What is in the Bin comes last, as a question about it can follow.
pub fn results(report: &Report, items: impl IntoIterator<Item = usize> + Clone) -> String {
    let mut text = String::new();
    let at = |now: Now| {
        let items = items.clone().into_iter();
        items.filter(move |&at| report.is_at(at, now))
    };
    let why = |at: usize| {
        let fate = report.items[at].fate.as_ref();
        fate.and_then(|fate| fate.text.as_deref())
    };
    let mut undone = at(Now::Other).chain(at(Now::SetAside)).peekable();
    if undone.peek().is_some() {
        heading(&mut text, words::NOT_DONE);
        for at in undone {
            told(&mut text, &report.items[at].path, why(at).unwrap_or("-"));
        }
    }
    zips(&mut text, report, items.clone().into_iter());
    for (now, title) in [
        (Now::Deleted, words::DELETED_NOW),
        (Now::InBin, words::IN_BIN_NOW),
    ] {
        let mut there = at(now).peekable();
        if there.peek().is_none() {
            continue;
        }
        heading(&mut text, title);
        for at in there {
            entry(&mut text, &report.items[at]);
            if let Some(why) = why(at) {
                note(&mut text, why);
            }
        }
    }
    text
}

/// What the Bin did not take, before the question whether to delete it for good. `left_out` are
/// the entries that no longer can be, and `lost` the groups of duplicates of which no copy stays.
pub fn last_chance(
    report: &Report,
    lasts: &[&Last],
    left_out: &[usize],
    lost: &[Vec<String>],
) -> String {
    let mut text = String::from("\n");
    if lasts.iter().any(|last| !last.items.is_empty()) {
        add(&mut text, words::ONLY_FOR_GOOD);
    }
    for &at in lasts.iter().flat_map(|last| &last.items) {
        let item = &report.items[at];
        entry(&mut text, item);
        if let Some(why) = item.fate.as_ref().and_then(|fate| fate.text.as_deref()) {
            note(&mut text, why);
        }
        warnings(&mut text, item);
    }
    shared(
        &mut text,
        report,
        lasts.iter().flat_map(|last| &last.shared),
    );
    let path = |at: usize| report.items[at].path.as_str();
    let inside = lasts.iter().flat_map(|last| last.inside());
    included(&mut text, inside.map(|(at, item)| (path(at), path(item))));
    if !lost.is_empty() {
        heading(&mut text, words::NO_COPY_STAYS);
        for path in lost.iter().flatten() {
            add(&mut text, &format!("  {path}"));
        }
    }
    if !left_out.is_empty() {
        heading(&mut text, words::LEFT_ALONE);
        for &at in left_out {
            let item = &report.items[at];
            let why = item.fate.as_ref().and_then(|fate| fate.text.as_deref());
            told(&mut text, &item.path, why.unwrap_or("-"));
        }
    }
    text
}

/// Where the space of it all is now. What is in the Bin is never taken for free.
pub fn sums(report: &Report) -> String {
    let bytes = size(report.in_bin());
    let in_bin = if report.in_bin_at_most {
        words::still_in_bin_at_most(&bytes)
    } else if report.has(Now::InBin) || report.in_bin() > 0 {
        words::still_in_bin(&bytes)
    } else {
        words::NONE_IN_BIN.to_owned()
    };
    let freed = match report.freed {
        0 => words::NONE_FREED.to_owned(),
        bytes => words::freed(&size(bytes), report.freed_at_most),
    };
    format!("\n{in_bin}\n{freed}\n")
}
