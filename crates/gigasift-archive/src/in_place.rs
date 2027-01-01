//! Predicts what files take on the disk once they are compressed where they are, from samples.

use std::io::{self, Write};

use flate2::Compression;
use flate2::write::DeflateEncoder;
use gigasift_core::scan::Progress;

/// What is compressed on its own there, and so what each sample is.
const BLOCK: u64 = 8192;
const SAMPLES: u64 = 400;
/// The unit in which a disk gives its space.
const UNIT: u64 = 4096;

/// Fills a buffer from a place of the file with this index, and says how much of it.
pub type ReadAt<'a> = dyn FnMut(usize, u64, &mut [u8]) -> io::Result<usize> + 'a;

/// What files of these sizes would take. What `read` cannot read counts as what does not get smaller. `None` if cancelled.
///
/// The compression of a zip stands for that of the system, which makes files about a tenth larger.
/// That tenth is added: the saving should not be promised too high.
pub fn estimate_in_place(sizes: &[u64], read: &mut ReadAt<'_>, progress: &Progress) -> Option<u64> {
    // Where each file ends, with all of them one after the other.
    let ends: Vec<u64> = sizes
        .iter()
        .scan(0u64, |end, &size| {
            *end = end.saturating_add(size);
            Some(*end)
        })
        .collect();
    let total = ends.last().copied().unwrap_or(0);
    if total == 0 {
        return Some(0);
    }
    let samples = SAMPLES.min(total.div_ceil(BLOCK));
    let mut buffer = [0; BLOCK as usize];
    let mut ratios = 0.0;
    for sample in 0..samples {
        if progress.is_cancelled() {
            return None;
        }
        // One in each of equal parts, not always at the same place of it: the same at each run.
        let part = (total / samples).max(1);
        let within = (sample + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) % part;
        let at = (sample * part + within).min(total - 1);
        let file = ends.partition_point(|&end| end <= at);
        let start = ends[file] - sizes[file];
        let offset = (at - start) / BLOCK * BLOCK;
        let length = (sizes[file] - offset).min(BLOCK) as usize;
        ratios += ratio(file, offset, &mut buffer[..length], read);
    }
    let share = (ratios / samples as f64 * 1.1).min(1.0);
    let rounding = sizes.len() as u64 * (UNIT / 2);
    let pressed = (total as f64 * share) as u64;
    Some(pressed.saturating_add(rounding).min(total))
}

fn ratio(file: usize, offset: u64, block: &mut [u8], read: &mut ReadAt<'_>) -> f64 {
    let Ok(length @ 1..) = read(file, offset, block) else {
        return 1.0;
    };
    let block = &block[..length];
    let mut encoder = DeflateEncoder::new(Vec::with_capacity(length), Compression::default());
    let written = encoder.write_all(block).and_then(|()| encoder.finish());
    written.map_or(1.0, |made| (made.len() as f64 / length as f64).min(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn noise(buffer: &mut [u8], mut seed: u64) {
        for byte in buffer {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            *byte = (seed >> 56) as u8;
        }
    }

    fn estimate(sizes: &[u64], solid: impl Fn(usize) -> bool) -> u64 {
        let read = &mut |file: usize, offset: u64, buffer: &mut [u8]| {
            assert!(offset + buffer.len() as u64 <= sizes[file]);
            buffer.fill(7);
            if solid(file) {
                noise(buffer, offset + 1);
            }
            Ok(buffer.len())
        };
        estimate_in_place(sizes, read, &Progress::default()).unwrap()
    }

    #[test]
    fn what_does_not_compress_saves_nothing_and_the_rest_by_its_share() {
        let sizes = [300 * MIB, 100 * MIB, 5000, 4097];
        let total: u64 = sizes.iter().sum();
        assert_eq!(estimate(&sizes, |_| true), total);
        assert!(estimate(&sizes, |_| false) < total / 50);
        let mixed = estimate(&sizes, |file| file == 0);
        assert!(
            (total * 72 / 100..total * 88 / 100).contains(&mixed),
            "{mixed}"
        );
    }

    #[test]
    fn no_files_small_files_and_huge_ones_have_an_estimate() {
        assert_eq!(estimate(&[], |_| true), 0);
        assert_eq!(estimate(&[0, 0], |_| true), 0);
        assert_eq!(estimate(&[1], |_| false), 1);
        assert!(estimate(&[u64::MAX / 2, 9], |_| false) < u64::MAX / 4);
    }

    #[test]
    fn what_cannot_be_read_saves_nothing_and_a_cancelled_estimate_says_so() {
        let fails = &mut |_, _, _: &mut [u8]| Err(io::ErrorKind::PermissionDenied.into());
        let progress = Progress::default();
        assert_eq!(estimate_in_place(&[MIB], fails, &progress), Some(MIB));
        progress.cancel();
        assert_eq!(estimate_in_place(&[MIB], fails, &progress), None);
    }
}
