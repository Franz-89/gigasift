//! The log of operations: a text file the user can consult later, which also
//! shows what was in progress if the program or the computer stopped.
//!
//! One line is written before an item is touched and one once its fate is known:
//!
//! ```text
//! 1  I  number  time  action  size  path     checksum
//! 1  E  number  time  outcome  detail        checksum
//! ```
//!
//! Fields are separated by tabs. `1` is the version of the format, the time is
//! in Unix seconds and the checksum is the CRC32 of what is before its tab. A
//! path is its names joined with `/`, the root first. Bytes that are not plain
//! readable text are written as `%XX`.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::plan::Action;
use crate::platform::{Failure, NoBin};
use crate::run::{Ending, Intent, Ledger, Skip, Ticket};

#[cfg(test)]
mod tests;

/// Longer lines are neither written nor read: no real path comes near it.
const MAX_LINE: usize = 4 << 20;
/// A longer text from the system or the caller is cut.
const MAX_DETAIL: usize = 4096;
/// A line with a higher number is damaged: numbering never overflows.
const MAX_NUMBER: u64 = 1 << 62;
/// The longest a line about what can be found in the Bin waits to reach the
/// physical disk, while more lines are written.
const PAUSE: Duration = Duration::from_millis(250);
/// The least a log grows before a shortening that failed is tried again.
const RETRY: u64 = 4096;

/// The log of operations, open for writing: the [`Ledger`] to give to
/// [`run`](crate::run).
///
/// The intent of an item is in the file before [`intend`](Ledger::intend)
/// returns. It is also forced to the physical disk before that for a deletion
/// for good; the other lines at the first one and then at most once every
/// 250 ms, as what goes to the Bin can be found there. Dropping the journal
/// forces what is left, but cannot report an error in doing so.
///
/// When the log would grow past its limit, only the newest entries are kept, up
/// to half of the limit, besides the one in progress, however big. Only the last
/// two limits of bytes are looked at, so a much larger log loses what is before
/// them.
///
/// Only one journal at a time writes to a log. It holds a lock on a file beside
/// it, `<name>.lock`, which stays there: removing it would let a second program
/// lock a new file while the first still holds the old one. The log itself is
/// not locked, so that [`read`] works meanwhile, on systems where a lock stops
/// readers too.
#[derive(Debug)]
pub struct Journal {
    path: PathBuf,
    limit: u64,
    /// `None` between the closing for a shortening and the next line.
    file: Option<File>,
    _lock: File,
    /// The number of the next entry.
    next: u64,
    /// The entries with no ending yet, and where their intent starts.
    open: HashMap<u64, u64>,
    /// Size past which the log is shortened.
    shorten_at: u64,
    /// The last line may have no end.
    torn: bool,
    synced: Option<Instant>,
    unsynced: bool,
    /// The log was just created or renamed: its folder has to reach the disk
    /// too.
    folder_unsynced: bool,
}

impl Journal {
    /// Opens the log at `path`, creating it if there is none, to keep it around
    /// `limit` bytes.
    ///
    /// Fails if it cannot be written, and with [`io::ErrorKind::WouldBlock`] if
    /// another journal has it open.
    pub fn open(path: &Path, limit: u64) -> io::Result<Self> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(beside(path, ".lock")?)?;
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                "the log is being written by someone else",
            ),
            TryLockError::Error(error) => error,
        })?;
        let file = appending(path)?;
        let mut highest = 0;
        let mut reader = File::open(path)?;
        each_line(BufReader::new(&reader), 0, |_, line| {
            if let Some(line) = line.and_then(parse) {
                highest = highest.max(line.number);
            }
            Ok(())
        })?;
        let mut torn = false;
        if reader.metadata()?.len() > 0 {
            let mut last = [0];
            reader.seek(SeekFrom::End(-1))?;
            reader.read_exact(&mut last)?;
            torn = last != *b"\n";
        }
        Ok(Self {
            path: path.to_owned(),
            limit,
            file: Some(file),
            _lock: lock,
            next: highest + 1,
            open: HashMap::new(),
            shorten_at: limit,
            torn,
            synced: None,
            unsynced: false,
            folder_unsynced: true,
        })
    }

    fn file(&mut self) -> io::Result<&mut File> {
        let file = match self.file.take() {
            Some(file) => file,
            None => appending(&self.path)?,
        };
        Ok(self.file.insert(file))
    }

    /// Writes a line of the entry `number`, and says where it starts.
    fn write(&mut self, number: u64, line: &[u8], urgent: bool) -> io::Result<u64> {
        let mut len = self.file()?.metadata()?.len();
        if len.saturating_add(line.len() as u64) > self.shorten_at {
            // A log that cannot be shortened still takes the line. Trying again
            // only after it has grown keeps each line quick.
            self.shorten_at = match self.shorten(number) {
                Ok(new) => self.limit.max(new.saturating_add(self.limit / 2)),
                Err(_) => len.saturating_add((self.limit / 2).max(RETRY)),
            };
            len = self.file()?.metadata()?.len();
        }
        let start = len + u64::from(self.torn);
        let mut torn = self.torn;
        let written = put(self.file()?, &mut torn, line);
        self.torn = torn;
        written?;
        self.unsynced = true;
        if due(self.synced, Instant::now(), urgent) {
            self.sync()?;
        }
        Ok(start)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.file()?.sync_data()?;
        if self.folder_unsynced {
            sync_folder(&self.path)?;
            self.folder_unsynced = false;
        }
        self.synced = Some(Instant::now());
        self.unsynced = false;
        Ok(())
    }

    /// Rewrites the log with its newest entries only, and says how long it is.
    /// Those with no ending yet and `number` stay whatever their size.
    fn shorten(&mut self, number: u64) -> io::Result<u64> {
        let len = self.file()?.metadata()?.len();
        let oldest_open = self.open.values().copied().min().unwrap_or(len);
        let start = len
            .saturating_sub(self.limit.saturating_mul(2))
            .min(oldest_open);
        let in_progress: HashSet<u64> = self.open.keys().copied().chain([number]).collect();
        let kept = newest(&self.path, start, &in_progress, self.limit / 2)?;

        let new = beside(&self.path, ".new")?;
        let mut out = BufWriter::new(File::create(&new)?);
        let mut open = HashMap::new();
        let mut new_len = 0;
        let starts: HashMap<u64, u64> = self.open.iter().map(|(&n, &at)| (at, n)).collect();
        each_line(reader_at(&self.path, start)?, start, |at, line| {
            let Some(line) = line.filter(|_| kept.contains(&at)) else {
                return Ok(());
            };
            if let Some(&number) = starts.get(&at) {
                open.insert(number, new_len);
            }
            out.write_all(line)?;
            out.write_all(b"\n")?;
            new_len += line.len() as u64 + 1;
            Ok(())
        })?;
        out.into_inner()?.sync_all()?;

        // Some systems do not rename over a file that is open.
        self.file = None;
        fs::rename(&new, &self.path)?;
        self.open = open;
        self.torn = false;
        self.unsynced = false;
        self.folder_unsynced = true;
        Ok(new_len)
    }
}

impl Ledger for Journal {
    fn intend(&mut self, intent: &Intent<'_>) -> io::Result<Ticket> {
        // Taken even if the line fails: a part of it may be in the file.
        let number = self.next;
        self.next += 1;
        let action = match intent.action {
            Action::Recycle => "recycle".to_owned(),
            Action::Zip { archive } => format!("zip:{archive}"),
            Action::DeleteForGood => "delete".to_owned(),
            Action::DeleteFromBin => "delete-from-bin".to_owned(),
        };
        let mut path = String::new();
        for (index, name) in intent.path.iter().enumerate() {
            if index > 0 {
                path.push('/');
            }
            escape(&mut path, name);
        }
        let size = intent.size.to_string();
        let line = sealed("I", number, &[&action, &size, &path]);
        if line.len() > MAX_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path too long for the log",
            ));
        }
        let urgent = matches!(intent.action, Action::DeleteForGood | Action::DeleteFromBin);
        let start = self.write(number, &line, urgent)?;
        self.open.insert(number, start);
        Ok(Ticket(number))
    }

    fn settle(&mut self, ticket: Ticket, ending: &Ending) -> io::Result<()> {
        let (outcome, detail) = words(ending);
        let mut cut = detail.len().min(MAX_DETAIL);
        while !detail.is_char_boundary(cut) {
            cut -= 1;
        }
        let mut escaped = String::new();
        escape(&mut escaped, &detail.as_bytes()[..cut]);
        let line = sealed("E", ticket.0, &[&outcome, &escaped]);
        let written = self.write(ticket.0, &line, false);
        self.open.remove(&ticket.0);
        written.map(drop)
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        if let Some(file) = self.file.as_ref().filter(|_| self.unsynced) {
            // There is no one left to tell.
            let _ = file.sync_data();
        }
    }
}

/// What a log holds.
#[derive(Clone, Debug, Default)]
pub struct History {
    /// The oldest first.
    pub operations: Vec<Logged>,
    /// Lines that could not be used: cut short, altered, of an unknown version,
    /// or an ending whose intent is not there.
    pub damaged: u64,
}

/// One entry of the log.
#[derive(Clone, Debug)]
pub struct Logged {
    /// Unix seconds.
    pub started: i64,
    pub ended: Option<i64>,
    /// The names of the path, the root first.
    pub path: Vec<Vec<u8>>,
    pub action: Action,
    /// Logical size, as in [`Intent::size`](crate::Intent::size).
    pub size: u64,
    /// `None` if it is not known how it ended: the operation was interrupted, or
    /// is still going on. The text of a refused check, and of a failure the
    /// system gave, is what was written, cut if very long.
    pub ending: Option<Ending>,
}

/// Reads the log at `path`, which may be open in a [`Journal`]. A log that does
/// not exist holds nothing.
pub fn read(path: &Path) -> io::Result<History> {
    match File::open(path) {
        Ok(file) => history(BufReader::new(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(History::default()),
        Err(error) => Err(error),
    }
}

fn history(reader: impl BufRead) -> io::Result<History> {
    let mut history = History::default();
    let mut index = HashMap::new();
    each_line(reader, 0, |_, line| {
        let line = line.and_then(parse);
        let used = line.is_some_and(|line| match line.body {
            Body::Intent { action, size, path } => {
                let new = !index.contains_key(&line.number);
                if new {
                    index.insert(line.number, history.operations.len());
                    history.operations.push(Logged {
                        started: line.time,
                        ended: None,
                        path,
                        action,
                        size,
                        ending: None,
                    });
                }
                new
            }
            Body::Ending(ending) => {
                let entry = index.get(&line.number);
                let entry = entry.map(|&at| &mut history.operations[at]);
                match entry.filter(|entry| entry.ending.is_none()) {
                    Some(entry) => {
                        entry.ended = Some(line.time);
                        entry.ending = Some(ending);
                        true
                    }
                    None => false,
                }
            }
        });
        history.damaged += u64::from(!used);
        Ok(())
    })?;
    Ok(history)
}

/// Where the lines to keep start: those of the entries in progress, and of the
/// newest others that fit in `room` bytes. Damaged lines are not among them.
fn newest(
    path: &Path,
    start: u64,
    in_progress: &HashSet<u64>,
    room: u64,
) -> io::Result<HashSet<u64>> {
    struct Found {
        number: u64,
        intent: u64,
        ending: Option<u64>,
        bytes: u64,
    }
    let mut found: Vec<Found> = Vec::new();
    let mut index = HashMap::new();
    each_line(reader_at(path, start)?, start, |at, line| {
        let Some((line, bytes)) = line.and_then(|l| Some((parse(l)?, l.len() as u64 + 1))) else {
            return Ok(());
        };
        match (line.body, index.get(&line.number)) {
            (Body::Intent { .. }, None) => {
                index.insert(line.number, found.len());
                found.push(Found {
                    number: line.number,
                    intent: at,
                    ending: None,
                    bytes,
                });
            }
            (Body::Ending(_), Some(&entry)) if found[entry].ending.is_none() => {
                found[entry].ending = Some(at);
                found[entry].bytes += bytes;
            }
            _ => {}
        }
        Ok(())
    })?;
    let mut kept = HashSet::new();
    let mut left = room;
    let mut full = false;
    for entry in found.iter().rev() {
        if !in_progress.contains(&entry.number) {
            full |= entry.bytes > left;
            if full {
                continue;
            }
            left -= entry.bytes;
        }
        kept.insert(entry.intent);
        kept.extend(entry.ending);
    }
    Ok(kept)
}

fn appending(path: &Path) -> io::Result<File> {
    OpenOptions::new().append(true).create(true).open(path)
}

/// On Unix the name of a file is safe on the disk only once its folder is.
fn sync_folder(path: &Path) -> io::Result<()> {
    if !cfg!(unix) {
        return Ok(());
    }
    let folder = path.parent().filter(|at| !at.as_os_str().is_empty());
    File::open(folder.unwrap_or(Path::new(".")))?.sync_all()
}

/// The file beside the log with `suffix` added to its name.
fn beside(path: &Path, suffix: &str) -> io::Result<PathBuf> {
    let Some(name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the log needs a file name",
        ));
    };
    let mut name = name.to_owned();
    name.push(suffix);
    Ok(path.with_file_name(name))
}

fn reader_at(path: &Path, start: u64) -> io::Result<BufReader<File>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    Ok(BufReader::new(file))
}

/// Gives each line that is not empty, without its end, with where it starts;
/// `None` for one too long, which is not kept in memory.
fn each_line(
    mut reader: impl BufRead,
    mut at: u64,
    mut visit: impl FnMut(u64, Option<&[u8]>) -> io::Result<()>,
) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let most = MAX_LINE as u64 + 1;
        let mut taken = (&mut reader).take(most).read_until(b'\n', &mut line)? as u64;
        if taken == 0 {
            return Ok(());
        }
        let ended = line.pop_if(|&mut last| last == b'\n').is_some();
        if !ended && taken == most {
            taken += reader.skip_until(b'\n')? as u64;
            visit(at, None)?;
        } else if !line.is_empty() {
            visit(at, Some(&line))?;
        }
        at += taken;
    }
}

/// Writes a line in one piece, on a new line if the last one may have no end.
fn put(out: &mut impl Write, torn: &mut bool, line: &[u8]) -> io::Result<()> {
    let written = if *torn {
        out.write_all(&[b"\n", line].concat())
    } else {
        out.write_all(line)
    };
    *torn = written.is_err();
    written
}

/// Whether a line has to be forced to the physical disk now.
fn due(last: Option<Instant>, now: Instant, urgent: bool) -> bool {
    urgent || last.is_none_or(|last| now.duration_since(last) >= PAUSE)
}

/// Unix seconds, negative before 1970.
fn seconds(time: SystemTime) -> i64 {
    let whole = |span: Duration| i64::try_from(span.as_secs()).unwrap_or(i64::MAX);
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => whole(after),
        Err(before) => -whole(before.duration()),
    }
}

/// A whole line, end included.
fn sealed(kind: &str, number: u64, fields: &[&str]) -> Vec<u8> {
    let time = seconds(SystemTime::now());
    seal(&format!(
        "1\t{kind}\t{number}\t{time}\t{}",
        fields.join("\t")
    ))
}

fn seal(body: &str) -> Vec<u8> {
    format!("{body}\t{:08x}\n", crc32fast::hash(body.as_bytes())).into_bytes()
}

struct Line {
    number: u64,
    time: i64,
    body: Body,
}

enum Body {
    Intent {
        action: Action,
        size: u64,
        path: Vec<Vec<u8>>,
    },
    Ending(Ending),
}

/// `None` for anything that is not exactly a line of this version.
fn parse(line: &[u8]) -> Option<Line> {
    let line = std::str::from_utf8(line).ok()?;
    let (body, checksum) = line.rsplit_once('\t')?;
    if checksum != format!("{:08x}", crc32fast::hash(body.as_bytes())) {
        return None;
    }
    let mut fields = body.split('\t');
    if fields.next()? != "1" {
        return None;
    }
    let kind = fields.next()?;
    let number = fields.next()?.parse().ok()?;
    let time = fields.next()?.parse().ok()?;
    let body = match kind {
        "I" => {
            let action = fields.next()?;
            let action = match action.split_once(':') {
                Some(("zip", archive)) => Action::Zip {
                    archive: archive.parse().ok()?,
                },
                None if action == "recycle" => Action::Recycle,
                None if action == "delete" => Action::DeleteForGood,
                None if action == "delete-from-bin" => Action::DeleteFromBin,
                _ => return None,
            };
            let size = fields.next()?.parse().ok()?;
            let path = fields
                .next()?
                .split('/')
                .map(unescape)
                .collect::<Option<_>>()?;
            Body::Intent { action, size, path }
        }
        "E" => {
            let outcome = fields.next()?;
            let detail = String::from_utf8(unescape(fields.next()?)?).ok()?;
            Body::Ending(ending(outcome, detail)?)
        }
        _ => return None,
    };
    let whole = fields.next().is_none() && number < MAX_NUMBER;
    whole.then_some(Line { number, time, body })
}

/// The outcome as written, and the text that comes with it.
fn words(ending: &Ending) -> (String, String) {
    let plain = |word: &str| (word.to_owned(), String::new());
    let failed = |prefix: &str, failure: &Failure| {
        let (word, detail) = match failure {
            Failure::Missing => ("missing", ""),
            Failure::InUse => ("in-use", ""),
            Failure::Denied => ("denied", ""),
            Failure::Other(text) => ("other", text.as_str()),
        };
        (format!("{prefix}{word}"), detail.to_owned())
    };
    match ending {
        Ending::InBin => plain("bin"),
        Ending::Deleted => plain("deleted"),
        Ending::Partial { left } => plain(&format!("partial:{left}")),
        Ending::SetAside(why) => plain(&format!("aside:{}", no_bin_word(*why))),
        Ending::Failed(failure) => failed("failed:", failure),
        Ending::Skipped(skip) => match skip {
            Skip::Missing => plain("skipped:missing"),
            Skip::Replaced => plain("skipped:replaced"),
            Skip::Changed => plain("skipped:changed"),
            Skip::Unexpected => plain("skipped:unexpected"),
            Skip::ContentChanged => plain("skipped:content-changed"),
            Skip::Ambiguous => plain("skipped:ambiguous"),
            Skip::Unreadable(failure) => failed("skipped:unreadable:", failure),
            Skip::NotCleared => plain("skipped:not-cleared"),
            Skip::Refused(error) => ("skipped:refused".to_owned(), error.to_string()),
            Skip::NoBin(why) => plain(&format!("skipped:no-bin:{}", no_bin_word(*why))),
            Skip::Cancelled => plain("skipped:cancelled"),
            Skip::NoReceipt => plain("skipped:no-receipt"),
        },
    }
}

fn ending(outcome: &str, detail: String) -> Option<Ending> {
    let (kind, rest) = outcome.split_once(':').unwrap_or((outcome, ""));
    let (why, more) = rest.split_once(':').unwrap_or((rest, ""));
    Some(match (kind, why, more) {
        ("bin", "", "") => Ending::InBin,
        ("deleted", "", "") => Ending::Deleted,
        ("partial", left, "") => Ending::Partial {
            left: left.parse().ok()?,
        },
        ("aside", why, "") => Ending::SetAside(no_bin(why)?),
        ("failed", why, "") => Ending::Failed(failure(why, detail)?),
        ("skipped", "unreadable", why) => Ending::Skipped(Skip::Unreadable(failure(why, detail)?)),
        ("skipped", "no-bin", why) => Ending::Skipped(Skip::NoBin(no_bin(why)?)),
        ("skipped", why, "") => Ending::Skipped(match why {
            "missing" => Skip::Missing,
            "replaced" => Skip::Replaced,
            "changed" => Skip::Changed,
            "unexpected" => Skip::Unexpected,
            "content-changed" => Skip::ContentChanged,
            "ambiguous" => Skip::Ambiguous,
            "not-cleared" => Skip::NotCleared,
            "refused" => Skip::Refused(Arc::from(Box::<dyn Error + Send + Sync>::from(detail))),
            "cancelled" => Skip::Cancelled,
            "no-receipt" => Skip::NoReceipt,
            _ => return None,
        }),
        _ => return None,
    })
}

fn failure(word: &str, detail: String) -> Option<Failure> {
    Some(match word {
        "missing" => Failure::Missing,
        "in-use" => Failure::InUse,
        "denied" => Failure::Denied,
        "other" => Failure::Other(detail),
        _ => return None,
    })
}

fn no_bin_word(why: NoBin) -> &'static str {
    match why {
        NoBin::Disabled => "disabled",
        NoBin::TooLarge => "too-large",
        NoBin::Full => "full",
        NoBin::PathTooLong => "path-too-long",
        NoBin::Unsupported => "unsupported",
        NoBin::CloudOnly => "cloud-only",
        NoBin::Unknown => "unknown",
    }
}

fn no_bin(word: &str) -> Option<NoBin> {
    let all = [
        NoBin::Disabled,
        NoBin::TooLarge,
        NoBin::Full,
        NoBin::PathTooLong,
        NoBin::Unsupported,
        NoBin::CloudOnly,
        NoBin::Unknown,
    ];
    all.into_iter().find(|&why| no_bin_word(why) == word)
}

/// Writes bytes as text on one line, with no tab and no `/`.
fn escape(out: &mut String, bytes: &[u8]) {
    fn coded(out: &mut String, bytes: &[u8]) {
        for byte in bytes {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_control() || matches!(c, '%' | '/' | '\u{2028}' | '\u{2029}') {
                coded(out, c.encode_utf8(&mut [0; 4]).as_bytes());
            } else {
                out.push(c);
            }
        }
        coded(out, chunk.invalid());
    }
}

fn unescape(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| (byte as char).to_digit(16);
    let mut bytes = text.bytes();
    let mut out = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'%' => (digit(bytes.next()?)? * 16 + digit(bytes.next()?)?) as u8,
            byte => byte,
        });
    }
    Some(out)
}
