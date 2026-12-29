//! What a removal shows to a person.

use std::fmt::Write;

use super::report::{Entry, Now, Report};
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
    let files = match entry.files {
        None => "link".to_owned(),
        Some(1) => "1 file".to_owned(),
        Some(files) => format!("{files} files"),
    };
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

/// Everything that will happen, before it does.
pub fn list(report: &Report) -> String {
    let mut text = String::new();
    if !report.items.is_empty() {
        heading(&mut text, words::TO_BIN);
        for item in &report.items {
            entry(&mut text, item);
            warnings(&mut text, item);
        }
    }
    for shared in &report.shared {
        heading(&mut text, &words::shared_by(&size(shared.size)));
        for &at in &shared.items {
            add(&mut text, &format!("  {}", report.items[at].path));
        }
    }
    if !report.included.is_empty() {
        heading(&mut text, words::INSIDE_ANOTHER);
        for (path, at) in &report.included {
            told(&mut text, path, &words::inside(&report.items[*at].path));
        }
    }
    if report.leaves_out() {
        heading(&mut text, words::LEFT_ALONE);
        left_out(&mut text, report);
    }
    let sum = match report.items.len() {
        0 => words::NOTHING_TO_MOVE.to_owned(),
        items => words::to_bin_in_all(items, &size(report.to_bin)),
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
    items: &[usize],
    left_out: &[usize],
    lost: &[Vec<String>],
) -> String {
    let mut text = String::from("\n");
    if !items.is_empty() {
        add(&mut text, words::ONLY_FOR_GOOD);
    }
    for &at in items {
        let item = &report.items[at];
        entry(&mut text, item);
        if let Some(why) = item.fate.as_ref().and_then(|fate| fate.text.as_deref()) {
            note(&mut text, why);
        }
        warnings(&mut text, item);
    }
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
    let in_bin = match report.has(Now::InBin) || report.in_bin() > 0 {
        true => words::still_in_bin(&size(report.in_bin())),
        false => words::NONE_IN_BIN.to_owned(),
    };
    let freed = match report.freed {
        0 => words::NONE_FREED.to_owned(),
        bytes => words::freed(&size(bytes)),
    };
    format!("\n{in_bin}\n{freed}\n")
}
