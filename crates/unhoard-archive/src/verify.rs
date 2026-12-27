//! Reads the closed archive back and holds every entry to what was surveyed and
//! read from the originals. Nothing the zip writer believes is trusted.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use unhoard_core::scan::Progress;
use zip::ZipArchive;
use zip::result::ZipError;

use crate::error::{Error, ErrorKind, check_cancelled, io_failure};
use crate::layout::{Expected, end_records};
use crate::survey::Survey;
use crate::write::{BUFFER, Record};

/// Checks the archive in `temporary`; errors name `archive`.
///
/// The zip reader decompresses every entry. All the rest of the file is compared
/// byte for byte with what it has to be, leaving no room for anything else.
pub(crate) fn verify(
    temporary: &Path,
    archive: &Path,
    survey: &Survey,
    records: &[Record],
    progress: &Progress,
) -> Result<(), Error> {
    let compressed = verify_data(temporary, archive, survey, records, progress)?;
    let failure = |e| io_failure(archive, e);
    let mut file = Cursor {
        file: File::open(temporary).map_err(failure)?,
        position: 0,
    };
    let expected = || {
        survey.entries().iter().zip(records).zip(&compressed).map(
            |((entry, record), &compressed)| Expected {
                entry,
                record,
                compressed,
            },
        )
    };

    let mut offsets = Vec::with_capacity(compressed.len());
    for entry in expected() {
        check_cancelled(progress)?;
        offsets.push(file.position);
        if !file.holds(&entry.local_header()).map_err(failure)? {
            return Err(corrupt(archive));
        }
        file.skip(entry.compressed).map_err(failure)?;
    }

    let start = file.position;
    let mut version = 10;
    for (entry, offset) in expected().zip(offsets) {
        check_cancelled(progress)?;
        version = version.max(entry.version());
        if !file.holds(&entry.central_header(offset)).map_err(failure)? {
            return Err(corrupt(archive));
        }
    }

    let size = file.position - start;
    let end = end_records(survey.entries().len() as u64, start, size, version);
    let ends_there = file.holds(&end).map_err(failure)?
        && file.file.metadata().map_err(failure)?.len() == file.position;
    if ends_there {
        Ok(())
    } else {
        Err(corrupt(archive))
    }
}

/// Decompresses every entry, and returns the compressed size of each.
fn verify_data(
    temporary: &Path,
    archive: &Path,
    survey: &Survey,
    records: &[Record],
    progress: &Progress,
) -> Result<Vec<u64>, Error> {
    let file = File::open(temporary).map_err(|e| io_failure(archive, e))?;
    let mut zip = ZipArchive::new(file).map_err(|e| broken(archive, e))?;
    let entries = survey.entries();
    if zip.len() != entries.len() || records.len() != entries.len() {
        return Err(corrupt(archive));
    }

    let mut buffer = vec![0; BUFFER];
    let mut compressed = Vec::with_capacity(entries.len());
    for (index, (entry, record)) in entries.iter().zip(records).enumerate() {
        check_cancelled(progress)?;
        let mut found = zip.by_index(index).map_err(|e| broken(archive, e))?;
        compressed.push(found.compressed_size());
        let mut hasher = crc32fast::Hasher::new();
        let mut count = 0_u64;
        loop {
            check_cancelled(progress)?;
            let read = match found.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(broken(archive, ZipError::Io(e))),
            };
            hasher.update(&buffer[..read]);
            count += read as u64;
            if count > entry.size() {
                return Err(corrupt(archive));
            }
            progress.add_bytes(read as u64);
        }
        if count != entry.size() || hasher.finalize() != record.crc {
            return Err(corrupt(archive));
        }
    }
    Ok(compressed)
}

/// Reads an archive front to back.
struct Cursor {
    file: File,
    position: u64,
}

impl Cursor {
    /// Whether exactly these bytes come next.
    fn holds(&mut self, expected: &[u8]) -> io::Result<bool> {
        let mut found = vec![0; expected.len()];
        self.file.seek(SeekFrom::Start(self.position))?;
        match self.file.read_exact(&mut found) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            result => result?,
        }
        self.position += expected.len() as u64;
        Ok(found == expected)
    }

    fn skip(&mut self, count: u64) -> io::Result<()> {
        self.position = self
            .position
            .checked_add(count)
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(())
    }
}

fn corrupt(archive: &Path) -> Error {
    ErrorKind::Corrupt(archive.to_owned()).into()
}

/// Whatever the reader cannot make sense of is damage, unless the system says
/// that reading itself failed.
fn broken(archive: &Path, error: ZipError) -> Error {
    match error {
        ZipError::Io(source) if source.raw_os_error().is_some() => io_failure(archive, source),
        _ => corrupt(archive),
    }
}
