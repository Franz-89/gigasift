//! Writes the surveyed entries into the temporary file.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gigasift_core::scan::Progress;
use zip::result::ZipError;
use zip::write::FullFileOptions;
use zip::{CompressionMethod, System, ZipWriter};

use crate::create::{Hooks, Output};
use crate::dates::Stamps;
use crate::error::{Error, ErrorKind, check_cancelled, entry_failure, io_failure};
use crate::files::{check_same, open_surveyed};
use crate::platform::Platform;
use crate::survey::{Entry, Survey};

pub(crate) const BUFFER: usize = 128 * 1024;
/// Id of the extended timestamp extra field.
const TIMESTAMP_FIELD: u16 = 0x5455;
/// Sizes from here on get 64-bit fields, as compressing can also enlarge.
pub(crate) const LARGE: u64 = 0xF000_0000;

/// What was written for one entry, to hold the archive to.
pub(crate) struct Record {
    pub(crate) crc: u32,
    pub(crate) stamps: Stamps,
    /// Whether the entry has the 64-bit fields.
    pub(crate) large: bool,
    /// Of the file that was read.
    pub(crate) id: Option<u64>,
}

pub(crate) struct Job<'a> {
    pub(crate) survey: &'a Survey,
    pub(crate) platform: &'a dyn Platform,
    pub(crate) progress: &'a Progress,
    pub(crate) hooks: &'a dyn Hooks,
    /// Bytes to leave free on the volume.
    pub(crate) keep_free: u64,
    /// Named in write errors.
    pub(crate) archive: &'a Path,
}

#[derive(Default)]
struct State {
    abandoned: Cell<bool>,
    /// Why the sink refused to go on, if the system did not say.
    refusal: Cell<Option<Error>>,
}

/// The output of the zip writer. Once a write has failed, or the archive is given
/// up, it only pretends to work: the zip writer still writes when dropped, and
/// would report that failure on the standard error stream.
struct Sink<'a> {
    output: Box<dyn Output>,
    state: Rc<State>,
    space: Space<'a>,
    position: u64,
    length: u64,
}

/// Keeps the volume from filling up while the archive grows.
struct Space<'a> {
    platform: &'a dyn Platform,
    folder: &'a Path,
    keep_free: u64,
    interval: u64,
    /// Bytes written since the free space was last looked at.
    unchecked: u64,
}

impl Space<'_> {
    fn check(&mut self) -> Result<(), Error> {
        if self.unchecked < self.interval {
            return Ok(());
        }
        self.unchecked = 0;
        let free = self
            .platform
            .free_space(self.folder)
            .map_err(|e| io_failure(self.folder, e))?;
        if free < self.keep_free {
            let needed = self.keep_free;
            return Err(ErrorKind::NoSpace { needed, free }.into());
        }
        Ok(())
    }
}

impl Sink<'_> {
    fn run<T>(
        &mut self,
        operation: impl FnOnce(&mut dyn Output) -> io::Result<T>,
    ) -> io::Result<T> {
        let result = operation(self.output.as_mut());
        if matches!(&result, Err(e) if e.kind() != io::ErrorKind::Interrupted) {
            self.abandon();
        }
        result
    }

    fn abandon(&mut self) {
        self.state.abandoned.set(true);
        // A failure while patching a header leaves the position behind the data,
        // where the zip writer, closing the entry on drop, does not expect it.
        self.position = self.length;
    }
}

impl Write for Sink<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let count = if self.state.abandoned.get() {
            buffer.len()
        } else {
            // Every byte goes through here: data, headers and directory.
            if let Err(refusal) = self.space.check() {
                self.state.refusal.set(Some(refusal));
                self.abandon();
                return Err(io::Error::other("not enough space"));
            }
            self.run(|output| output.write(buffer))?
        };
        self.space.unchecked += count as u64;
        self.position += count as u64;
        self.length = self.length.max(self.position);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.state.abandoned.get() {
            return Ok(());
        }
        self.run(|output| output.flush())
    }
}

impl Seek for Sink<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.position = if self.state.abandoned.get() {
            match to {
                SeekFrom::Start(position) => position,
                SeekFrom::End(delta) => self.length.saturating_add_signed(delta),
                SeekFrom::Current(delta) => self.position.saturating_add_signed(delta),
            }
        } else {
            self.run(|output| output.seek(to))?
        };
        Ok(self.position)
    }
}

/// Gives the sink up however the writing ends.
struct Abandon(Rc<State>);

impl Drop for Abandon {
    fn drop(&mut self) {
        self.0.abandoned.set(true);
    }
}

impl Job<'_> {
    /// Writes the whole archive and closes it. The result matches `entries`.
    pub(crate) fn write(&self, file: File) -> Result<Vec<Record>, Error> {
        let state = Rc::new(State::default());
        let mut zip = ZipWriter::new(Sink {
            output: self.hooks.output(file),
            state: Rc::clone(&state),
            space: Space {
                platform: self.platform,
                folder: self.archive.parent().unwrap_or(self.archive),
                keep_free: self.keep_free,
                interval: self.hooks.space_interval(),
                unchecked: 0,
            },
            position: 0,
            length: 0,
        });
        // Declared after the writer, so that it is dropped first.
        let _abandon = Abandon(Rc::clone(&state));

        let mut buffer = vec![0; BUFFER];
        let mut records = Vec::with_capacity(self.survey.entries().len());
        for entry in self.survey.entries() {
            check_cancelled(self.progress)?;
            let stamps = Stamps::new(entry.modified(), self.platform);
            let large = !entry.is_dir() && entry.size() >= self.hooks.large_from();
            let options = self.options(stamps, large)?;
            let (crc, id) = if entry.is_dir() {
                zip.add_directory(entry.archive_name(), options)
                    .map_err(|e| self.zip_failure(&state, e))?;
                (0, None)
            } else {
                let path = self.survey.path(entry);
                let file = open_surveyed(&path, entry)?;
                zip.start_file(entry.archive_name(), options)
                    .map_err(|e| self.zip_failure(&state, e))?;
                let id = self.platform.lasting_id(&file);
                let source = Source { path, file, entry };
                (self.copy(source, &mut zip, &mut buffer, &state)?, id)
            };
            records.push(Record {
                crc,
                stamps,
                large,
                id,
            });
        }

        let mut sink = zip.finish().map_err(|e| self.zip_failure(&state, e))?;
        let failure = |e| self.write_failure(&state, e);
        sink.flush().map_err(failure)?;
        sink.output.sync().map_err(failure)?;
        Ok(records)
    }

    fn options(
        &self,
        stamps: Stamps,
        large: bool,
    ) -> Result<FullFileOptions<'static, 'static>, Error> {
        let mut options = FullFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .system(System::Unix)
            .last_modified_time(stamps.local)
            .large_file(large);
        if let Some(unix) = stamps.unix {
            // A flag byte saying that only the modification time follows.
            let mut field = vec![1];
            field.extend(unix.to_le_bytes());
            options
                .add_extra_field(TIMESTAMP_FIELD, field.into_boxed_slice(), false)
                .map_err(|e| io_failure(self.archive, io::Error::other(e)))?;
        }
        Ok(options)
    }

    /// Compresses one file and returns the CRC-32 of what was read.
    fn copy(
        &self,
        mut source: Source,
        zip: &mut ZipWriter<Sink<'_>>,
        buffer: &mut [u8],
        state: &State,
    ) -> Result<u32, Error> {
        let size = source.entry.size();
        let changed = || Error::from(ErrorKind::Changed(source.path.clone()));
        let mut hasher = crc32fast::Hasher::new();
        let mut count = 0_u64;
        loop {
            check_cancelled(self.progress)?;
            let read = match source.file.read(buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(entry_failure(&source.path, e)),
            };
            count += read as u64;
            if count > size {
                return Err(changed());
            }
            let chunk = &buffer[..read];
            hasher.update(chunk);
            zip.write_all(chunk)
                .map_err(|e| self.write_failure(state, e))?;
            self.progress.add_bytes(read as u64);
        }
        if count != size {
            return Err(changed());
        }
        check_same(&source.file, &source.path, source.entry)?;
        Ok(hasher.finalize())
    }

    fn zip_failure(&self, state: &State, error: ZipError) -> Error {
        let source = match error {
            ZipError::Io(source) => source,
            other => io::Error::other(other),
        };
        self.write_failure(state, source)
    }

    /// The reason the sink gave, or what the system said.
    fn write_failure(&self, state: &State, source: io::Error) -> Error {
        state
            .refusal
            .take()
            .unwrap_or_else(|| io_failure(self.archive, source))
    }
}

/// A file being compressed.
struct Source<'a> {
    path: PathBuf,
    file: File,
    entry: &'a Entry,
}
