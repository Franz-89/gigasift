//! Reading the index of files from the volume and turning it into a tree.
//!
//! A few threads each read a chunk of the index and interpret it, while the calling thread
//! collects what they found. The disk is the bottleneck: as long as more threads wait for it
//! than interpret records, it always has the next read at hand.

use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::Duration;

use unhoard_core::record::{Flags, Link, Record};
use unhoard_core::scan::{Progress, ScanError};
use unhoard_core::tree::{Tree, TreeBuilder};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_IO_PENDING, ERROR_NOT_SUPPORTED,
    ERROR_UNRECOGNIZED_VOLUME, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED, ReadFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0,
};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_QUERY_USN_JOURNAL, NTFS_VOLUME_DATA_BUFFER,
    USN_JOURNAL_DATA_V0,
};
use windows_sys::Win32::System::Threading::CreateEventW;

use super::journal::Cursor;
use super::layout::{BlockSource, Geometry, MftLayout, ReadPlan, load_layout, plan_reads_with_gap};
use super::record::{ParsedRecord, parse_record};
use crate::volume::{QuietErrors, scan_error, volume_name};

const ROOT_RECORD: u64 = 5;
/// Records below this number belong to the file system, some of them reserved and empty.
const FIRST_USER_RECORD: u64 = 16;
const RECORD_NUMBER_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// Unbuffered reads go straight into memory that starts at a multiple of this, unless the
/// sectors are larger still.
const MEMORY_ALIGNMENT: usize = 4096;
/// How long a cancelled scan can go unnoticed.
const TICK: Duration = Duration::from_millis(20);

/// A volume whose index can be read, by several threads at a time.
pub trait VolumeReader: BlockSource + Send {
    fn volume_id(&self) -> u64;

    /// Where the change journal is now; `None` if there is none or it cannot be asked.
    fn journal_position(&self) -> Option<Cursor>;

    /// Ends the reads in progress with an error. They may still take a moment.
    fn cancel_reads(&self);

    /// Sends a control code that only reads and returns the bytes written to `output`.
    fn control(&self, _code: u32, _input: &[u8], _output: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// An NTFS volume opened for reading only.
///
/// One handle serves every thread, as the first read on each new one is slow: NTFS seems to
/// write out its pending changes then.
pub struct VolumeSource {
    handle: OwnedHandle,
    volume_id: u64,
    alignment: usize,
}

/// Opens the volume mounted at `root`, a drive or a folder.
pub fn open_volume(root: &str) -> Result<(VolumeSource, Geometry), ScanError> {
    // A substituted drive is a folder of another volume.
    let device = volume_name(root)
        .ok_or_else(|| ScanError::Unsupported(format!("{root} is not the root of a volume")))?;
    let mut source = VolumeSource::open(device.trim_end_matches('\\')).map_err(scan_error)?;
    let data: NTFS_VOLUME_DATA_BUFFER =
        source
            .query(FSCTL_GET_NTFS_VOLUME_DATA)
            .map_err(|error| match error.raw_os_error() {
                Some(code) if NOT_NTFS.contains(&(code as u32)) => {
                    ScanError::Unsupported(format!("{root} is not an NTFS volume"))
                }
                _ => scan_error(error),
            })?;
    let positive = |value: i64| {
        u64::try_from(value)
            .map_err(|_| ScanError::Unsupported("the volume states a negative size".to_string()))
    };
    let geometry = Geometry {
        bytes_per_cluster: data.BytesPerCluster,
        bytes_per_record: data.BytesPerFileRecordSegment,
        bytes_per_sector: data.BytesPerSector,
        mft_start_lcn: positive(data.MftStartLcn)?,
        mft_valid_len: positive(data.MftValidDataLength)?,
        total_clusters: positive(data.TotalClusters)?,
    };
    source.volume_id = data.VolumeSerialNumber as u64;
    source.alignment = memory_alignment(&geometry);
    Ok((source, geometry))
}

/// What other file systems answer to a question only NTFS understands.
const NOT_NTFS: [u32; 4] = [
    ERROR_INVALID_FUNCTION,
    ERROR_INVALID_PARAMETER,
    ERROR_NOT_SUPPORTED,
    ERROR_UNRECOGNIZED_VOLUME,
];

impl VolumeSource {
    fn open(path: &str) -> io::Result<Self> {
        let file: File = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED)
            .open(path)?;
        Ok(Self {
            handle: file.into(),
            volume_id: 0,
            alignment: MEMORY_ALIGNMENT,
        })
    }

    /// Asks the file system a question without parameters.
    fn query<T: VolumeAnswer>(&self, code: u32) -> io::Result<T> {
        let mut answer = T::default();
        let size = mem::size_of::<T>();
        let written = self.wait_for(0, |handle, state| {
            // SAFETY: `answer` is writable for `size` bytes and, like `state`, outlives the
            // call: `wait_for` returns only when it has ended.
            unsafe {
                DeviceIoControl(
                    handle,
                    code,
                    ptr::null(),
                    0,
                    (&raw mut answer).cast(),
                    size as u32,
                    ptr::null_mut(),
                    state,
                )
            }
        })?;
        if written < size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(answer)
    }

    /// Starts an operation at `offset` and returns once it has ended, however it ended. That
    /// makes it safe for the operation to use memory borrowed by `start`. Returns the number
    /// of bytes transferred.
    fn wait_for(
        &self,
        offset: u64,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        // With many operations on one handle, each needs an event to be waited for.
        // SAFETY: a nameless event with default security takes no pointers.
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so `event` is a handle that nothing else owns.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        let mut state = OVERLAPPED {
            Internal: 0,
            InternalHigh: 0,
            Anonymous: OVERLAPPED_0 {
                Anonymous: OVERLAPPED_0_0 {
                    Offset: offset as u32,
                    OffsetHigh: (offset >> 32) as u32,
                },
            },
            hEvent: event.as_raw_handle(),
        };
        let state = &raw mut state;
        let handle = self.handle.as_raw_handle();
        if start(handle, state) == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
        }
        let mut transferred = 0;
        // SAFETY: `state` belongs to the operation just started on this handle. The call waits
        // for its end, a cancelled one included.
        if unsafe { GetOverlappedResult(handle, state, &mut transferred, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(transferred as usize)
    }

    fn read_aligned(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let length = u32::try_from(buf.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let read = self.wait_for(offset, |handle, state| {
            // SAFETY: `buf` is writable for `length` bytes and, like `state`, outlives the
            // read: `wait_for` returns only when it has ended.
            unsafe { ReadFile(handle, buf.as_mut_ptr(), length, ptr::null_mut(), state) }
        })?;
        if read < buf.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }
}

/// The answers to [`VolumeSource::query`]: structures of integers, valid whatever their bytes.
trait VolumeAnswer: Default {}
impl VolumeAnswer for NTFS_VOLUME_DATA_BUFFER {}
impl VolumeAnswer for USN_JOURNAL_DATA_V0 {}

impl BlockSource for VolumeSource {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if buf.as_ptr().addr().is_multiple_of(self.alignment) {
            return self.read_aligned(offset, buf);
        }
        let mut aligned = AlignedBuffer::new(buf.len(), self.alignment);
        self.read_aligned(offset, aligned.get(buf.len()))?;
        buf.copy_from_slice(aligned.get(buf.len()));
        Ok(())
    }
}

impl VolumeReader for VolumeSource {
    fn volume_id(&self) -> u64 {
        self.volume_id
    }

    fn journal_position(&self) -> Option<Cursor> {
        let journal: USN_JOURNAL_DATA_V0 = self.query(FSCTL_QUERY_USN_JOURNAL).ok()?;
        Some(Cursor {
            journal_id: journal.UsnJournalID,
            next_usn: journal.NextUsn,
        })
    }

    fn cancel_reads(&self) {
        // Nothing to cancel is not a failure, and no other one can be helped.
        // SAFETY: the handle is open; a null pointer stands for all of its operations.
        unsafe { CancelIoEx(self.handle.as_raw_handle(), ptr::null()) };
    }

    fn control(&self, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        let in_len = u32::try_from(input.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let out_len = u32::try_from(output.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        self.wait_for(0, |handle, state| {
            // SAFETY: `input` is readable and `output` writable for the lengths given, and
            // they, like `state`, outlive the call: `wait_for` returns only when it has ended.
            unsafe {
                DeviceIoControl(
                    handle,
                    code,
                    input.as_ptr().cast(),
                    in_len,
                    output.as_mut_ptr().cast(),
                    out_len,
                    ptr::null_mut(),
                    state,
                )
            }
        })
    }
}

fn memory_alignment(geometry: &Geometry) -> usize {
    MEMORY_ALIGNMENT.max(geometry.bytes_per_sector as usize)
}

/// Memory that unbuffered reads can write to directly.
struct AlignedBuffer {
    memory: Vec<u8>,
    start: usize,
}

impl AlignedBuffer {
    fn new(length: usize, alignment: usize) -> Self {
        let memory = vec![0u8; length + alignment];
        let past = memory.as_ptr().addr() % alignment;
        Self {
            start: if past == 0 { 0 } else { alignment - past },
            memory,
        }
    }

    fn get(&mut self, length: usize) -> &mut [u8] {
        &mut self.memory[self.start..][..length]
    }
}

/// What suits a disk best.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Pace {
    /// Reads at a time. The threads that make them also interpret what they read.
    pub reads: usize,
    /// The longest free stretch to read through, in bytes.
    pub max_gap_len: u64,
}

/// Builds the tree of a volume from its index. Returns with it the number of records that could not be made sense of. What makes the index unusable is
/// found before anything else is read and is [`ScanError::Unsupported`].
pub(crate) fn read_index(
    source: &dyn VolumeReader,
    geometry: &Geometry,
    root_name: &[u8],
    pace: Pace,
    progress: &Progress,
) -> Result<(Tree, u64), ScanError> {
    let (layout, root) = cancellable(source, progress, || {
        let layout = load_layout(source, geometry)?;
        let root = root_reference(source, geometry, &layout)?;
        Ok((layout, root))
    })?;
    let plan = plan_reads_with_gap(&layout, geometry, pace.max_gap_len);
    let split_records = plan.split.len() as u64 * u64::from(geometry.bytes_per_record);
    let chunks: u64 = plan.chunks.iter().map(|c| c.byte_len(geometry)).sum();
    progress.set_bytes_total(chunks + split_records);

    let reading = Reading {
        source,
        geometry,
        in_use: &layout.in_use,
        plan: &plan,
        progress,
        next: AtomicUsize::new(0),
        stopped: AtomicBool::new(false),
    };
    let mut collector = Collector::new(TreeBuilder::new(root, root_name));
    reading.run(pace.reads.max(1), &mut collector)?;
    drop((plan, layout));
    if progress.is_cancelled() {
        return Err(ScanError::Cancelled);
    }
    let (builder, unplaced) = collector.finish();
    let tree = builder.finish();
    let unreadable = unplaced.saturating_add(tree.skipped());
    Ok((tree, unreadable))
}

/// Does what reads from `source` on another thread, so that this one can cancel the reads.
fn cancellable<T: Send>(
    source: &dyn VolumeReader,
    progress: &Progress,
    work: impl FnOnce() -> Result<T, ScanError> + Send,
) -> Result<T, ScanError> {
    thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel::<()>(0);
        let worker = thread::Builder::new().spawn_scoped(scope, move || {
            // Dropped when the work ends, however it ends.
            let _sender = sender;
            let _quiet = QuietErrors::new();
            work()
        })?;
        while receiver.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout) {
            if progress.is_cancelled() {
                source.cancel_reads();
            }
        }
        let result = worker.join().unwrap_or_else(|_| Err(thread_failed()));
        // What a cancelled read has to say is not the cause.
        if progress.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        result
    })
}

pub(super) fn thread_failed() -> ScanError {
    ScanError::Io(io::Error::other("a scan thread failed"))
}

/// The reference of the root folder, which its entries name as their parent.
fn root_reference(
    source: &dyn VolumeReader,
    geometry: &Geometry,
    layout: &MftLayout,
) -> Result<u64, ScanError> {
    let mut bytes = layout.read_record(source, geometry, ROOT_RECORD)?;
    match parse_record(&mut bytes, ROOT_RECORD) {
        Ok(Some(root)) if root.flags.contains(Flags::DIRECTORY) && root.base_id.is_none() => {
            Ok(root.file_id)
        }
        _ => Err(ScanError::Unsupported(
            "the volume has no valid root folder".to_string(),
        )),
    }
}

/// What came out of one read.
#[derive(Default)]
struct Batch {
    records: Vec<ParsedRecord>,
    unreadable: u64,
}

struct Reading<'a> {
    source: &'a dyn VolumeReader,
    geometry: &'a Geometry,
    in_use: &'a [u8],
    plan: &'a ReadPlan,
    progress: &'a Progress,
    /// The next part of the plan to read: its chunks, then its split records.
    next: AtomicUsize,
    stopped: AtomicBool,
}

impl Reading<'_> {
    /// Reads the whole plan on `threads` threads. When it returns, they have all ended.
    fn run(&self, threads: usize, collector: &mut Collector<TreeBuilder>) -> Result<(), ScanError> {
        thread::scope(|scope| {
            // Bounded, so that records do not pile up if collecting them is the slow part.
            let (sender, receiver) = mpsc::sync_channel(threads);
            let mut workers = Vec::with_capacity(threads);
            let mut not_started = None;
            for _ in 0..threads {
                let sender = sender.clone();
                match thread::Builder::new().spawn_scoped(scope, move || self.work(&sender)) {
                    Ok(worker) => workers.push(worker),
                    // Fewer threads only make the scan slower.
                    Err(error) => {
                        not_started = Some(error);
                        break;
                    }
                }
            }
            drop(sender);

            let mut failure = None;
            loop {
                match receiver.recv_timeout(TICK) {
                    Ok(Ok(batch)) if failure.is_none() => collector.add_batch(batch),
                    // The first failure is the cause; the others are reads it cancelled.
                    Ok(Err(error)) if failure.is_none() => failure = Some(ScanError::Io(error)),
                    Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if failure.is_none() && self.progress.is_cancelled() {
                    failure = Some(ScanError::Cancelled);
                }
                if failure.is_some() {
                    self.stopped.store(true, Ordering::Relaxed);
                    // Every time: a thread may have started a read since the last one.
                    self.source.cancel_reads();
                }
            }

            if let (Some(error), true) = (not_started, workers.is_empty()) {
                failure = Some(ScanError::Io(error));
            }
            for worker in workers {
                if worker.join().is_err() {
                    failure = Some(thread_failed());
                }
            }
            failure.map_or(Ok(()), Err)
        })
    }

    fn work(&self, sender: &SyncSender<io::Result<Batch>>) {
        let _quiet = QuietErrors::new();
        let chunks = self.plan.chunks.iter().map(|c| c.byte_len(self.geometry));
        // Chunks have a limit, so no plan makes this large.
        let largest = chunks.max().unwrap_or(0) as usize;
        let largest = largest.max(self.geometry.bytes_per_record as usize);
        let mut buffer = AlignedBuffer::new(largest, memory_alignment(self.geometry));
        while !self.stopped.load(Ordering::Relaxed) {
            let part = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(result) = self.read_part(part, &mut buffer) else {
                return;
            };
            let failed = result.is_err();
            if sender.send(result).is_err() || failed {
                return;
            }
        }
    }

    /// Reads one part of the plan and interprets its records; `None` past the last part.
    fn read_part(&self, part: usize, buffer: &mut AlignedBuffer) -> Option<io::Result<Batch>> {
        let record_len = self.geometry.bytes_per_record as usize;
        let (first, bytes) = if let Some(chunk) = self.plan.chunks.get(part) {
            let bytes = buffer.get(chunk.byte_len(self.geometry) as usize);
            if let Err(error) = self.source.read_at(chunk.disk_offset, bytes) {
                return Some(Err(error));
            }
            self.progress.add_bytes(bytes.len() as u64);
            // What follows the records only fills the sector.
            (
                chunk.first_record,
                &mut bytes[..chunk.records as usize * record_len],
            )
        } else {
            let record = self.plan.split.get(part - self.plan.chunks.len())?;
            let bytes = buffer.get(record_len);
            let mut rest = &mut bytes[..];
            for extent in &record.parts {
                let (piece, after) = rest.split_at_mut(extent.len as usize);
                if let Err(error) = self.source.read_at(extent.disk_offset, piece) {
                    return Some(Err(error));
                }
                rest = after;
            }
            self.progress.add_bytes(record_len as u64);
            (record.record, bytes)
        };

        let mut batch = Batch::default();
        for (number, record) in (first..).zip(bytes.chunks_exact_mut(record_len)) {
            match parse_record(record, number) {
                Ok(Some(record)) => batch.records.push(record),
                Ok(None) => {}
                // Reads go through records that are not in use, which may hold anything.
                Err(_) => batch.unreadable += u64::from(is_in_use(self.in_use, number)),
            }
        }
        let names = batch.records.iter().map(|record| record.links.len() as u64);
        self.progress.add_items(names.sum());
        Some(Ok(batch))
    }
}

/// A record beyond the bitmap counts as in use.
fn is_in_use(bitmap: &[u8], number: u64) -> bool {
    bitmap
        .get((number / 8) as usize)
        .is_none_or(|bits| bits >> (number % 8) & 1 != 0)
}

/// What takes the files the records of a volume describe.
pub(super) trait Sink {
    fn add(&mut self, record: &Record<'_>);
}

impl Sink for TreeBuilder {
    fn add(&mut self, record: &Record<'_>) {
        TreeBuilder::add(self, record);
    }
}

/// Puts together the records of a volume into files, in whatever order they come.
pub(super) struct Collector<S> {
    sink: S,
    /// Records that have parts elsewhere, and those parts: they are put together at the end.
    bases: Vec<ParsedRecord>,
    extensions: Vec<ParsedRecord>,
    unreadable: u64,
}

impl<S: Sink> Collector<S> {
    pub(super) fn new(sink: S) -> Self {
        Self {
            sink,
            bases: Vec::new(),
            extensions: Vec::new(),
            unreadable: 0,
        }
    }

    fn add_batch(&mut self, batch: Batch) {
        self.unreadable += batch.unreadable;
        for record in batch.records {
            self.add(record);
        }
    }

    pub(super) fn add(&mut self, record: ParsedRecord) {
        if record.base_id.is_some() {
            self.extensions.push(record);
        } else if record.attribute_list.is_some() {
            self.bases.push(record);
        } else {
            self.place(record);
        }
    }

    /// Returns the sink with the number of records that could not be placed by name.
    pub(super) fn finish(mut self) -> (S, u64) {
        let mut bases = mem::take(&mut self.bases);
        let mut extensions = mem::take(&mut self.extensions);
        bases.sort_unstable_by_key(|base| base.file_id);
        // By their number, so that the names of a file always have the same order.
        extensions.sort_unstable_by_key(|extension| (extension.base_id, extension.file_id));
        for extension in extensions {
            // The whole reference: a record used again for another file is not the base.
            let base = extension
                .base_id
                .and_then(|id| bases.binary_search_by_key(&id, |base| base.file_id).ok());
            match base {
                Some(base) => merge(&mut bases[base], extension),
                None => self.place_apart(extension),
            }
        }
        for base in bases {
            self.place(base);
        }
        (self.sink, self.unreadable)
    }

    fn place(&mut self, record: ParsedRecord) {
        if !record.links.is_empty() {
            let links = record
                .links
                .iter()
                .map(|link| (link.parent_id, &link.name[..]));
            add_to_sink(&mut self.sink, &record, links);
            return;
        }
        // The records NTFS reserves for later are in use, without a name or content.
        let reserved = record.file_id & RECORD_NUMBER_MASK < FIRST_USER_RECORD;
        if !reserved || record.allocated > 0 {
            self.place_apart(record);
        }
    }

    /// Keeps the space of a record that belongs to no known name: with a made-up one, below a
    /// parent that does not exist, it ends up with the orphans of the tree.
    fn place_apart(&mut self, record: ParsedRecord) {
        self.unreadable += 1;
        let name = format!("<record {}>", record.file_id & RECORD_NUMBER_MASK);
        let parent_id = record.base_id.unwrap_or(record.file_id);
        let link = (parent_id, name.as_bytes());
        add_to_sink(&mut self.sink, &record, [link].into_iter());
    }
}

/// Adds to a file what another record holds of it.
fn merge(base: &mut ParsedRecord, extension: ParsedRecord) {
    base.links.extend(extension.links);
    // Each stream states its size once, in the record where it starts.
    base.logical = base.logical.saturating_add(extension.logical);
    base.allocated = base.allocated.saturating_add(extension.allocated);
    base.modified = base.modified.or(extension.modified);
    let flags = extension.flags.0 & !Flags::DIRECTORY.0;
    base.flags = base.flags | Flags(flags);
}

fn add_to_sink<'a>(
    sink: &mut impl Sink,
    record: &ParsedRecord,
    mut links: impl ExactSizeIterator<Item = (u64, &'a [u8])>,
) {
    let link = |(parent_id, name)| Link { parent_id, name };
    let mut add = |links: &[Link<'_>]| {
        sink.add(&Record {
            file_id: record.file_id,
            links,
            logical: record.logical,
            allocated: record.allocated,
            modified: record.modified.unwrap_or(i64::MIN),
            flags: record.flags,
        });
    };
    // Nearly every file has one name, which needs no list.
    if links.len() == 1
        && let Some(only) = links.next()
    {
        add(&[link(only)]);
    } else {
        add(&links.map(link).collect::<Vec<_>>());
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    use tempfile::NamedTempFile;
    use windows_sys::Win32::Foundation::{ERROR_OPERATION_ABORTED, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
    use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE};

    use super::*;

    /// A file stands in for a volume, which only an administrator can open.
    fn file_source(content: &[u8]) -> (NamedTempFile, VolumeSource) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(content).unwrap();
        file.flush().unwrap();
        let source = VolumeSource::open(file.path().to_str().unwrap()).unwrap();
        (file, source)
    }

    fn content(sectors: usize) -> Vec<u8> {
        (0..sectors * 4096).map(|at| (at / 7 % 251) as u8).collect()
    }

    #[test]
    fn reads_reach_aligned_and_unaligned_memory() {
        let content = content(8);
        let (_file, source) = file_source(&content);
        for shift in [0, 1, 512] {
            let mut buffer = AlignedBuffer::new(3 * 4096, MEMORY_ALIGNMENT);
            let buffer = &mut buffer.get(3 * 4096)[shift..][..8192];
            source.read_at(4096, buffer).unwrap();
            assert!(buffer == &content[4096..][..8192], "shift {shift}");
        }
    }

    #[test]
    fn threads_share_one_handle() {
        let content = content(64);
        let (_file, source) = file_source(&content);
        thread::scope(|scope| {
            for first in 0..8 {
                let (source, content) = (&source, &content);
                scope.spawn(move || {
                    let mut buffer = AlignedBuffer::new(4096, MEMORY_ALIGNMENT);
                    for block in (first..64).step_by(8).cycle().take(200) {
                        let buffer = buffer.get(4096);
                        source.read_at(block as u64 * 4096, buffer).unwrap();
                        assert!(buffer == &content[block * 4096..][..4096], "{block}");
                    }
                });
            }
        });
    }

    #[test]
    fn a_read_past_the_end_is_an_error() {
        let (_file, source) = file_source(&content(2));
        let mut buffer = AlignedBuffer::new(8192, MEMORY_ALIGNMENT);
        for offset in [4096, 8192] {
            assert!(source.read_at(offset, buffer.get(8192)).is_err());
        }
    }

    #[test]
    fn a_read_that_would_never_end_can_be_cancelled() {
        static PIPES: AtomicU64 = AtomicU64::new(0);
        let count = PIPES.fetch_add(1, Ordering::Relaxed);
        let name = format!(r"\\.\pipe\unhoard-test-{}-{count}", std::process::id());
        let wide: Vec<u16> = std::ffi::OsStr::new(&name)
            .encode_wide()
            .chain([0])
            .collect();
        // SAFETY: `wide` is null-terminated and default security takes no pointer.
        let pipe = unsafe {
            let access = PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED;
            CreateNamedPipeW(
                wide.as_ptr(),
                access,
                PIPE_TYPE_BYTE,
                1,
                0,
                0,
                0,
                ptr::null(),
            )
        };
        assert_ne!(pipe, INVALID_HANDLE_VALUE);
        let source = VolumeSource {
            // SAFETY: the call succeeded, so `pipe` is a handle that nothing else owns.
            handle: unsafe { OwnedHandle::from_raw_handle(pipe) },
            volume_id: 0,
            alignment: MEMORY_ALIGNMENT,
        };
        // Connected, and nothing is ever written.
        let _client = OpenOptions::new().write(true).open(&name).unwrap();

        let started = Instant::now();
        thread::scope(|scope| {
            let read = scope.spawn(|| {
                let mut buffer = AlignedBuffer::new(4096, MEMORY_ALIGNMENT);
                source.read_at(0, buffer.get(4096))
            });
            while !read.is_finished() {
                assert!(started.elapsed() < Duration::from_secs(20));
                source.cancel_reads();
                thread::sleep(Duration::from_millis(5));
            }
            let error = read.join().unwrap().unwrap_err();
            assert_eq!(error.raw_os_error(), Some(ERROR_OPERATION_ABORTED as i32));
        });
    }

    #[test]
    fn the_journal_is_asked_for_its_position() {
        // NTFS answers through any file of the volume. A volume without a journal has none.
        let (_file, source) = file_source(&content(1));
        let Some(first) = source.journal_position() else {
            return;
        };
        let second = source.journal_position().unwrap();
        assert_eq!(first.journal_id, second.journal_id);
        assert!(first.journal_id != 0 && first.next_usn >= 0);
        assert!(second.next_usn >= first.next_usn);
    }

    #[test]
    fn a_folder_is_not_a_volume() {
        let folder = tempfile::TempDir::new().unwrap();
        let root = format!("{}\\", folder.path().display());
        let result = open_volume(&root).map(|_| ());
        assert!(
            matches!(result, Err(ScanError::Unsupported(_))),
            "{result:?}"
        );
    }
}
