//! What is kept about a scan so that it can be saved and loaded again.
//!
//! Format, every integer little-endian on every platform:
//! - `UNHD`, version (u32);
//! - volume id (u64), time taken (i64), cursor length (u32), cursor;
//! - node count (u32), index of the orphans node or `u32::MAX` (u32), adopted
//!   count (u32), skipped count (u64);
//! - per node, parents first: file id, own logical size, own allocated size
//!   (u64 each), own modification time (i64), parent index (u32), name length
//!   (u32), flags (u16);
//! - index of every node but the orphans one, sorted by file id then index (u32);
//! - per adopted node: index (u32), parent id it named (u64);
//! - names, in node order;
//! - CRC32 of everything above (u32).
//!
//! The file sits where any program of the user can write it, while its reader
//! may run elevated: the checksum only catches damage, and nothing is taken on
//! trust.

use std::error::Error;
use std::fmt;
use std::io::{self, Read, Write};

use crc32fast::Hasher;

use crate::record::Flags;
use crate::tree::stored::{NO_NODE, Rebuilder, StoredNode};
use crate::tree::{Own, Tree};

const MAGIC: [u8; 4] = *b"UNHD";
const VERSION: u32 = 1;
const MAX_CURSOR: usize = 4096;
const NODE_SIZE: usize = 42;
/// Bytes read or written at a time.
const BLOCK: usize = 1 << 20;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SnapshotMeta {
    pub volume_id: u64,
    /// Unix seconds.
    pub taken_at: i64,
    /// Where a later refresh resumes from. Only the platform that wrote it reads it.
    pub cursor: Vec<u8>,
}

#[derive(Debug)]
pub enum SnapshotError {
    Io(io::Error),
    NotASnapshot,
    UnsupportedVersion(u32),
    Corrupt,
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "cannot access the saved scan: {error}"),
            Self::NotASnapshot => f.write_str("not a saved scan"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported saved scan version {version}")
            }
            Self::Corrupt => f.write_str("the saved scan is corrupt"),
        }
    }
}

impl Error for SnapshotError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

pub fn save(tree: &Tree, meta: &SnapshotMeta, out: &mut impl Write) -> io::Result<()> {
    if meta.cursor.len() > MAX_CURSOR {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "scan cursor too long to save",
        ));
    }
    let compacted = tree.compacted();
    let adopted = compacted.adopted();
    let mut out = Output::new(out);
    out.put(&MAGIC)?;
    out.put(&VERSION.to_le_bytes())?;
    out.put(&meta.volume_id.to_le_bytes())?;
    out.put(&meta.taken_at.to_le_bytes())?;
    out.put(&(meta.cursor.len() as u32).to_le_bytes())?;
    out.put(&meta.cursor)?;
    out.put(&compacted.len().to_le_bytes())?;
    out.put(&compacted.orphans().to_le_bytes())?;
    out.put(&(adopted.len() as u32).to_le_bytes())?;
    out.put(&tree.skipped().to_le_bytes())?;
    for node in compacted.nodes() {
        out.put(&encode(&node))?;
    }
    for index in compacted.by_file_id() {
        out.put(&index.to_le_bytes())?;
    }
    for (index, parent_id) in adopted {
        out.put(&index.to_le_bytes())?;
        out.put(&parent_id.to_le_bytes())?;
    }
    for name in compacted.names() {
        out.put(name)?;
    }
    out.finish()
}

/// Reads a saved scan to the end of `input`.
///
/// The tree it returns is consistent whatever the input holds. Names are passed
/// on as they are: check them before building a path to act on.
pub fn load(input: &mut impl Read) -> Result<(Tree, SnapshotMeta), SnapshotError> {
    let mut input = Input::new(input);
    match input.array() {
        Ok(MAGIC) => {}
        Ok(_) | Err(SnapshotError::Corrupt) => return Err(SnapshotError::NotASnapshot),
        Err(error) => return Err(error),
    }
    let version = input.u32()?;
    if version != VERSION {
        return Err(SnapshotError::UnsupportedVersion(version));
    }

    let volume_id = input.u64()?;
    let taken_at = i64::from_le_bytes(input.array()?);
    let cursor_len = input.u32()? as usize;
    if cursor_len > MAX_CURSOR {
        return Err(SnapshotError::Corrupt);
    }
    let mut cursor = Vec::new();
    input.append(&mut cursor, cursor_len as u64)?;

    // No count is verified yet, so nothing is reserved for one: the vectors
    // grow with the bytes that really arrive.
    let node_count = input.u32()?;
    let orphans = input.u32()?;
    let adopted_count = input.u32()?;
    let skipped = input.u64()?;

    let mut tree = Rebuilder::new(orphans);
    for _ in 0..node_count {
        if !tree.push(decode(&input.array()?)) {
            return Err(SnapshotError::Corrupt);
        }
    }
    let mut by_file_id = Vec::new();
    for _ in 0..tree.len().saturating_sub(usize::from(orphans != NO_NODE)) {
        by_file_id.push(input.u32()?);
    }
    let mut adopted = Vec::new();
    for _ in 0..adopted_count {
        adopted.push((input.u32()?, input.u64()?));
    }
    let mut names = Vec::new();
    input.append(&mut names, tree.names_len())?;
    input.finish()?;

    let tree = tree
        .finish(names, by_file_id, adopted, skipped)
        .ok_or(SnapshotError::Corrupt)?;
    let meta = SnapshotMeta {
        volume_id,
        taken_at,
        cursor,
    };
    Ok((tree, meta))
}

fn encode(node: &StoredNode) -> [u8; NODE_SIZE] {
    let mut bytes = [0; NODE_SIZE];
    bytes[..8].copy_from_slice(&node.file_id.to_le_bytes());
    bytes[8..16].copy_from_slice(&node.own.logical.to_le_bytes());
    bytes[16..24].copy_from_slice(&node.own.allocated.to_le_bytes());
    bytes[24..32].copy_from_slice(&node.own.modified.to_le_bytes());
    bytes[32..36].copy_from_slice(&node.parent.to_le_bytes());
    bytes[36..40].copy_from_slice(&node.name_len.to_le_bytes());
    bytes[40..].copy_from_slice(&node.flags.0.to_le_bytes());
    bytes
}

fn decode(bytes: &[u8; NODE_SIZE]) -> StoredNode {
    let u32_at = |at: usize| u32::from_le_bytes(array_at(bytes, at));
    let u64_at = |at: usize| u64::from_le_bytes(array_at(bytes, at));
    StoredNode {
        file_id: u64_at(0),
        own: Own {
            logical: u64_at(8),
            allocated: u64_at(16),
            modified: i64::from_le_bytes(array_at(bytes, 24)),
        },
        parent: u32_at(32),
        name_len: u32_at(36),
        flags: Flags(u16::from_le_bytes(array_at(bytes, 40))),
    }
}

fn array_at<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    let mut array = [0; N];
    array.copy_from_slice(&bytes[at..at + N]);
    array
}

/// Writes in large blocks and keeps the checksum of what it wrote.
struct Output<'a, W> {
    inner: &'a mut W,
    block: Vec<u8>,
    crc: Hasher,
}

impl<'a, W: Write> Output<'a, W> {
    fn new(inner: &'a mut W) -> Self {
        Self {
            inner,
            block: Vec::with_capacity(BLOCK),
            crc: Hasher::new(),
        }
    }

    fn put(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let (now, later) = bytes.split_at(bytes.len().min(BLOCK - self.block.len()));
            self.block.extend_from_slice(now);
            bytes = later;
            if self.block.len() == BLOCK {
                self.write_block()?;
            }
        }
        Ok(())
    }

    fn write_block(&mut self) -> io::Result<()> {
        self.crc.update(&self.block);
        self.inner.write_all(&self.block)?;
        self.block.clear();
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        self.write_block()?;
        self.inner.write_all(&self.crc.finalize().to_le_bytes())?;
        self.inner.flush()
    }
}

/// Reads in large blocks and keeps the checksum of what was taken. An early end
/// of the input is [`SnapshotError::Corrupt`].
struct Input<'a, R> {
    inner: &'a mut R,
    block: Vec<u8>,
    /// `block[taken..filled]` is read and not yet taken.
    taken: usize,
    filled: usize,
    /// Bytes of the block already in the checksum.
    hashed: usize,
    crc: Hasher,
}

impl<'a, R: Read> Input<'a, R> {
    fn new(inner: &'a mut R) -> Self {
        Self {
            inner,
            block: vec![0; BLOCK],
            taken: 0,
            filled: 0,
            hashed: 0,
            crc: Hasher::new(),
        }
    }

    /// Makes at least `count` bytes available, `count` being at most a block.
    fn fill(&mut self, count: usize) -> Result<(), SnapshotError> {
        if self.filled - self.taken >= count {
            return Ok(());
        }
        self.hash_taken();
        self.block.copy_within(self.taken..self.filled, 0);
        self.filled -= self.taken;
        self.taken = 0;
        self.hashed = 0;
        while self.filled < count {
            match self.inner.read(&mut self.block[self.filled..]) {
                Ok(0) => return Err(SnapshotError::Corrupt),
                Ok(read) => self.filled += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(SnapshotError::Io(error)),
            }
        }
        Ok(())
    }

    fn hash_taken(&mut self) {
        self.crc.update(&self.block[self.hashed..self.taken]);
        self.hashed = self.taken;
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], SnapshotError> {
        self.fill(N)?;
        let array = array_at(&self.block, self.taken);
        self.taken += N;
        Ok(array)
    }

    fn u32(&mut self) -> Result<u32, SnapshotError> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64, SnapshotError> {
        self.array().map(u64::from_le_bytes)
    }

    fn append(&mut self, to: &mut Vec<u8>, mut count: u64) -> Result<(), SnapshotError> {
        while count > 0 {
            self.fill(1)?;
            let now = count.min((self.filled - self.taken) as u64) as usize;
            to.extend_from_slice(&self.block[self.taken..self.taken + now]);
            self.taken += now;
            count -= now as u64;
        }
        Ok(())
    }

    /// Checks the checksum and that nothing follows it.
    fn finish(mut self) -> Result<(), SnapshotError> {
        self.hash_taken();
        let expected = std::mem::take(&mut self.crc).finalize();
        if self.u32()? != expected {
            return Err(SnapshotError::Corrupt);
        }
        match self.fill(1) {
            Err(SnapshotError::Corrupt) => Ok(()),
            Ok(()) => Err(SnapshotError::Corrupt),
            Err(error) => Err(error),
        }
    }
}
