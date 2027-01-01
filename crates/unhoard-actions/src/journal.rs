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
/// [`run`](crate::run). Open one for an operation and the deletions for good that
/// follow from it, then finish it; do not keep it for the life of the application.
///
/// The intent of an item is in the file before [`intend`](Ledger::intend)
/// returns. It is also forced to the physical disk before that for a deletion
/// for good, and for a zip, as making the archive can take minutes; the other
/// lines at the first one and then at most once every 250 ms, as what goes to
/// the Bin can be found there. End with [`finish`](Self::finish), which forces
/// what is left: dropping the journal does too, but cannot report an error.
///
/// The caller answers for the place, a folder where only the user and the
/// program write: the log is never checked to be one.
///
/// The log is the file `path` leads to when it is opened, links followed. If
/// it is deleted or replaced meanwhile, which shows when it is gone or its
/// length changed, the next line goes to the file then at that place, created
/// if there is none.
///
/// When the log would grow past its limit, only the newest entries are kept, up
/// to half of the limit, besides the one in progress, however big. Only the
/// latest intent counts as in progress: this is enough for
/// [`run`](crate::run), which deals with one item at a time. Only the last two
/// limits of bytes are looked at, so a much larger log loses what is before
/// them. Give a limit of a few hundred kilobytes at least, say 256 KiB: with
/// much less, one long path or failure text fills it, little or nothing but the
/// latest entry is kept, and the log is rewritten, and forced to the disk, at
/// nearly every line.
///
/// Only one journal at a time writes to a log. It holds a lock on a file beside
/// it, `<name>.lock`, which stays there: removing it would let a second program
/// lock a new file while the first still holds the old one. The log itself is
/// not locked, so that [`read_journal`] works meanwhile, on systems where a
/// lock stops readers too.
///
/// A shortened log is a new file, forced to the disk and renamed over the old
/// one. On Unix the folder is forced too. On Windows it is assumed that forcing
/// the new file again, with the next lines, makes its rename lasting: this is
/// still to be checked there.
#[derive(Debug)]
pub struct Journal {
    /// Canonical, or as given to [`Journal::open_exact`].
    path: PathBuf,
    limit: u64,
    /// `None` if it could not be opened again.
    file: Option<File>,
    _lock: File,
    /// How long the log was left.
    end: u64,
    /// The number of the next entry.
    next: u64,
    /// The latest entry, if it has no ending yet, and where its intent starts,
    /// unless the file is no longer that one.
    open: Option<(u64, Option<u64>)>,
    /// Size past which the log is shortened.
    shorten_at: u64,
    /// The last line may have no end.
    torn: bool,
    synced: Option<Instant>,
    unsynced: bool,
    /// The log was just created or renamed: its folder has to reach the disk
    /// too.
    folder_unsynced: bool,
    /// What forces the log and its folder to the disk: replaced by tests.
    force_file: fn(&File) -> io::Result<()>,
    force_folder: fn(&Path) -> io::Result<()>,
}

impl Journal {
    /// Opens the log at `path`, creating it if there is none, to keep it around
    /// `limit` bytes.
    ///
    /// Fails if it cannot be written, if the system cannot give its canonical
    /// path, as on some virtual drives, or if its entry numbers ran out, and with
    /// [`io::ErrorKind::WouldBlock`] if another journal has it open.
    pub fn open(path: &Path, limit: u64) -> io::Result<Self> {
        // It has to exist to have a canonical path, which keeps the lock and
        // the renaming on the file a link leads to, whatever the current folder
        // becomes. One that exists is not opened to write before the lock is taken.
        let is_missing = |found: &io::Result<PathBuf>| {
            let error = found.as_ref().err();
            error.is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
        };
        let mut found = fs::canonicalize(path);
        if is_missing(&found) {
            // Another journal may have made it by now.
            match OpenOptions::new().write(true).create_new(true).open(path) {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
                _ => {}
            }
            found = fs::canonicalize(path);
        }
        if is_missing(&found) {
            // A link to a log that is not there yet.
            appending(path)?;
            found = fs::canonicalize(path);
        }
        Self::at(found?, limit)
    }

    /// As [`open`](Self::open), but `path` is used as given, for the log, its
    /// lock, the shortened file and every later look: it is not resolved.
    ///
    /// For a caller that has resolved the folder of the log itself and holds it,
    /// so that the path cannot come to name another. A link on the way is
    /// followed each time, to wherever it then leads.
    ///
    /// Fails as `open` does, and with [`io::ErrorKind::InvalidInput`] if the path
    /// is relative.
    pub fn open_exact(path: &Path, limit: u64) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the exact path of the log has to be absolute",
            ));
        }
        Self::at(path.to_owned(), limit)
    }

    /// Opens the log at `path`, once it has the lock: a log that is open cannot be
    /// renamed over on some systems, so whoever shortens it would fail.
    fn at(path: PathBuf, limit: u64) -> io::Result<Self> {
        // Or a lock would be left beside something that is no log.
        if path.is_dir() {
            return Err(refused("a folder has the name of the log"));
        }
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(beside(&path, ".lock")?)?;
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                "the log is being written by someone else",
            ),
            TryLockError::Error(error) => error,
        })?;
        let file = appending(&path)?;
        let next = highest(&path)? + 1;
        if next >= MAX_NUMBER {
            return Err(numbers_ran_out());
        }
        let torn = unfinished(&path)?;
        let end = file.metadata()?.len();
        Ok(Self {
            path,
            limit,
            file: Some(file),
            _lock: lock,
            end,
            next,
            open: None,
            shorten_at: limit,
            torn,
            synced: None,
            unsynced: false,
            folder_unsynced: true,
            force_file: File::sync_data,
            force_folder: sync_folder,
        })
    }

    /// Ends the log: forces to the physical disk what is not there yet, and tells
    /// if that fails. The last lines may then be missing from the log after a loss
    /// of power: endings, and also items moved to the Bin. Nothing else is wrong.
    pub fn finish(mut self) -> io::Result<()> {
        let settled = self.settled();
        // Dropping it would try again, and tell nobody how that went.
        self.unsynced = false;
        self.folder_unsynced = false;
        settled
    }

    /// Forces what is left, if anything.
    fn settled(&mut self) -> io::Result<()> {
        match self.unsynced || self.folder_unsynced {
            true => self.sync(),
            false => Ok(()),
        }
    }

    fn file(&mut self) -> io::Result<&mut File> {
        let file = match self.file.take() {
            Some(file) => file,
            None => appending(&self.path)?,
        };
        Ok(self.file.insert(file))
    }

    /// Before a line: the file at the path may have been deleted, replaced or
    /// rewritten. What went to a file no longer there would be found by nobody,
    /// so the one there is opened and looked at again.
    fn follow(&mut self) -> io::Result<()> {
        let same = self.file.as_ref().is_some_and(|file| {
            // Any doubt is settled by opening again, which reports what fails.
            let there = fs::metadata(&self.path).and_then(|there| {
                let open = file.metadata()?;
                Ok(there.len() == self.end && open.len() == self.end)
            });
            there.unwrap_or(false)
        });
        if same {
            return Ok(());
        }
        // Kept only once nothing can fail: until then the next line looks again.
        self.file = None;
        let file = appending(&self.path)?;
        let end = file.metadata()?.len();
        self.next = self.next.max(highest(&self.path)? + 1);
        self.file = Some(file);
        self.end = end;
        self.open = self.open.map(|(number, _)| (number, None));
        self.torn = true;
        self.synced = None;
        self.folder_unsynced = true;
        Ok(())
    }

    /// Writes a line, and says where it starts.
    fn write(&mut self, line: &[u8], urgent: bool) -> io::Result<u64> {
        let mut len = self.file()?.metadata()?.len();
        if len.saturating_add(line.len() as u64) > self.shorten_at {
            // A log that cannot be shortened still takes the line. Trying again
            // only after it has grown keeps each line quick.
            self.shorten_at = match self.shorten() {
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
        self.end = start + line.len() as u64;
        self.unsynced = true;
        if due(self.synced, Instant::now(), urgent) {
            self.sync()?;
        }
        Ok(start)
    }

    fn sync(&mut self) -> io::Result<()> {
        let force_file = self.force_file;
        force_file(self.file()?)?;
        if self.folder_unsynced {
            (self.force_folder)(&self.path)?;
            self.folder_unsynced = false;
        }
        self.synced = Some(Instant::now());
        self.unsynced = false;
        Ok(())
    }

    /// Rewrites the log with its newest entries only, and says how long it is.
    /// The one in progress stays whatever its size.
    fn shorten(&mut self) -> io::Result<u64> {
        let len = self.file()?.metadata()?.len();
        let (in_progress, intent) = self.open.unzip();
        let intent = intent.flatten();
        let start = len
            .saturating_sub(self.limit.saturating_mul(2))
            .min(intent.unwrap_or(len));
        let kept = newest(&self.path, start, in_progress, self.limit / 2)?;

        let new = beside(&self.path, ".new")?;
        // Made anew: what has the name may be another file under one more name.
        match fs::remove_file(&new) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let file = OpenOptions::new().write(true).create_new(true).open(&new)?;
        // Before anything is in it: the log may be private.
        file.set_permissions(self.file()?.metadata()?.permissions())?;
        let mut out = BufWriter::new(file);
        let mut new_len = 0;
        each_line(reader_at(&self.path, start)?, start, |at, line| {
            let Some(line) = line.filter(|_| kept.contains(&at)) else {
                return Ok(());
            };
            out.write_all(line)?;
            out.write_all(b"\n")?;
            new_len += line.len() as u64 + 1;
            Ok(())
        })?;
        out.into_inner()?.sync_all()?;

        // Some systems do not rename over a file that is open.
        self.file = None;
        fs::rename(&new, &self.path)?;
        self.open = self.open.map(|(number, _)| (number, None));
        self.end = new_len;
        self.torn = false;
        self.unsynced = false;
        self.folder_unsynced = true;
        Ok(new_len)
    }
}

impl Ledger for Journal {
    fn intend(&mut self, intent: &Intent<'_>) -> io::Result<Ticket> {
        if intent.path.is_empty() {
            return Err(refused("the log needs a path"));
        }
        self.follow()?;
        if self.next >= MAX_NUMBER {
            return Err(numbers_ran_out());
        }
        // Taken even if the line fails: a part of it may be in the file.
        let number = self.next;
        self.next += 1;
        let action = match intent.action {
            Action::Recycle => "recycle".to_owned(),
            Action::Zip { archive } => format!("zip:{archive}"),
            Action::DeleteForGood => "delete".to_owned(),
            Action::DeleteFromBin => "delete-from-bin".to_owned(),
            Action::Uninstall => "uninstall".to_owned(),
            Action::Compress => "compress".to_owned(),
            Action::Decompress => "decompress".to_owned(),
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
            return Err(refused("path too long for the log"));
        }
        let urgent = !matches!(intent.action, Action::Recycle);
        let start = self.write(&line, urgent)?;
        self.open = Some((number, Some(start)));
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
        self.follow()?;
        let written = self.write(&line, false);
        self.open = self.open.filter(|&(number, _)| number != ticket.0);
        written.map(drop)
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        // There is no one left to tell.
        let _ = self.settled();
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
pub fn read_journal(path: &Path) -> io::Result<History> {
    match File::open(path) {
        Ok(file) => history(BufReader::new(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(History::default()),
        Err(error) => Err(error),
    }
}

/// The entries of a log, oldest first, each ending with its intent.
struct Paired<I, E> {
    entries: Vec<(u64, I, Option<E>)>,
    index: HashMap<u64, usize>,
}

impl<I, E> Paired<I, E> {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }

    /// `false` if the number is already taken.
    fn intent(&mut self, number: u64, intent: I) -> bool {
        let new = !self.index.contains_key(&number);
        if new {
            self.index.insert(number, self.entries.len());
            self.entries.push((number, intent, None));
        }
        new
    }

    /// `false` if no entry with this number is waiting for its ending.
    fn ending(&mut self, number: u64, ending: E) -> bool {
        let entry = self.index.get(&number).map(|&at| &mut self.entries[at].2);
        match entry.filter(|entry| entry.is_none()) {
            Some(entry) => {
                *entry = Some(ending);
                true
            }
            None => false,
        }
    }
}

fn history(reader: impl BufRead) -> io::Result<History> {
    let mut paired = Paired::new();
    let mut damaged = 0;
    each_line(reader, 0, |_, line| {
        let used = line.and_then(parse).is_some_and(|line| match line.body {
            Body::Intent { action, size, path } => {
                paired.intent(line.number, (line.time, action, size, path))
            }
            Body::Ending(ending) => paired.ending(line.number, (line.time, ending)),
        });
        damaged += u64::from(!used);
        Ok(())
    })?;
    let logged = |(_, intent, ending): (u64, _, Option<_>)| {
        let (started, action, size, path) = intent;
        let (ended, ending) = ending.unzip();
        Logged {
            started,
            ended,
            path,
            action,
            size,
            ending,
        }
    };
    let operations = paired.entries.into_iter().map(logged).collect();
    Ok(History {
        operations,
        damaged,
    })
}

/// Where the lines to keep start: those of the entry in progress, and of the
/// newest others that fit in `room` bytes. Damaged lines are not among them.
fn newest(
    path: &Path,
    start: u64,
    in_progress: Option<u64>,
    room: u64,
) -> io::Result<HashSet<u64>> {
    // Where each line starts and how long it is.
    let mut paired = Paired::new();
    each_line(reader_at(path, start)?, start, |at, line| {
        let Some((line, bytes)) = line.and_then(|l| Some((parse(l)?, l.len() as u64 + 1))) else {
            return Ok(());
        };
        match line.body {
            Body::Intent { .. } => paired.intent(line.number, (at, bytes)),
            Body::Ending(_) => paired.ending(line.number, (at, bytes)),
        };
        Ok(())
    })?;
    let mut kept = HashSet::new();
    let mut left = room;
    let mut full = false;
    for &(number, intent, ending) in paired.entries.iter().rev() {
        if Some(number) != in_progress {
            let bytes = intent.1 + ending.map_or(0, |ending| ending.1);
            full |= bytes > left;
            if full {
                continue;
            }
            left -= bytes;
        }
        kept.insert(intent.0);
        kept.extend(ending.map(|ending| ending.0));
    }
    Ok(kept)
}

/// The highest number of a line, zero if there is none.
fn highest(path: &Path) -> io::Result<u64> {
    let mut highest = 0;
    each_line(reader_at(path, 0)?, 0, |_, line| {
        if let Some(line) = line.and_then(parse) {
            highest = highest.max(line.number);
        }
        Ok(())
    })?;
    Ok(highest)
}

/// Whether the last line has no end.
fn unfinished(path: &Path) -> io::Result<bool> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut last = [0];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    Ok(last != *b"\n")
}

fn refused(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

fn numbers_ran_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the log has run out of entry numbers",
    )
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
        // As an editor that converts line ends leaves it.
        line.pop_if(|&mut last| last == b'\r');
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
                None if action == "uninstall" => Action::Uninstall,
                None if action == "compress" => Action::Compress,
                None if action == "decompress" => Action::Decompress,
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
        Ending::Resized { before, after } => plain(&format!("resized:{before}:{after}")),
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
        ("resized", before, after) => Ending::Resized {
            before: before.parse().ok()?,
            after: after.parse().ok()?,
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
            // Also what breaks a line, cannot be seen or changes the direction
            // of the text, which could pass one name off as another.
            let hidden = matches!(
                c,
                '\u{200B}'..='\u{200F}'
                    | '\u{2028}'..='\u{202E}'
                    | '\u{2060}'..='\u{2069}'
                    | '\u{FEFF}'
            );
            if hidden || c.is_control() || matches!(c, '%' | '/') {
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
