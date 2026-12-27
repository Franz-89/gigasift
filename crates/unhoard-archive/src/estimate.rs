//! Predicts the size of the archive by compressing samples of the files.
//!
//! All the bytes are split into equal intervals and a position in each picks a
//! chunk, so each file is read in proportion to its size. Positions vary from one
//! interval to the next, not to follow a pattern of the files, but not between runs.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use flate2::Compression;
use flate2::write::DeflateEncoder;
use unhoard_core::scan::Progress;

use crate::error::{Error, ErrorKind, entry_failure};
use crate::files::open_surveyed;
use crate::survey::{Entry, Survey};

/// How much of a folder is read.
#[derive(Clone, Copy)]
struct Limits {
    /// Also the most files opened, as each sample is in one file.
    samples: u64,
    chunk: u64,
}

const LIMITS: Limits = Limits {
    samples: 256,
    chunk: 128 * 1024,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Estimate {
    /// Expected size of the archive.
    pub archive_bytes: u64,
    /// Total size of the files.
    pub original_bytes: u64,
    /// Bytes read to reach the estimate.
    pub sampled_bytes: u64,
}

impl Estimate {
    /// Bytes the archive is smaller than the files; zero if it is not.
    pub fn saving(&self) -> u64 {
        self.original_bytes.saturating_sub(self.archive_bytes)
    }
}

/// A part of a file to compress, standing for `weight` sample positions.
struct Sample<'a> {
    entry: &'a Entry,
    offset: u64,
    length: u64,
    weight: u64,
}

pub fn estimate(survey: &Survey, progress: &Progress) -> Result<Estimate, Error> {
    estimate_within(survey, progress, LIMITS)
}

fn estimate_within(
    survey: &Survey,
    progress: &Progress,
    limits: Limits,
) -> Result<Estimate, Error> {
    check_cancelled(progress)?;
    // A folder within the limits is read whole.
    let whole = survey.bytes() <= limits.samples * limits.chunk && survey.files() <= limits.samples;
    let samples = if whole {
        whole_files(survey)
    } else {
        spread_samples(survey, limits)
    };
    let sampled_bytes = samples.iter().map(|sample| sample.length).sum();
    progress.set_bytes_total(sampled_bytes);

    let mut compressed_total = 0_u64;
    let mut ratios = 0.0;
    let mut positions = 0;
    for sample in &samples {
        let path = survey.path(sample.entry);
        // Deflate stores what it cannot compress.
        let compressed = compressed_size(&path, sample, limits.chunk, progress)?.min(sample.length);
        compressed_total += compressed;
        ratios += compressed as f64 / sample.length.max(1) as f64 * sample.weight as f64;
        positions += sample.weight;
    }
    let data = if whole {
        compressed_total
    } else {
        // Each position stands for the same number of bytes, however long its chunk.
        (survey.bytes() as f64 * ratios / positions.max(1) as f64) as u64
    };
    check_cancelled(progress)?;
    Ok(Estimate {
        archive_bytes: data.saturating_add(overhead(survey, data)),
        original_bytes: survey.bytes(),
        sampled_bytes,
    })
}

fn files(survey: &Survey) -> impl Iterator<Item = &Entry> {
    survey.entries().iter().filter(|entry| !entry.is_dir())
}

fn whole_files(survey: &Survey) -> Vec<Sample<'_>> {
    files(survey)
        .map(|entry| Sample {
            entry,
            offset: 0,
            length: entry.size(),
            weight: 1,
        })
        .collect()
}

fn spread_samples(survey: &Survey, limits: Limits) -> Vec<Sample<'_>> {
    let mut position = positions(survey.bytes(), limits.samples).peekable();
    let mut samples: Vec<Sample> = Vec::new();
    let mut start = 0_u64;
    for entry in files(survey) {
        let end = start.saturating_add(entry.size());
        while let Some(at) = position.next_if(|&at| at < end) {
            let length = entry.size().min(limits.chunk);
            let offset = (at - start)
                .saturating_sub(limits.chunk / 2)
                .min(entry.size() - length);
            match samples.last_mut() {
                Some(last) if std::ptr::eq(last.entry, entry) && last.offset == offset => {
                    last.weight += 1;
                }
                _ => samples.push(Sample {
                    entry,
                    offset,
                    length,
                    weight: 1,
                }),
            }
        }
        start = end;
    }
    samples
}

/// One position in each of `count` equal intervals of `total` bytes, ascending.
fn positions(total: u64, count: u64) -> impl Iterator<Item = u64> {
    let bound = move |i: u64| (u128::from(total) * u128::from(i) / u128::from(count)) as u64;
    (0..count).map(move |i| {
        let start = bound(i);
        start + splitmix64(i) % (bound(i + 1) - start).max(1)
    })
}

/// The `index`th number of a splitmix64 sequence with a zero seed.
fn splitmix64(index: u64) -> u64 {
    let mut value = index.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

/// Counts what is written to it.
#[derive(Default)]
struct Counter(u64);

impl Write for Counter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0 += buffer.len() as u64;
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn compressed_size(
    path: &Path,
    sample: &Sample,
    chunk_size: u64,
    progress: &Progress,
) -> Result<u64, Error> {
    check_cancelled(progress)?;
    let failure = |e: io::Error| match e.kind() {
        // Shorter than when it was opened.
        io::ErrorKind::UnexpectedEof => ErrorKind::Changed(path.to_owned()).into(),
        _ => entry_failure(path, e),
    };
    let mut file: File = open_surveyed(path, sample.entry)?;
    file.seek(SeekFrom::Start(sample.offset)).map_err(failure)?;
    // The level `zip` uses when none is asked for.
    let mut encoder = DeflateEncoder::new(Counter::default(), Compression::default());
    let mut buffer = vec![0; sample.length.min(chunk_size) as usize];
    let mut left = sample.length;
    while left > 0 {
        check_cancelled(progress)?;
        let count = left.min(chunk_size) as usize;
        let chunk = &mut buffer[..count];
        file.read_exact(chunk).map_err(failure)?;
        encoder.write_all(chunk).map_err(failure)?;
        progress.add_bytes(count as u64);
        left -= count as u64;
    }
    Ok(encoder.finish().map_err(failure)?.0)
}

/// Everything in the archive but the compressed data.
fn overhead(survey: &Survey, data: u64) -> u64 {
    const LOCAL_HEADER: u64 = 30;
    const CENTRAL_HEADER: u64 = 46;
    /// The extra field with the UTC time, in both headers.
    const TIMES: u64 = 2 * 9;
    /// Longer sizes, in both headers. A file is seekable: no data descriptors.
    const ZIP64_ENTRY: u64 = 20 + 20;
    const END: u64 = 22;
    const ZIP64_END: u64 = 56 + 20;

    let entries: u64 = survey
        .entries()
        .iter()
        .map(|entry| {
            let name = entry.archive_name().len() as u64;
            let zip64 = if entry.size() >= u64::from(u32::MAX) {
                ZIP64_ENTRY
            } else {
                0
            };
            LOCAL_HEADER + CENTRAL_HEADER + TIMES + 2 * name + zip64
        })
        .fold(0, u64::saturating_add);
    let zip64 = survey.entries().len() >= usize::from(u16::MAX)
        || data.saturating_add(entries) >= u64::from(u32::MAX);
    entries.saturating_add(END + if zip64 { ZIP64_END } else { 0 })
}

fn check_cancelled(progress: &Progress) -> Result<(), Error> {
    if progress.is_cancelled() {
        Err(ErrorKind::Cancelled.into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
