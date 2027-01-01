//! Keeps the fingerprints of the duplicate search between runs, so that unchanged files are not
//! read again.
//!
//! A saved file is a help and never a proof: the search checks the stamp of each file, and an
//! operation compares the contents again. So whatever is wrong with a file, it counts as
//! nothing saved. It holds no name and no path, and it is kept as private as the saved scans.
//!
//! Numbers are little-endian:
//! - `UNHF`, the version (u32), the volume (u64), the number of entries (u64);
//! - for each entry the file id, size, modification and change times (8 bytes each), a byte that
//!   says whether there is a full hash, the hash of the edges (16) and the full one, if any (32);
//! - the CRC32 of everything above (u32).

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use gigasift_dupes::{Fingerprint, Stamp};

use crate::store::{open_private, replace_private};

const MAGIC: [u8; 4] = *b"UNHF";
const VERSION: u32 = 1;
/// The most a file may take, when written and when read.
const LIMIT: usize = 64 << 20;
const HEADER: usize = 24;
const CHECKSUM: usize = 4;
const WITHOUT_FULL: usize = 49;
const WITH_FULL: usize = WITHOUT_FULL + 32;

/// Where saved fingerprints are, one file for each volume.
#[derive(Clone)]
pub struct Fingerprints {
    pub dir: PathBuf,
}

impl Fingerprints {
    /// `%LOCALAPPDATA%\Gigasift\fingerprints`; `None` if Windows does not say where that is.
    pub fn for_user() -> Option<Self> {
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        local.is_absolute().then(|| Self {
            dir: local.join("Gigasift").join("fingerprints"),
        })
    }

    /// What was saved for a volume. Empty if there is nothing, if the file cannot be used
    /// (cut, damaged, of another version or volume, or above 64 MiB), and for volume 0, which
    /// is that of the volumes without a serial number: they cannot be told apart.
    pub fn load(&self, volume_id: u64) -> Vec<Fingerprint> {
        if volume_id == 0 {
            return Vec::new();
        }
        read(&self.dir, volume_id)
            .ok()
            .and_then(|bytes| decode(&bytes, volume_id))
            .unwrap_or_default()
    }

    /// Replaces what was saved for a volume, in one step: if this fails the old file is intact,
    /// and of two programs saving at once the last one wins. Nothing is saved for volume 0.
    ///
    /// A file takes 64 MiB at most. What does not fit is left out, and will be read again:
    /// entries with a full hash are kept before the others, as they cost the most to make.
    pub fn save(&self, volume_id: u64, prints: &[Fingerprint]) -> io::Result<()> {
        if volume_id == 0 {
            return Ok(());
        }
        let bytes = encode(volume_id, prints);
        replace_private(&self.dir, &file_name(volume_id), |file| {
            file.write_all(&bytes)
        })
    }
}

fn file_name(volume_id: u64) -> String {
    format!("{volume_id:016x}.unhf")
}

/// The bytes of the saved file, never more than one past the limit.
fn read(dir: &Path, volume_id: u64) -> io::Result<Vec<u8>> {
    let file = open_private(dir, &file_name(volume_id))?;
    let length = file.metadata()?.len();
    if length > LIMIT as u64 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::with_capacity(length as usize);
    // The file can grow while it is read.
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn encode(volume_id: u64, prints: &[Fingerprint]) -> Vec<u8> {
    let room = LIMIT - HEADER - CHECKSUM;
    let with_full = prints.iter().filter(|print| print.full.is_some()).count();
    let mut full_left = with_full.min(room / WITH_FULL);
    let mut plain_left =
        (prints.len() - with_full).min((room - full_left * WITH_FULL) / WITHOUT_FULL);
    let count = full_left + plain_left;

    let size = HEADER + full_left * WITH_FULL + plain_left * WITHOUT_FULL + CHECKSUM;
    let mut bytes = Vec::with_capacity(size);
    bytes.extend_from_slice(&MAGIC);
    bytes.extend_from_slice(&VERSION.to_le_bytes());
    bytes.extend_from_slice(&volume_id.to_le_bytes());
    bytes.extend_from_slice(&(count as u64).to_le_bytes());
    for print in prints {
        let left = match print.full {
            Some(_) => &mut full_left,
            None => &mut plain_left,
        };
        if *left == 0 {
            continue;
        }
        *left -= 1;
        bytes.extend_from_slice(&print.file_id.to_le_bytes());
        bytes.extend_from_slice(&print.stamp.size.to_le_bytes());
        bytes.extend_from_slice(&print.stamp.modified.to_le_bytes());
        bytes.extend_from_slice(&print.stamp.changed.to_le_bytes());
        bytes.push(u8::from(print.full.is_some()));
        bytes.extend_from_slice(&print.edges);
        if let Some(full) = &print.full {
            bytes.extend_from_slice(full);
        }
    }
    let checksum = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&checksum.to_le_bytes());
    bytes
}

/// `None` for anything but a whole file of this version for this volume.
fn decode(bytes: &[u8], volume_id: u64) -> Option<Vec<Fingerprint>> {
    if bytes.len() > LIMIT {
        return None;
    }
    let (mut body, checksum) = bytes.split_last_chunk::<CHECKSUM>()?;
    if crc32fast::hash(body) != u32::from_le_bytes(*checksum)
        || take::<4>(&mut body)? != MAGIC
        || u32::from_le_bytes(take(&mut body)?) != VERSION
        || u64::from_le_bytes(take(&mut body)?) != volume_id
    {
        return None;
    }
    let count = usize::try_from(u64::from_le_bytes(take(&mut body)?)).ok()?;
    // The number is not trusted with memory before it is known to fit what follows.
    if count > body.len() / WITHOUT_FULL {
        return None;
    }
    let mut prints = Vec::with_capacity(count);
    for _ in 0..count {
        let file_id = u64::from_le_bytes(take(&mut body)?);
        let stamp = Stamp {
            size: u64::from_le_bytes(take(&mut body)?),
            modified: i64::from_le_bytes(take(&mut body)?),
            changed: i64::from_le_bytes(take(&mut body)?),
        };
        let [has_full] = take(&mut body)?;
        let edges = take(&mut body)?;
        let full = match has_full {
            0 => None,
            1 => Some(take(&mut body)?),
            _ => return None,
        };
        prints.push(Fingerprint {
            file_id,
            stamp,
            edges,
            full,
        });
    }
    body.is_empty().then_some(prints)
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    let (taken, rest) = bytes.split_first_chunk::<N>()?;
    *bytes = rest;
    Some(*taken)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_write_that_stops_halfway_keeps_the_old_file() {
        let folder = tempfile::tempdir().unwrap();
        let saved = Fingerprints {
            dir: folder.path().join("Gigasift").join("fingerprints"),
        };
        let old = [Fingerprint {
            file_id: 1,
            stamp: Stamp {
                size: 2,
                modified: 3,
                changed: 4,
            },
            edges: [5; 16],
            full: None,
        }];
        saved.save(9, &old).unwrap();

        let result = replace_private(&saved.dir, &file_name(9), |file| {
            file.write_all(b"UNHF, and then")?;
            Err(io::Error::from(io::ErrorKind::StorageFull))
        });

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(saved.load(9), old);
        assert_eq!(fs::read_dir(&saved.dir).unwrap().count(), 1);
    }
}
