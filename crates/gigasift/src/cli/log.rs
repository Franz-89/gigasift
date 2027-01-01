//! `gigasift log`.

use std::io::{self, BufWriter, Write};
use std::path::Path;

use gigasift_actions::{Ending, History, Logged, read_journal};
use gigasift_win::act::journal_path;
use serde_json::{Value, json};

use super::Failure;
use crate::show::{date, envelope, joined, printable, size};
use crate::words::{self, Context};

pub fn run(json: bool, top: usize, out: &mut impl Write) -> Result<(), Failure> {
    let Some(path) = journal_path() else {
        return Err(Failure::Log("Windows does not say where it is".to_string()));
    };
    let history = read(&path)?;
    if history.damaged > 0 {
        let lines = match history.damaged {
            1 => "line of the log is damaged".to_string(),
            _ => "lines of the log are damaged".to_string(),
        };
        // The entries are still worth showing if the warning cannot be.
        let _ = writeln!(
            io::stderr(),
            "gigasift: warning: {} {lines} and left out",
            history.damaged
        );
    }
    let mut out = BufWriter::new(out);
    if json {
        write_json(&history, top, &mut out)?;
    } else {
        write_text(&history, top, &mut out)?;
    }
    out.flush()?;
    Ok(())
}

fn read(path: &Path) -> Result<History, Failure> {
    read_journal(path).map_err(|error| Failure::Log(error.to_string()))
}

/// The entries to show, the newest first: the log has them in the order they were written.
fn newest(history: &History, top: usize) -> impl Iterator<Item = &Logged> {
    history.operations.iter().rev().take(top)
}

fn path_of(entry: &Logged) -> String {
    joined(entry.path.iter().map(Vec::as_slice))
}

/// The stable name of why an entry did not end as asked.
fn reason(ending: Option<&Ending>) -> Option<&'static str> {
    match ending? {
        Ending::SetAside(why) => Some(words::no_bin_name(*why)),
        Ending::Failed(why) => Some(words::failure_name(why)),
        Ending::Skipped(why) => Some(words::skip_name(why)),
        Ending::InBin | Ending::Deleted | Ending::Partial { .. } | Ending::Resized { .. } => None,
    }
}

/// How many items are still there at least, of one that was only partly deleted.
fn left(ending: Option<&Ending>) -> Option<u64> {
    match ending? {
        Ending::Partial { left } => Some(*left),
        _ => None,
    }
}

/// What the files took on the disk and then take, where that is what was changed.
fn resized(ending: Option<&Ending>) -> Option<(u64, u64)> {
    match ending? {
        Ending::Resized { before, after } => Some((*before, *after)),
        _ => None,
    }
}

fn write_json(history: &History, top: usize, out: &mut impl Write) -> io::Result<()> {
    let entries = newest(history, top)
        .map(|entry| {
            let ending = entry.ending.as_ref();
            json!({
                "action": words::action_name(entry.action),
                "outcome": words::ending_name(ending),
                "reason": reason(ending),
                "left": left(ending),
                "before": resized(ending).map(|(before, _)| before),
                "after": resized(ending).map(|(_, after)| after),
                "detail": words::ending(ending, Context::of(entry.action), size),
                "started": entry.started,
                "ended": entry.ended,
                "logical": entry.size,
                "path": path_of(entry),
            })
        })
        .collect();
    let value = envelope(
        "log",
        [
            ("entries", Value::Array(entries)),
            ("damaged", json!(history.damaged)),
        ],
    );
    serde_json::to_writer_pretty(&mut *out, &value)?;
    writeln!(out)
}

fn write_text(history: &History, top: usize, out: &mut impl Write) -> io::Result<()> {
    if history.operations.is_empty() {
        return writeln!(out, "Nothing in the log.");
    }
    for entry in newest(history, top) {
        writeln!(
            out,
            "{:<16}  {:>10}  {}",
            date(entry.started),
            size(entry.size),
            printable(&path_of(entry))
        )?;
        // What the system said of a failure comes from outside too.
        let context = Context::of(entry.action);
        let outcome = words::ending(entry.ending.as_ref(), context, size);
        writeln!(
            out,
            "    {}: {}",
            words::action(entry.action),
            printable(&outcome)
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use gigasift_actions::{Action, Intent, Journal, Ledger};

    use super::*;

    #[test]
    fn reading_neither_fails_nor_stops_a_log_that_is_being_written() {
        const LIMIT: u64 = 16 * 1024;
        let folder = tempfile::TempDir::new().unwrap();
        let path = folder.path().join("operations.log");
        let mut journal = Journal::open(&path, LIMIT).unwrap();
        let done = AtomicBool::new(false);
        let name = [b'n'; 200];

        let reads = thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let mut reads = 0;
                while !done.load(Ordering::Relaxed) {
                    let history = read(&path).expect("the log can be read");
                    assert!(history.operations.len() < 1000);
                    reads += 1;
                }
                reads
            });
            // Enough entries to shorten the log many times over.
            for size in 0..1000 {
                let intent = Intent {
                    path: &[b"T:\\", &name],
                    action: Action::Recycle,
                    size,
                };
                let ticket = journal.intend(&intent).expect("an intent is written");
                journal
                    .settle(ticket, &Ending::InBin)
                    .expect("an ending is written");
            }
            done.store(true, Ordering::Relaxed);
            reader.join().unwrap()
        });
        journal.finish().unwrap();

        assert!(reads > 0);
        let history = read(&path).unwrap();
        assert_eq!(history.damaged, 0);
        let last = newest(&history, 1).next().unwrap();
        assert_eq!(last.size, 999);
        assert!(matches!(last.ending, Some(Ending::InBin)), "{last:?}");
        // The reader did not keep it from being shortened in the end.
        let length = std::fs::metadata(&path).unwrap().len();
        assert!(length <= 4 * LIMIT, "{length}");
    }
}
