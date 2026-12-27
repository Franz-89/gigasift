//! Sampling with small limits, so that little data is more than gets read.

use std::fs::{self, Metadata};
use std::io::{self, Cursor, Write};
use std::path::Path;

use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::*;
use crate::platform::{Facts, Platform};
use crate::survey::survey;

const SMALL: Limits = Limits {
    samples: 256,
    chunk: 1024,
};

struct Plain;

impl Platform for Plain {
    fn facts(&self, _: &Path, _: &Metadata) -> io::Result<Facts> {
        Ok(Facts {
            names: 1,
            link: false,
            encrypted: false,
            cloud: false,
            extra_streams: false,
            changed: 0,
        })
    }

    fn free_space(&self, _: &Path) -> io::Result<u64> {
        Ok(u64::MAX)
    }

    fn utc_offset(&self, _: i64) -> i32 {
        0
    }
}

/// Bytes that do not compress, the same on every run.
fn noise(length: usize, seed: u64) -> Vec<u8> {
    (0..length as u64)
        .map(|i| (splitmix64(seed << 32 | i) >> 32) as u8)
        .collect()
}

fn folder_of(count: u64, contents: impl Fn(u64) -> Vec<u8>) -> (TempDir, Survey) {
    let temp = TempDir::new().unwrap();
    for number in 0..count {
        fs::write(temp.path().join(format!("{number:03}")), contents(number)).unwrap();
    }
    let survey = survey(temp.path(), &Plain, &Progress::default()).unwrap();
    (temp, survey)
}

fn estimated(survey: &Survey) -> Estimate {
    estimate_within(survey, &Progress::default(), SMALL).unwrap()
}

/// The size of the archive the compression library really produces.
fn zipped(survey: &Survey) -> u64 {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for entry in files(survey) {
        zip.start_file(entry.archive_name(), options).unwrap();
        zip.write_all(&fs::read(survey.path(entry)).unwrap())
            .unwrap();
    }
    zip.finish().unwrap().into_inner().len() as u64
}

/// Compares within 15%, as samples of uneven data scatter more.
fn assert_near(survey: &Survey) {
    let (found, real) = (estimated(survey), zipped(survey));
    let difference = found.archive_bytes.abs_diff(real);
    assert!(difference * 100 <= real * 15, "{found:?}, real {real}");
}

#[test]
fn a_pattern_across_equal_files_does_not_mislead() {
    let (_temp, survey) = folder_of(512, |number| {
        if number % 2 == 0 {
            noise(4_096, number)
        } else {
            vec![0; 4_096]
        }
    });
    assert_near(&survey);
}

#[test]
fn a_pattern_inside_equal_files_does_not_mislead() {
    let (_temp, survey) = folder_of(256, |number| {
        let mut contents = noise(16_384, number);
        contents[4_096..12_288].fill(0);
        contents
    });
    assert_near(&survey);
}

#[test]
fn reading_is_bounded_and_reaches_all_of_a_big_file() {
    // Zeros first and noise last: looking only at the start would promise too much.
    let (_temp, survey) = folder_of(1, |_| {
        let mut contents = vec![0; 3 << 20];
        contents.extend(noise(1 << 20, 3));
        contents
    });

    let found = estimated(&survey);

    assert_eq!(found.sampled_bytes, 256 * 1024);
    assert!(
        found.saving() > 11 << 18 && found.saving() < 25 << 17,
        "{found:?}"
    );
    assert_eq!(found, estimated(&survey));
}
