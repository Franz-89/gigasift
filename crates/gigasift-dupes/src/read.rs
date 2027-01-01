//! Reads files and digests them. No file is read twice for the same digest.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::num::NonZeroUsize;

use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

use crate::fingerprint::Known;
use crate::{Fingerprint, Source, Unread, UnreadCause, parallel};

/// Bytes read at each end of a file to tell most different files apart.
const EDGE: u64 = 64 << 10;
pub(crate) const BUFFER: usize = 1 << 20;

/// The search was cancelled.
pub(crate) struct Stopped;

pub(crate) enum Failure {
    Stopped,
    Changed,
    Io(io::Error),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// A file to read: its edges, or the whole content if they are already known.
struct Job {
    node: NodeId,
    prior: Option<Fingerprint>,
}

struct Outcome {
    node: NodeId,
    print: Result<Fingerprint, Failure>,
    /// The stamp was seen, so earlier fingerprints of the file are obsolete.
    examined: bool,
}

#[derive(Default)]
struct Slot {
    print: Option<Fingerprint>,
    examined: bool,
    failed: bool,
}

/// What the reading threads share.
struct Disk<'a, S> {
    tree: &'a Tree,
    source: &'a S,
    known: Known<'a>,
    progress: &'a Progress,
}

pub(crate) struct Reader<'a, S> {
    disk: Disk<'a, S>,
    readers: NonZeroUsize,
    slots: HashMap<NodeId, Slot>,
    unread: Vec<Unread>,
    /// Upper bound of the bytes all the passes so far may read.
    planned: u64,
}

impl<'a, S: Source> Reader<'a, S> {
    pub(crate) fn new(
        tree: &'a Tree,
        source: &'a S,
        readers: NonZeroUsize,
        known: &'a [Fingerprint],
        progress: &'a Progress,
    ) -> Self {
        Self {
            disk: Disk {
                tree,
                source,
                known: Known::new(known),
                progress,
            },
            readers,
            slots: HashMap::new(),
            unread: Vec::new(),
            planned: 0,
        }
    }

    /// Digests the ends of each file. Small files get their full digest too.
    pub(crate) fn edges(&mut self, nodes: &[NodeId]) -> Result<(), Stopped> {
        let jobs = nodes
            .iter()
            .filter(|node| !self.slots.contains_key(node))
            .map(|&node| Job { node, prior: None })
            .collect();
        self.pass(jobs, 2 * EDGE)
    }

    /// Digests the whole content of each file.
    pub(crate) fn full(&mut self, nodes: &[NodeId]) -> Result<(), Stopped> {
        self.edges(nodes)?;
        let jobs = nodes
            .iter()
            .filter_map(|&node| {
                let print = *self.print(node).filter(|print| print.full.is_none())?;
                Some(Job {
                    node,
                    prior: Some(print),
                })
            })
            .collect();
        self.pass(jobs, u64::MAX)
    }

    /// `None` for a file that was not asked for or could not be read.
    pub(crate) fn print(&self, node: NodeId) -> Option<&Fingerprint> {
        let slot = self.slots.get(&node).filter(|slot| !slot.failed)?;
        slot.print.as_ref()
    }

    /// The fingerprints to keep, by file id, and the files not read, by node.
    pub(crate) fn finish(mut self) -> (Vec<Fingerprint>, Vec<Unread>) {
        let Disk { tree, source, .. } = self.disk;
        let mut examined: Vec<u64> = self
            .slots
            .iter()
            .filter(|(_, slot)| slot.examined)
            .map(|(&node, _)| tree.file_id(node))
            .collect();
        examined.sort_unstable();
        let mut prints: Vec<Fingerprint> = self
            .slots
            .into_values()
            .filter_map(|slot| slot.print)
            .chain(self.disk.known.unexamined(&examined))
            // Under any other id the next scan can have another file.
            .filter(|print| source.lasting_id(print.file_id))
            .collect();
        prints.sort_by_key(|print| print.file_id);
        self.unread.sort_unstable_by_key(|unread| unread.node.0);
        (prints, self.unread)
    }

    /// Reads at most `limit` bytes of each file, in file id order.
    fn pass(&mut self, mut jobs: Vec<Job>, limit: u64) -> Result<(), Stopped> {
        let disk = &self.disk;
        jobs.sort_unstable_by_key(|job| (disk.tree.file_id(job.node), job.node.0));
        jobs.dedup_by_key(|job| job.node);
        self.planned = jobs
            .iter()
            .map(|job| disk.tree.totals(job.node).logical.min(limit))
            .fold(self.planned, u64::saturating_add);
        disk.progress.set_bytes_total(self.planned);
        let outcomes = parallel::map(&jobs, self.readers.get(), BUFFER, |job, buffer| {
            disk.read(job, buffer)
        });
        for outcome in outcomes {
            self.record(outcome);
        }
        if self.disk.progress.is_cancelled() {
            return Err(Stopped);
        }
        Ok(())
    }

    fn record(&mut self, outcome: Outcome) {
        let node = outcome.node;
        let slot = self.slots.entry(node).or_default();
        slot.examined |= outcome.examined;
        let cause = match outcome.print {
            Ok(print) => {
                slot.print = Some(print);
                return;
            }
            Err(Failure::Stopped) => return,
            Err(Failure::Changed) => {
                slot.print = None;
                UnreadCause::Changed
            }
            Err(Failure::Io(error)) => UnreadCause::Io(error),
        };
        slot.failed = true;
        self.unread.push(Unread { node, cause });
    }
}

impl<S: Source> Disk<'_, S> {
    /// `None` once the search is cancelled.
    fn read(&self, job: &Job, buffer: &mut [u8]) -> Option<Outcome> {
        if self.progress.is_cancelled() {
            return None;
        }
        let mut examined = false;
        let print = self.fingerprint(job, buffer, &mut examined);
        if matches!(print, Err(Failure::Stopped)) {
            return None;
        }
        if job.prior.is_none() {
            self.progress.add_items(1);
        }
        Some(Outcome {
            node: job.node,
            print,
            examined,
        })
    }

    fn fingerprint(
        &self,
        job: &Job,
        buffer: &mut [u8],
        examined: &mut bool,
    ) -> Result<Fingerprint, Failure> {
        let file = retry(self.progress, || self.source.open(job.node))?;
        let stamp = retry(self.progress, || self.source.stamp(&file))?;
        *examined = true;
        let totals = self.tree.totals(job.node);
        let size = totals.logical;
        let as_scanned = stamp.size == size && self.source.modified(&stamp) == totals.newest;
        if !as_scanned || job.prior.is_some_and(|prior| prior.stamp != stamp) {
            return Err(Failure::Changed);
        }
        let file_id = self.tree.file_id(job.node);
        if job.prior.is_none()
            && let Some(known) = self.known.matching(file_id, stamp)
            && self.source.lasting_id(file_id)
        {
            return Ok(known);
        }
        let mut content = Content {
            file,
            buffer,
            progress: self.progress,
        };
        let print = match job.prior {
            Some(prior) => Fingerprint {
                full: Some(content.whole(size)?),
                ..prior
            },
            None => {
                let (edges, full) = content.edges(size)?;
                Fingerprint {
                    file_id,
                    stamp,
                    edges,
                    full,
                }
            }
        };
        if retry(self.progress, || self.source.stamp(&content.file))? != stamp {
            return Err(Failure::Changed);
        }
        Ok(print)
    }
}

/// An open file being digested.
pub(crate) struct Content<'a, F> {
    pub(crate) file: F,
    pub(crate) buffer: &'a mut [u8],
    pub(crate) progress: &'a Progress,
}

impl<F: Read + Seek> Content<'_, F> {
    /// The digest of the ends and, when they cover the file, of all of it.
    fn edges(&mut self, size: u64) -> Result<([u8; 16], Option<[u8; 32]>), Failure> {
        let mut edges = blake3::Hasher::new();
        edges.update(&size.to_le_bytes());
        let full = if size <= 2 * EDGE {
            let mut full = blake3::Hasher::new();
            self.span(0, size, |bytes| {
                edges.update(bytes);
                full.update(bytes);
            })?;
            Some(*full.finalize().as_bytes())
        } else {
            for start in [0, size - EDGE] {
                self.span(start, EDGE, |bytes| {
                    edges.update(bytes);
                })?;
            }
            None
        };
        self.expect_end()?;
        let mut short = [0; 16];
        short.copy_from_slice(&edges.finalize().as_bytes()[..16]);
        Ok((short, full))
    }

    pub(crate) fn whole(&mut self, size: u64) -> Result<[u8; 32], Failure> {
        let mut full = blake3::Hasher::new();
        self.span(0, size, |bytes| {
            full.update(bytes);
        })?;
        self.expect_end()?;
        Ok(*full.finalize().as_bytes())
    }

    /// Hands `len` bytes from `start` to `sink`, a buffer at a time.
    fn span(&mut self, start: u64, len: u64, mut sink: impl FnMut(&[u8])) -> Result<(), Failure> {
        retry(self.progress, || self.file.seek(SeekFrom::Start(start)))?;
        let mut left = len;
        while left > 0 {
            if self.progress.is_cancelled() {
                return Err(Failure::Stopped);
            }
            let room = self.buffer.len();
            let want = usize::try_from(left).map_or(room, |left| left.min(room));
            let got = match self.file.read(&mut self.buffer[..want]) {
                // The file ends before its size.
                Ok(0) => return Err(Failure::Changed),
                Ok(got) => got.min(want),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            sink(&self.buffer[..got]);
            self.progress.add_bytes(got as u64);
            left -= got as u64;
        }
        Ok(())
    }

    /// The file must not go on after what its size promised.
    fn expect_end(&mut self) -> Result<(), Failure> {
        match retry(self.progress, || self.file.read(&mut [0]))? {
            0 => Ok(()),
            _ => Err(Failure::Changed),
        }
    }
}

/// Repeats an interrupted call, unless the search is cancelled meanwhile.
pub(crate) fn retry<T>(
    progress: &Progress,
    mut call: impl FnMut() -> io::Result<T>,
) -> Result<T, Failure> {
    loop {
        match call() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if progress.is_cancelled() {
                    return Err(Failure::Stopped);
                }
            }
            result => return Ok(result?),
        }
    }
}
