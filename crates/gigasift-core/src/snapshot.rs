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
use crate::tree::stored::{NO_NODE, Rebuilder, StoredNode, grow, node_limit};
use crate::tree::{Own, Tree};

const MAGIC: [u8; 4] = *b"UNHD";
const VERSION: u32 = 1;
/// Longest [`SnapshotMeta::cursor`] that can be saved or loaded.
pub const MAX_CURSOR_BYTES: usize = 64 * 1024;
const NODE_SIZE: usize = 42;
/// Bytes read or written at a time.
const BLOCK: usize = 1 << 20;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SnapshotMeta {
    pub volume_id: u64,
    /// Unix seconds.
    pub taken_at: i64,
    /// Where a later refresh resumes from. Only the platform that wrote it reads
    /// it. At most [`MAX_CURSOR_BYTES`].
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

/// Writes nothing and returns [`io::ErrorKind::InvalidInput`] for what
/// [`load`] would refuse: a cursor over [`MAX_CURSOR_BYTES`], or a name below
/// the root that is empty, `.`, `..` or contains NUL or `/`.
pub fn save(tree: &Tree, meta: &SnapshotMeta, out: &mut impl Write) -> io::Result<()> {
    let refuse = |what| Err(io::Error::new(io::ErrorKind::InvalidInput, what));
    if meta.cursor.len() > MAX_CURSOR_BYTES {
        return refuse("scan cursor too long to save");
    }
    let compacted = tree.compacted();
    if !compacted.names_are_components() {
        return refuse("a name in the scan is not a single path component");
    }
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
/// The tree it returns is consistent whatever the input holds, and no name below
/// its root is empty, `.`, `..` or contains NUL or `/`. See [`Tree::path`] for
/// what is left to check before acting on a path. Memory grows with the input
/// that really arrives; running out of it is an [`SnapshotError::Io`].
///
/// It can be several times the input, if the input claims more than it holds:
/// [`load_sized`] keeps it in proportion where the length is known.
pub fn load(input: &mut impl Read) -> Result<(Tree, SnapshotMeta), SnapshotError> {
    load_claiming(input, None)
}

/// [`load`] for an input of at most `length` bytes. Claims of more than that
/// can hold are [`SnapshotError::Corrupt`], and the tree takes while loading at
/// most three times `length`, apart from a fixed amount.
pub fn load_sized(
    input: &mut impl Read,
    length: u64,
) -> Result<(Tree, SnapshotMeta), SnapshotError> {
    load_claiming(input, Some(length))
}

fn load_claiming(
    input: &mut impl Read,
    length: Option<u64>,
) -> Result<(Tree, SnapshotMeta), SnapshotError> {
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
    if cursor_len > MAX_CURSOR_BYTES {
        return Err(SnapshotError::Corrupt);
    }
    let mut cursor = Vec::new();
    grow(&mut cursor, cursor_len)?;
    while cursor.len() < cursor_len {
        cursor.extend_from_slice(input.some(cursor_len - cursor.len())?);
    }

    let node_count = input.u32()?;
    let orphans = input.u32()?;
    let adopted_count = input.u32()?;
    let skipped = input.u64()?;
    // The orphans node is neither the root nor empty, and only it adopts.
    let possible = match orphans {
        NO_NODE => adopted_count == 0,
        _ => {
            orphans != 0
                && orphans < node_count
                && adopted_count > 0
                && adopted_count <= node_count - 2
        }
    };
    if node_count == 0 || node_count > node_limit(orphans) || !possible {
        return Err(SnapshotError::Corrupt);
    }

    // Without the length of the input no count is reserved for: the
    // vectors grow with the entries that really arrive and pass their checks,
    // the counts only capping how far.
    let mut tree = Rebuilder::new(orphans, node_count);
    // With the length known the counts can be held against it, and the room
    // taken at once: growing would hold the old and the new copy together.
    if let Some(length) = length {
        // Every node takes its own bytes and four in the order by file id; the
        // orphans node has no such entry, but more than that in adopted ones.
        if u64::from(node_count) > length / (NODE_SIZE as u64 + 4) {
            return Err(SnapshotError::Corrupt);
        }
        tree.reserve_nodes()?;
    }
    for _ in 0..node_count {
        tree.push(decode(&input.array()?))?;
    }
    if tree.orphaned() != adopted_count {
        return Err(SnapshotError::Corrupt);
    }
    for _ in 0..tree.file_ids() {
        tree.push_file_id(input.u32()?)?;
    }
    tree.end_file_ids()?;
    for _ in 0..adopted_count {
        tree.push_adopted(input.u32()?, input.u64()?)?;
    }
    if let Some(length) = length {
        if tree.names_len() > length {
            return Err(SnapshotError::Corrupt);
        }
        tree.reserve_names()?;
    }
    for i in 0..tree.len() {
        let mut left = tree.name_len(i) as usize;
        while left > 0 {
            let piece = input.some(left)?;
            left -= piece.len();
            tree.push_name(piece)?;
        }
        tree.check_name(i)?;
    }
    input.finish()?;

    let tree = tree.finish(skipped)?;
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

    /// Takes from one to `most` bytes, as many as are at hand.
    fn some(&mut self, most: usize) -> Result<&[u8], SnapshotError> {
        self.fill(1)?;
        let start = self.taken;
        self.taken += most.min(self.filled - self.taken);
        Ok(&self.block[start..self.taken])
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
