//! Reading the index of files from the volume and turning it into a tree.
//!
//! A few threads each read a chunk of the index and interpret it, while the calling thread
//! collects what they found. The disk is the bottleneck: as long as more threads wait for it
//! than interpret records, it always has the next read at hand.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem;
use std::ops::Range;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use unhoard_core::record::Flags;
use unhoard_core::scan::{Progress, ScanError};
use unhoard_core::tree::{Tree, TreeBuilder};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER, ERROR_IO_PENDING,
    ERROR_NOT_A_REPARSE_POINT, ERROR_NOT_SUPPORTED, ERROR_UNRECOGNIZED_VOLUME, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED, ReadFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, CancelSynchronousIo, DeviceIoControl, GetOverlappedResult, OVERLAPPED,
    OVERLAPPED_0, OVERLAPPED_0_0,
};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_QUERY_USN_JOURNAL, NTFS_VOLUME_DATA_BUFFER,
    USN_JOURNAL_DATA_V0,
};
use windows_sys::Win32::System::Threading::CreateEventW;

use super::collect::{Batch, Collector, Failures, check};
use super::journal::Cursor;
use super::layout::{BlockSource, Geometry, MftLayout, ReadPlan, load_layout, plan_reads_with_gap};
use super::record::parse_record;
use crate::volume::{QuietErrors, is_substituted, volume_name};

const ROOT_RECORD: u64 = 5;
/// A failed read is tried again in pieces of this size, and those that fail too in the smallest
/// ones. Halving would need more failed reads to find a bad sector, and each can take seconds.
const RETRY_LEN: usize = 64 * 1024;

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

    /// The same volume for one scan alone: cancelling its reads leaves those of others in peace.
    /// `None` if the volume serves only one scan at a time.
    fn for_one_scan(&self) -> Option<Box<dyn VolumeReader + '_>> {
        None
    }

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
    operations: Operations,
}

/// Opens the volume mounted at `root`, a drive or a folder.
///
/// [`ScanError::Unsupported`] and [`ScanError::AccessDenied`] mean that its index cannot be used
/// here. Any other failure is [`ScanError::Io`] with the error of the system.
pub fn open_volume(root: &str) -> Result<(VolumeSource, Geometry), ScanError> {
    let source = open_device(root)?;
    let (volume_id, geometry) = source.describe()?;
    Ok((source.described(volume_id, &geometry), geometry))
}

/// [`open_volume`], as far as the system allows to be cancelled.
pub(crate) fn open_volume_for(
    root: &str,
    progress: &Progress,
) -> Result<(VolumeSource, Geometry), ScanError> {
    check(progress)?;
    let source = open_device_for(root, progress)?;
    let (volume_id, geometry) = cancellable(&source, progress, || source.describe())?;
    Ok((source.described(volume_id, &geometry), geometry))
}

fn open_device(root: &str) -> Result<VolumeSource, ScanError> {
    let device = volume_name(root).map_err(|error| {
        // A folder, or a drive that stands for a folder of another volume.
        let not_a_volume = [
            ERROR_NOT_A_REPARSE_POINT,
            ERROR_INVALID_PARAMETER,
            ERROR_INVALID_NAME,
            ERROR_INVALID_FUNCTION,
            ERROR_NOT_SUPPORTED,
        ];
        if is_one_of(&error, &not_a_volume) || is_substituted(root) {
            ScanError::Unsupported(format!("{root} is not the root of a volume"))
        } else {
            ScanError::Io(error)
        }
    })?;
    VolumeSource::open(device.trim_end_matches('\\')).map_err(|error| {
        if error.kind() == io::ErrorKind::PermissionDenied {
            ScanError::AccessDenied
        } else {
            ScanError::Io(error)
        }
    })
}

/// Opening waits for the device, and is no operation of a handle that could be cancelled: it
/// takes the thread that does it.
fn open_device_for(root: &str, progress: &Progress) -> Result<VolumeSource, ScanError> {
    let (sender, ended) = mpsc::sync_channel::<()>(0);
    let root = root.to_string();
    let opener = thread::Builder::new()
        .spawn(move || {
            // Dropped when the work ends, however it ends.
            let _sender = sender;
            let _quiet = QuietErrors::new();
            open_device(&root)
        })
        .map_err(ScanError::Io)?;
    watch(&ended, progress, || {
        // With nothing to cancel it fails, and the next turn tries again.
        // SAFETY: the handle of the thread stays open until it is joined.
        unsafe { CancelSynchronousIo(opener.as_raw_handle()) };
    });
    let result = opener.join().unwrap_or_else(|_| Err(thread_failed()));
    check(progress)?;
    result
}

fn is_one_of(error: &io::Error, codes: &[u32]) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| codes.contains(&(code as u32)))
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
            operations: Operations::default(),
        })
    }

    /// Asks for the id and the geometry of the volume.
    fn describe(&self) -> Result<(u64, Geometry), ScanError> {
        let data: NTFS_VOLUME_DATA_BUFFER = self
            .query(&self.operations, FSCTL_GET_NTFS_VOLUME_DATA)
            .map_err(|error| {
                if is_one_of(&error, &NOT_NTFS) {
                    ScanError::Unsupported("this is not an NTFS volume".to_string())
                } else {
                    ScanError::Io(error)
                }
            })?;
        let positive = |value: i64| {
            u64::try_from(value).map_err(|_| {
                ScanError::Unsupported("the volume states a negative size".to_string())
            })
        };
        let geometry = Geometry {
            bytes_per_cluster: data.BytesPerCluster,
            bytes_per_record: data.BytesPerFileRecordSegment,
            bytes_per_sector: data.BytesPerSector,
            mft_start_lcn: positive(data.MftStartLcn)?,
            mft_valid_len: positive(data.MftValidDataLength)?,
            total_clusters: positive(data.TotalClusters)?,
        };
        Ok((data.VolumeSerialNumber as u64, geometry))
    }

    fn described(mut self, volume_id: u64, geometry: &Geometry) -> Self {
        self.volume_id = volume_id;
        self.alignment = memory_alignment(geometry);
        self
    }

    /// Asks the file system a question without parameters.
    fn query<T: VolumeAnswer>(&self, operations: &Operations, code: u32) -> io::Result<T> {
        let mut answer = T::default();
        let size = mem::size_of::<T>();
        let written = self.wait_for(operations, 0, |handle, state| {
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
    /// of bytes transferred. Until then it is one of `operations`.
    fn wait_for(
        &self,
        operations: &Operations,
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
        // Dropped before the state is, and before the operation is left to itself.
        let _running = operations.add(state);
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

    fn control_on(
        &self,
        operations: &Operations,
        code: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> io::Result<usize> {
        let in_len = u32::try_from(input.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let out_len = u32::try_from(output.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let (input, output) = (in_buffer(input), out_buffer(output));
        self.wait_for(operations, 0, |handle, state| {
            // SAFETY: `input` is readable and `output` writable for the lengths given, or null
            // for a length of zero, and they, like `state`, outlive the call: `wait_for`
            // returns only when it has ended.
            unsafe {
                DeviceIoControl(
                    handle,
                    code,
                    input,
                    in_len,
                    output,
                    out_len,
                    ptr::null_mut(),
                    state,
                )
            }
        })
    }

    fn journal(&self, operations: &Operations) -> Option<Cursor> {
        let journal: USN_JOURNAL_DATA_V0 = self.query(operations, FSCTL_QUERY_USN_JOURNAL).ok()?;
        Some(Cursor {
            journal_id: journal.UsnJournalID,
            next_usn: journal.NextUsn,
        })
    }

    fn read(&self, operations: &Operations, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if buf.as_ptr().addr().is_multiple_of(self.alignment) {
            return self.read_aligned(operations, offset, buf);
        }
        let mut aligned = AlignedBuffer::new(buf.len(), self.alignment);
        self.read_aligned(operations, offset, aligned.get(buf.len()))?;
        buf.copy_from_slice(aligned.get(buf.len()));
        Ok(())
    }

    fn read_aligned(&self, operations: &Operations, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let length = u32::try_from(buf.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let read = self.wait_for(operations, offset, |handle, state| {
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

/// Operations in progress on a handle, by the addresses of their states.
#[derive(Default)]
struct Operations(Mutex<Vec<usize>>);

impl Operations {
    fn add(&self, state: *mut OVERLAPPED) -> Running<'_> {
        self.lock().push(state.addr());
        Running(self, state.addr())
    }

    fn cancel(&self, handle: HANDLE) {
        for &state in self.lock().iter() {
            // One that has not begun or has just ended is not found, which does no harm.
            // SAFETY: the handle is open. The state is only compared with those of the
            // operations in progress, and is still there: it leaves the list before it ends,
            // which the lock puts off.
            unsafe { CancelIoEx(handle, ptr::without_provenance(state)) };
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Takes an operation off the list when it is dropped.
struct Running<'a>(&'a Operations, usize);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.lock().retain(|&state| state != self.1);
    }
}

impl BlockSource for VolumeSource {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read(&self.operations, offset, buf)
    }
}

impl VolumeReader for VolumeSource {
    fn volume_id(&self) -> u64 {
        self.volume_id
    }

    fn journal_position(&self) -> Option<Cursor> {
        self.journal(&self.operations)
    }

    fn cancel_reads(&self) {
        self.operations.cancel(self.handle.as_raw_handle());
    }

    fn for_one_scan(&self) -> Option<Box<dyn VolumeReader + '_>> {
        Some(Box::new(OneScan {
            volume: self,
            operations: Operations::default(),
        }))
    }

    fn control(&self, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        self.control_on(&self.operations, code, input, output)
    }
}

/// Windows wants a null pointer for a buffer of no length, which an empty slice does not give.
fn in_buffer(bytes: &[u8]) -> *const c_void {
    if bytes.is_empty() {
        ptr::null()
    } else {
        bytes.as_ptr().cast()
    }
}

fn out_buffer(bytes: &mut [u8]) -> *mut c_void {
    if bytes.is_empty() {
        ptr::null_mut()
    } else {
        bytes.as_mut_ptr().cast()
    }
}

/// A volume that others may be reading too.
struct OneScan<'a> {
    volume: &'a VolumeSource,
    operations: Operations,
}

impl BlockSource for OneScan<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.volume.read(&self.operations, offset, buf)
    }
}

impl VolumeReader for OneScan<'_> {
    fn volume_id(&self) -> u64 {
        self.volume.volume_id
    }

    fn journal_position(&self) -> Option<Cursor> {
        self.volume.journal(&self.operations)
    }

    fn cancel_reads(&self) {
        self.operations.cancel(self.volume.handle.as_raw_handle());
    }

    fn control(&self, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        self.volume
            .control_on(&self.operations, code, input, output)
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

/// Builds the tree of a volume from its index. Returns with it the number of records that could
/// not be made sense of. What makes the index unusable is found before anything else is read and
/// is [`ScanError::Unsupported`].
pub(crate) fn read_index(
    source: &dyn VolumeReader,
    geometry: &Geometry,
    root_name: &[u8],
    pace: Pace,
    progress: &Progress,
) -> Result<(Tree, u64), ScanError> {
    let Planned { layout, root, plan } = planned(source, geometry, pace, progress)?;
    let failures = Failures::default();
    let mut collector = Collector::new(TreeBuilder::new(root, root_name), geometry);
    Reading {
        source,
        geometry,
        in_use: &layout.in_use,
        plan: &plan,
        progress,
        failures: &failures,
        next: AtomicUsize::new(0),
        stopped: AtomicBool::new(false),
        interpret: true,
    }
    .run(pace.reads.max(1), |batch| collector.add(batch))?;
    drop(plan);
    cancellable(source, progress, || {
        collector.finish(source, geometry, &layout, &failures, progress)
    })
}

/// Makes the reads of [`read_index`] and nothing of what they return: what the disk alone
/// costs, to measure a scan against.
pub(crate) fn read_index_only(
    source: &dyn VolumeReader,
    geometry: &Geometry,
    pace: Pace,
    progress: &Progress,
) -> Result<(), ScanError> {
    let Planned { layout, plan, .. } = planned(source, geometry, pace, progress)?;
    Reading {
        source,
        geometry,
        in_use: &layout.in_use,
        plan: &plan,
        progress,
        failures: &Failures::default(),
        next: AtomicUsize::new(0),
        stopped: AtomicBool::new(false),
        interpret: false,
    }
    .run(pace.reads.max(1), |_| ())
}

/// What is to be read, found out from the volume.
struct Planned {
    layout: MftLayout,
    /// The reference of the root folder.
    root: u64,
    plan: ReadPlan,
}

fn planned(
    source: &dyn VolumeReader,
    geometry: &Geometry,
    pace: Pace,
    progress: &Progress,
) -> Result<Planned, ScanError> {
    let (layout, root) = cancellable(source, progress, || {
        let layout = load_layout(source, geometry)?;
        let root = root_reference(source, geometry, &layout)?;
        Ok((layout, root))
    })?;
    let plan = plan_reads_with_gap(&layout, geometry, pace.max_gap_len);
    let split_records = plan.split.len() as u64 * u64::from(geometry.bytes_per_record);
    let chunks: u64 = plan.chunks.iter().map(|c| c.byte_len(geometry)).sum();
    progress.set_bytes_total(chunks + split_records);
    Ok(Planned { layout, root, plan })
}

/// Does what reads from `source` on another thread, so that this one can cancel the reads.
pub(crate) fn cancellable<T: Send>(
    source: &dyn VolumeReader,
    progress: &Progress,
    work: impl FnOnce() -> Result<T, ScanError> + Send,
) -> Result<T, ScanError> {
    thread::scope(|scope| {
        let (sender, ended) = mpsc::sync_channel::<()>(0);
        let worker = thread::Builder::new()
            .spawn_scoped(scope, move || {
                // Dropped when the work ends, however it ends.
                let _sender = sender;
                let _quiet = QuietErrors::new();
                work()
            })
            .map_err(ScanError::Io)?;
        watch(&ended, progress, || source.cancel_reads());
        let result = worker.join().unwrap_or_else(|_| Err(thread_failed()));
        // What a cancelled read has to say is not the cause.
        check(progress)?;
        result
    })
}

/// Waits until the other side of `ended` is gone, calling `cancel` again and again once the scan
/// is cancelled: there may be a next operation after the one it has ended.
pub(super) fn watch(ended: &Receiver<()>, progress: &Progress, cancel: impl Fn()) {
    while ended.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout) {
        if progress.is_cancelled() {
            cancel();
        }
    }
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

struct Reading<'a> {
    source: &'a dyn VolumeReader,
    geometry: &'a Geometry,
    in_use: &'a [u8],
    plan: &'a ReadPlan,
    progress: &'a Progress,
    failures: &'a Failures,
    /// The next part of the plan to read: its chunks, then its split records.
    next: AtomicUsize,
    stopped: AtomicBool,
    /// Off if only the reads are wanted.
    interpret: bool,
}

impl Reading<'_> {
    /// Reads the whole plan on `threads` threads and hands over what they find. When it returns,
    /// they have all ended, whichever side has failed.
    fn run(&self, threads: usize, mut collect: impl FnMut(Batch)) -> Result<(), ScanError> {
        thread::scope(|scope| {
            // Bounded, so that records do not pile up if collecting them is the slow part.
            let (sender, receiver) = mpsc::sync_channel(threads);
            let mut started = 0;
            let mut not_started = None;
            for _ in 0..threads {
                let sender = sender.clone();
                match thread::Builder::new().spawn_scoped(scope, move || self.work(&sender)) {
                    Ok(_) => started += 1,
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
                    Ok(Ok(batch)) if failure.is_none() => {
                        // Unwinding from here would wait for reads that nobody cancels.
                        if catch_unwind(AssertUnwindSafe(|| collect(batch))).is_err() {
                            failure = Some(thread_failed());
                        }
                    }
                    // The first failure is the cause; the others are reads it cancelled.
                    Ok(Err(error)) if failure.is_none() => failure = Some(error),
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
            if let (Some(error), 0) = (not_started, started) {
                failure = Some(ScanError::Io(error));
            }
            failure.map_or(Ok(()), Err)
        })
    }

    fn work(&self, sender: &SyncSender<Result<Batch, ScanError>>) {
        // A panic is told like any failure: the other threads may be in reads that end only
        // when they are cancelled.
        let ended = catch_unwind(AssertUnwindSafe(|| self.read_parts(sender)));
        if let Err(error) = ended.unwrap_or_else(|_| Err(thread_failed())) {
            self.stopped.store(true, Ordering::Relaxed);
            // The other side listens until every thread has ended.
            let _ = sender.send(Err(error));
        }
    }

    fn read_parts(&self, sender: &SyncSender<Result<Batch, ScanError>>) -> Result<(), ScanError> {
        let _quiet = QuietErrors::new();
        let chunks = self.plan.chunks.iter().map(|c| c.byte_len(self.geometry));
        // Chunks have a limit, so no plan makes this large.
        let largest = chunks.max().unwrap_or(0) as usize;
        let largest = largest.max(self.geometry.bytes_per_record as usize);
        let mut buffer = AlignedBuffer::new(largest, memory_alignment(self.geometry));
        while !self.stopped.load(Ordering::Relaxed) {
            let part = self.next.fetch_add(1, Ordering::Relaxed);
            let batch = self.read_part(part, &mut buffer).map_err(ScanError::Io)?;
            let Some(batch) = batch else { break };
            self.progress.add_items(batch.names() as u64);
            if sender.send(Ok(batch)).is_err() {
                break;
            }
        }
        Ok(())
    }

    /// Reads one part of the plan and interprets its records; `None` past the last part.
    fn read_part(&self, part: usize, buffer: &mut AlignedBuffer) -> io::Result<Option<Batch>> {
        let record_len = self.geometry.bytes_per_record as usize;
        let mut batch = Batch::default();
        if let Some(chunk) = self.plan.chunks.get(part) {
            let bytes = buffer.get(chunk.byte_len(self.geometry) as usize);
            let left_out = self.read_around(chunk.disk_offset, bytes, chunk.first_record)?;
            self.progress.add_bytes(bytes.len() as u64);
            if !self.interpret {
                return Ok(Some(batch));
            }
            // What follows the records only fills the sector.
            let records = bytes[..chunk.records as usize * record_len].chunks_exact_mut(record_len);
            let mut left_out = left_out.iter().peekable();
            for (index, record) in records.enumerate() {
                let number = chunk.first_record + index as u64;
                let in_use = is_in_use(self.in_use, number);
                let at = index * record_len;
                while left_out.next_if(|range| range.end <= at).is_some() {}
                if left_out.peek().is_some_and(|range| range.start <= at) {
                    batch.unreadable += u64::from(in_use);
                } else {
                    batch.add(record, number, in_use);
                }
            }
            return Ok(Some(batch));
        }
        let Some(record) = self.plan.split.get(part - self.plan.chunks.len()) else {
            return Ok(None);
        };
        let bytes = buffer.get(record_len);
        let mut rest = &mut bytes[..];
        self.progress.add_bytes(record_len as u64);
        for extent in &record.parts {
            let (piece, after) = rest.split_at_mut(extent.len as usize);
            if let Err(error) = self.source.read_at(extent.disk_offset, piece) {
                // Without one of its parts the record is of no use, whatever the others hold.
                self.failures.note(error)?;
                batch.unreadable = 1;
                return Ok(Some(batch));
            }
            rest = after;
        }
        if self.interpret {
            batch.add(bytes, record.record, true);
        }
        Ok(Some(batch))
    }

    /// Fills `bytes` with the records from `first` on. If the disk cannot read them all it finds
    /// out which, and returns the ranges that have not been filled: they are damaged, or hold no
    /// record in use. An error means that there is no point in going on.
    fn read_around(
        &self,
        offset: u64,
        bytes: &mut [u8],
        first: u64,
    ) -> io::Result<Vec<Range<usize>>> {
        let Err(error) = self.source.read_at(offset, bytes) else {
            return Ok(Vec::new());
        };
        self.failures.note(error)?;

        let record_len = self.geometry.bytes_per_record as usize;
        let smallest = record_len.max(self.geometry.bytes_per_sector as usize);
        let wanted = |range: &Range<usize>| {
            let mut records = range.start / record_len..range.end.div_ceil(record_len);
            records.any(|index| is_in_use(self.in_use, first + index as u64))
        };
        let mut left_out = Vec::new();
        let mut pieces = vec![(0..bytes.len(), RETRY_LEN.max(smallest))];
        // No use in reading the same again.
        if bytes.len() <= RETRY_LEN {
            pieces[0].1 = smallest;
        }
        while let Some((range, size)) = pieces.pop() {
            for start in range.clone().step_by(size) {
                let piece = start..range.end.min(start + size);
                if !wanted(&piece) {
                    left_out.push(piece);
                    continue;
                }
                if self.stopped.load(Ordering::Relaxed) || self.progress.is_cancelled() {
                    // Someone else has the reason.
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let at = offset + piece.start as u64;
                if let Err(error) = self.source.read_at(at, &mut bytes[piece.clone()]) {
                    self.failures.note(error)?;
                    if size > smallest {
                        pieces.push((piece, smallest));
                    } else {
                        left_out.push(piece);
                    }
                }
            }
        }
        left_out.sort_unstable_by_key(|range| range.start);
        Ok(left_out)
    }
}

/// A record beyond the bitmap counts as in use.
fn is_in_use(bitmap: &[u8], number: u64) -> bool {
    bitmap
        .get((number / 8) as usize)
        .is_none_or(|bits| bits >> (number % 8) & 1 != 0)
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

    use super::super::layout::ReadChunk;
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

    /// A volume of which no read ever ends by itself, until the other end of the pipe is closed.
    fn silent_source() -> (VolumeSource, File) {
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
            operations: Operations::default(),
        };
        let client = OpenOptions::new().write(true).open(&name).unwrap();
        (source, client)
    }

    fn read_one(source: &dyn VolumeReader) -> Option<i32> {
        let mut buffer = AlignedBuffer::new(4096, MEMORY_ALIGNMENT);
        let result = source.read_at(0, buffer.get(4096));
        result.unwrap_err().raw_os_error()
    }

    /// Whether `done` comes true in time, calling `again` until it does.
    fn in_time(done: impl Fn() -> bool, again: impl Fn()) -> bool {
        let started = Instant::now();
        while !done() {
            if started.elapsed() > Duration::from_secs(10) {
                return false;
            }
            again();
            thread::sleep(Duration::from_millis(5));
        }
        true
    }

    #[test]
    fn a_read_that_would_never_end_can_be_cancelled() {
        let (source, client) = silent_source();
        thread::scope(|scope| {
            let read = scope.spawn(|| read_one(&source));
            let ended = in_time(|| read.is_finished(), || source.cancel_reads());
            // Ends the read in any case: a failure must not leave the test waiting.
            drop(client);
            let error = read.join().unwrap();
            assert!(ended, "the read was not cancelled");
            assert_eq!(error, Some(ERROR_OPERATION_ABORTED as i32));
        });
        assert!(source.operations.lock().is_empty());
    }

    #[test]
    fn cancelling_one_scan_leaves_the_others_alone() {
        let (source, client) = silent_source();
        let (one, other) = (
            source.for_one_scan().unwrap(),
            source.for_one_scan().unwrap(),
        );
        thread::scope(|scope| {
            let cancelled = scope.spawn(|| read_one(&*one));
            let left_alone = scope.spawn(|| read_one(&*other));
            let ended = in_time(|| cancelled.is_finished(), || one.cancel_reads());
            for _ in 0..20 {
                one.cancel_reads();
                thread::sleep(Duration::from_millis(5));
            }
            let still_reading = !left_alone.is_finished();
            drop(client);
            let errors = (cancelled.join().unwrap(), left_alone.join().unwrap());
            assert!(ended && still_reading, "{ended} {still_reading}");
            assert_eq!(errors.0, Some(ERROR_OPERATION_ABORTED as i32));
            // The pipe was closed.
            assert_ne!(errors.1, Some(ERROR_OPERATION_ABORTED as i32));
        });
    }

    /// Reads end at once up to the second one, which ends only when it is cancelled.
    struct Stuck {
        reads: AtomicUsize,
        cancelled: AtomicBool,
    }

    impl BlockSource for Stuck {
        fn read_at(&self, _: u64, buf: &mut [u8]) -> io::Result<()> {
            buf.fill(0);
            if self.reads.fetch_add(1, Ordering::Relaxed) > 0
                && !in_time(|| self.cancelled.load(Ordering::Relaxed), || ())
            {
                return Err(io::ErrorKind::TimedOut.into());
            }
            Ok(())
        }
    }

    impl VolumeReader for Stuck {
        fn volume_id(&self) -> u64 {
            0
        }

        fn journal_position(&self) -> Option<Cursor> {
            None
        }

        fn cancel_reads(&self) {
            self.cancelled.store(true, Ordering::Relaxed);
        }
    }

    /// A disk full of ones with a damaged sector.
    struct Scratched {
        bad: u64,
        failed: AtomicUsize,
    }

    impl BlockSource for Scratched {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            if (offset..offset + buf.len() as u64).contains(&self.bad) {
                self.failed.fetch_add(1, Ordering::Relaxed);
                return Err(io::Error::from_raw_os_error(23));
            }
            buf.fill(1);
            Ok(())
        }
    }

    impl VolumeReader for Scratched {
        fn volume_id(&self) -> u64 {
            0
        }

        fn journal_position(&self) -> Option<Cursor> {
            None
        }

        fn cancel_reads(&self) {}
    }

    #[test]
    fn what_a_failed_read_leaves_out_is_told() {
        let geometry = Geometry {
            bytes_per_cluster: 4096,
            bytes_per_record: 1024,
            bytes_per_sector: 512,
            mft_start_lcn: 0,
            mft_valid_len: 4 << 20,
            total_clusters: 1024,
        };
        // Records in use, those read, the one with the damage, and the failed reads it takes.
        let few: &[u8] = &[0b0010_0101];
        for (in_use, records, bad, free, failed) in [
            (few, 8, 5, vec![1, 3, 4, 6, 7], 2),
            (&[0xFF; 512][..], 4096, 3000, vec![], 3),
        ] {
            let source = Scratched {
                bad: bad * 1024 + 700,
                failed: AtomicUsize::new(0),
            };
            let reading = Reading {
                source: &source,
                geometry: &geometry,
                in_use,
                plan: &ReadPlan::default(),
                progress: &Progress::default(),
                failures: &Failures::default(),
                next: AtomicUsize::new(0),
                stopped: AtomicBool::new(false),
                interpret: true,
            };
            // What an earlier read has left behind must not pass for records.
            let mut bytes = vec![9; records * 1024];
            let left_out = reading.read_around(0, &mut bytes, 0).unwrap();
            let mut expected = free;
            expected.push(bad as usize);
            expected.sort_unstable();
            let expected: Vec<_> = expected.iter().map(|n| n * 1024..(n + 1) * 1024).collect();
            assert_eq!(left_out, expected);
            assert_eq!(source.failed.load(Ordering::Relaxed), failed);
            for (at, &byte) in bytes.iter().enumerate() {
                let told = left_out.iter().any(|range| range.contains(&at));
                assert!(told || byte == 1, "{at}");
            }
        }
    }

    #[test]
    fn a_panic_while_collecting_ends_the_reads() {
        let source = Stuck {
            reads: AtomicUsize::new(0),
            cancelled: AtomicBool::new(false),
        };
        let geometry = Geometry {
            bytes_per_cluster: 4096,
            bytes_per_record: 1024,
            bytes_per_sector: 512,
            mft_start_lcn: 0,
            mft_valid_len: 64 * 1024,
            total_clusters: 16,
        };
        let chunk = |first_record| ReadChunk {
            disk_offset: first_record * 1024,
            first_record,
            records: 4,
        };
        let plan = ReadPlan {
            chunks: (0..64).step_by(4).map(chunk).collect(),
            split: Vec::new(),
        };
        let started = Instant::now();
        let result = Reading {
            source: &source,
            geometry: &geometry,
            in_use: &[0; 8],
            plan: &plan,
            progress: &Progress::default(),
            failures: &Failures::default(),
            next: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
            interpret: true,
        }
        .run(2, |_| panic!("on purpose"));
        assert!(matches!(result, Err(ScanError::Io(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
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
