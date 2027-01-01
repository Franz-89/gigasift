//! A volume in memory, with its file table, records and change journal.

use std::collections::BTreeSet;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gigasift_core::scan::{Progress, ScanOutcome, Scanner};
use gigasift_win::ntfs::journal::Cursor;
use gigasift_win::ntfs::layout::{BlockSource, Geometry};
use gigasift_win::ntfs::reader::VolumeReader;
use gigasift_win::scanner::NtfsScanner;
use gigasift_win::walk::WalkScanner;
use windows_sys::Win32::Foundation::{ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_FILE_RECORD, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL,
};

use crate::record_builder::*;

pub const FILETIME: u64 = (1_000_000_000 + 11_644_473_600) * 10_000_000;
pub const CLUSTER: u64 = 4096;
pub const TOTAL_CLUSTERS: u64 = 4096;
pub const VOLUME_ID: u64 = 0x1234_5678_9ABC_DEF0;
/// Three stretches of 64 records, not in the order they have on the disk.
pub const TABLE: [(u64, u64); 3] = [(4, 16), (900, 16), (300, 16)];
pub const RECORDS: u64 = 192;
/// What Windows answers for a damaged sector.
pub const CRC: i32 = 23;

pub type Hook = Box<dyn Fn(u64) -> io::Result<()> + Send + Sync>;

/// Bytes that the first reads fail to get, the error they give, and how many of them. Without a
/// code the disk gives less than it was asked for.
type BadAtFirst = (Range<u64>, Option<i32>, usize);

/// A volume in memory that refuses what an unbuffered handle would refuse.
pub struct Disk {
    pub bytes: Vec<u8>,
    pub journal: Option<Cursor>,
    /// Told the offset of every read before it is done.
    pub hook: Hook,
    /// Told when the journal and the id of the volume are asked for.
    pub query_hook: Box<dyn Fn(&'static str) + Send + Sync>,
    /// Told every control code before it is answered.
    pub control_hook: Box<dyn Fn(u32) -> io::Result<()> + Send + Sync>,
    /// Bytes that cannot be read, and the error they give.
    pub bad: Vec<(Range<u64>, i32)>,
    pub bad_at_first: Mutex<Vec<BadAtFirst>>,
    /// What the first reads of a place find there instead of `bytes`, and how many of them, as
    /// if it changed during the scan.
    pub before: Mutex<Vec<(u64, Vec<u8>, usize)>>,
    pub failed_reads: AtomicUsize,
    /// "journal" and "read", in the order they were asked for.
    pub asked: Mutex<Vec<&'static str>>,
    pub cancels: AtomicU64,
    /// Journal entries with their positions, in order.
    pub entries: Vec<(i64, Vec<u8>)>,
    /// Entries written only once a record has been read.
    pub late: Mutex<Vec<(i64, Vec<u8>)>>,
    pub first_usn: i64,
    /// Entries handed out by one read of the journal.
    pub page: usize,
    /// Reads of the journal and of single records.
    pub journal_reads: AtomicU64,
    pub record_reads: Mutex<Vec<u64>>,
    /// What reading the journal fails with.
    pub journal_error: Option<u32>,
    /// The journal that takes over once the first question about it has been answered.
    pub replaced_by: Option<Cursor>,
    pub journal_queries: AtomicU64,
    /// The position every read of the journal ends at, without any entry.
    pub stuck_at: Option<i64>,
    /// The answer to the question about the journal.
    pub journal_answer: Option<Vec<u8>>,
    /// (record, bytes handed back, record length stated) of a reply that is not right.
    pub reply: Option<(u64, usize, u32)>,
    /// Records whose read fails, each with the code of the system.
    pub bad_records: Vec<(u64, i32)>,
    /// What every read of a single record fails with.
    pub all_records_fail: Option<i32>,
    /// What the first reads of a record find there, and how many of them, as if it changed
    /// while the volume is read.
    pub early_records: Mutex<Vec<(u64, Vec<u8>, usize)>>,
    /// Told the number of every record that is asked for.
    pub record_hook: Hook,
    /// Asked after that for what is in the record at this moment, if not what `bytes` has.
    pub record_now: Box<dyn Fn(u64) -> Option<Vec<u8>> + Send + Sync>,
    record_len: usize,
    cluster: u64,
    runs: Vec<(u64, u64)>,
}

impl Disk {
    /// Where the journal ends, late entries that have been written included.
    fn next_usn(&self, journal: Cursor) -> i64 {
        let written = self.record_reads.lock().unwrap().is_empty();
        let late = self.late.lock().unwrap();
        let late = late.iter().filter(|_| !written);
        let last = self.entries.iter().chain(late).map(|e| e.0 + 1).max();
        journal.next_usn.max(last.unwrap_or(0))
    }

    fn record_offset(&self, number: u64) -> usize {
        let mut stream = number * self.record_len as u64;
        for &(lcn, clusters) in &self.runs {
            if stream < clusters * self.cluster {
                return (lcn * self.cluster + stream) as usize;
            }
            stream -= clusters * self.cluster;
        }
        panic!("beyond the table");
    }

    /// Like the file system, hands out the nearest record in use at or before `number`, with
    /// the bytes its update sequence had replaced back in place.
    fn file_record(&self, number: u64, output: &mut [u8]) -> usize {
        let records: u64 = self.runs.iter().map(|r| r.1).sum::<u64>() * self.cluster;
        let bitmap = (2000 * self.cluster) as usize;
        let number = (0..=number.min(records / self.record_len as u64 - 1))
            .rev()
            .find(|n| self.bytes[bitmap + (n / 8) as usize] >> (n % 8) & 1 != 0)
            .expect("a record in use");
        let at = self.record_offset(number);
        let record = restored(&self.bytes[at..at + self.record_len]);
        output[..8].copy_from_slice(&number.to_le_bytes());
        output[8..12].copy_from_slice(&(self.record_len as u32).to_le_bytes());
        output[12..12 + self.record_len].copy_from_slice(&record);
        12 + self.record_len
    }
}

impl BlockSource for Disk {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        assert_eq!(offset % 512, 0, "unaligned offset");
        assert_eq!(buf.len() % 512, 0, "unaligned length");
        self.asked.lock().unwrap().push("read");
        (self.hook)(offset)?;
        let end = offset + buf.len() as u64;
        if let Some((_, code)) = self
            .bad
            .iter()
            .find(|(bad, _)| bad.start < end && offset < bad.end)
        {
            self.failed_reads.fetch_add(1, Ordering::Relaxed);
            return Err(io::Error::from_raw_os_error(*code));
        }
        for (bad, code, times) in self.bad_at_first.lock().unwrap().iter_mut() {
            if *times > 0 && bad.start < end && offset < bad.end {
                *times -= 1;
                return Err(match code {
                    Some(code) => io::Error::from_raw_os_error(*code),
                    None => io::ErrorKind::UnexpectedEof.into(),
                });
            }
        }
        let start = offset as usize;
        buf.copy_from_slice(&self.bytes[start..start + buf.len()]);
        for (at, bytes, times) in self.before.lock().unwrap().iter_mut() {
            if *times > 0 && offset <= *at && *at + bytes.len() as u64 <= end {
                *times -= 1;
                buf[(*at - offset) as usize..][..bytes.len()].copy_from_slice(bytes);
            }
        }
        Ok(())
    }
}

impl VolumeReader for Disk {
    fn volume_id(&self) -> u64 {
        (self.query_hook)("volume id");
        VOLUME_ID
    }

    fn journal_position(&self) -> Option<Cursor> {
        self.asked.lock().unwrap().push("journal");
        (self.query_hook)("journal");
        self.journal
    }

    fn cancel_reads(&self) {
        self.cancels.fetch_add(1, Ordering::Relaxed);
    }

    fn for_one_scan(&self) -> Box<dyn VolumeReader + '_> {
        Box::new(Only(self))
    }

    fn control(&self, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        let number = |at: usize| u64::from_le_bytes(input[at..at + 8].try_into().unwrap());
        let windows = |code: u32| io::Error::from_raw_os_error(code as i32);
        (self.control_hook)(code)?;
        if code == FSCTL_GET_NTFS_FILE_RECORD {
            let asked = number(0);
            self.record_reads.lock().unwrap().push(asked);
            self.asked.lock().unwrap().push("record");
            (self.record_hook)(asked)?;
            let code = self.bad_records.iter().find(|bad| bad.0 == asked);
            if let Some(code) = code.map(|bad| bad.1).or(self.all_records_fail) {
                return Err(io::Error::from_raw_os_error(code));
            }
            if let Some(bytes) = (self.record_now)(asked) {
                output[..8].copy_from_slice(&asked.to_le_bytes());
                output[8..12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
                output[12..12 + bytes.len()].copy_from_slice(&restored(&bytes));
                return Ok(12 + bytes.len());
            }
            let mut written = self.file_record(asked, output);
            for (number, bytes, times) in self.early_records.lock().unwrap().iter_mut() {
                if *number == asked && *times > 0 {
                    *times -= 1;
                    output[..8].copy_from_slice(&asked.to_le_bytes());
                    output[8..12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
                    output[12..12 + bytes.len()].copy_from_slice(&restored(bytes));
                    written = 12 + bytes.len();
                }
            }
            if let Some((record, written, stated)) = self.reply
                && record == asked
            {
                output[8..12].copy_from_slice(&stated.to_le_bytes());
                return Ok(written);
            }
            return Ok(written);
        }
        let replaced = self.journal_queries.load(Ordering::Relaxed) > 0;
        let journal = self.replaced_by.filter(|_| replaced).or(self.journal);
        let journal = journal.ok_or_else(|| windows(ERROR_JOURNAL_NOT_ACTIVE))?;
        let next_usn = self.next_usn(journal);
        if code == FSCTL_QUERY_USN_JOURNAL {
            self.asked.lock().unwrap().push("journal");
            self.journal_queries.fetch_add(1, Ordering::Relaxed);
            if let Some(answer) = &self.journal_answer {
                output[..answer.len()].copy_from_slice(answer);
                return Ok(answer.len());
            }
            let fields = [
                journal.journal_id,
                self.first_usn as u64,
                next_usn as u64,
                self.first_usn as u64,
                u64::MAX >> 1,
                1 << 25,
                1 << 20,
            ];
            for (field, out) in fields.iter().zip(output.chunks_mut(8)) {
                out.copy_from_slice(&field.to_le_bytes());
            }
            return Ok(8 * fields.len());
        }
        assert_eq!(code, FSCTL_READ_USN_JOURNAL);
        self.journal_reads.fetch_add(1, Ordering::Relaxed);
        if let Some(error) = self.journal_error {
            return Err(windows(error));
        }
        assert_eq!(number(32), journal.journal_id);
        // Versions 2 and 3 are asked for.
        assert_eq!(input[40..44], [2, 0, 3, 0]);
        if let Some(at) = self.stuck_at {
            output[..8].copy_from_slice(&at.to_le_bytes());
            return Ok(8);
        }
        let start = number(0) as i64;
        if start < self.first_usn {
            return Err(windows(ERROR_JOURNAL_ENTRY_DELETED));
        }
        let mut wanted = self.entries.iter().filter(|e| e.0 >= start);
        let mut at = 8;
        let mut next = next_usn;
        for (usn, entry) in wanted.by_ref().take(self.page) {
            output[at..at + entry.len()].copy_from_slice(entry);
            at += entry.len();
            next = usn + 1;
        }
        if wanted.next().is_none() {
            next = next_usn;
        }
        output[..8].copy_from_slice(&next.to_le_bytes());
        Ok(at)
    }
}

/// A record with the bytes its update sequence had replaced back in place.
fn restored(on_disk: &[u8]) -> Vec<u8> {
    let mut record = on_disk.to_vec();
    if record.starts_with(b"FILE") {
        let usa = usize::from(u16::from_le_bytes([record[4], record[5]]));
        for block in 1..=record.len() / 512 {
            let saved = usa + 2 * block;
            if saved + 2 <= record.len() {
                record.copy_within(saved..saved + 2, block * 512 - 2);
            }
        }
    }
    record
}

/// A volume that a single scan reads, which so has it for itself.
pub struct Only<'a>(pub &'a dyn VolumeReader);

impl BlockSource for Only<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

impl VolumeReader for Only<'_> {
    fn volume_id(&self) -> u64 {
        self.0.volume_id()
    }

    fn journal_position(&self) -> Option<Cursor> {
        self.0.journal_position()
    }

    fn cancel_reads(&self) {
        self.0.cancel_reads();
    }

    fn for_one_scan(&self) -> Box<dyn VolumeReader + '_> {
        Box::new(Only(self.0))
    }

    fn control(&self, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        self.0.control(code, input, output)
    }
}

pub struct TestVolume {
    pub disk: Disk,
    pub geometry: Geometry,
    pub runs: Vec<(u64, u64)>,
    pub in_use: BTreeSet<u64>,
}

pub fn root() -> u64 {
    reference(5, 5)
}

pub fn named(parent: u64, name: &str) -> RecordBuilder {
    RecordBuilder::new()
        .standard_information(FILETIME, 0)
        .file_name(parent, name, WIN32)
}

impl TestVolume {
    /// Holds `$MFT` and the root, which every volume has.
    pub fn new() -> Self {
        Self::with_layout(1024, CLUSTER, &TABLE, RECORDS)
    }

    pub fn with_layout(record: usize, cluster: u64, runs: &[(u64, u64)], records: u64) -> Self {
        let mut volume = Self {
            disk: Disk {
                bytes: vec![0; (TOTAL_CLUSTERS * cluster) as usize],
                journal: Some(Cursor {
                    journal_id: 77,
                    next_usn: 4_096,
                }),
                hook: Box::new(|_| Ok(())),
                asked: Mutex::new(Vec::new()),
                cancels: AtomicU64::new(0),
                entries: Vec::new(),
                late: Mutex::new(Vec::new()),
                first_usn: 0,
                page: usize::MAX,
                journal_reads: AtomicU64::new(0),
                record_reads: Mutex::new(Vec::new()),
                journal_error: None,
                replaced_by: None,
                journal_queries: AtomicU64::new(0),
                stuck_at: None,
                journal_answer: None,
                reply: None,
                bad_records: Vec::new(),
                all_records_fail: None,
                early_records: Mutex::default(),
                query_hook: Box::new(|_| ()),
                control_hook: Box::new(|_| Ok(())),
                bad: Vec::new(),
                bad_at_first: Mutex::default(),
                before: Mutex::default(),
                failed_reads: AtomicUsize::new(0),
                record_hook: Box::new(|_| Ok(())),
                record_now: Box::new(|_| None),
                record_len: record,
                cluster,
                runs: runs.to_vec(),
            },
            geometry: Geometry {
                bytes_per_cluster: cluster as u32,
                bytes_per_record: record as u32,
                bytes_per_sector: 512,
                mft_start_lcn: runs[0].0,
                mft_valid_len: records * record as u64,
                total_clusters: TOTAL_CLUSTERS,
            },
            runs: runs.to_vec(),
            in_use: BTreeSet::new(),
        };
        let extent = |runs: &[(u64, u64)], real: u64| {
            let clusters: u64 = runs.iter().map(|run| run.1).sum();
            let runs: Vec<_> = runs.iter().map(|&(lcn, n)| (Some(lcn), n)).collect();
            NonResident {
                last_vcn: clusters - 1,
                allocated: clusters * cluster,
                real,
                runs: encode_runs(&runs),
                ..NonResident::default()
            }
        };
        let table = extent(runs, records * record as u64);
        volume.put(
            0,
            RecordBuilder::with_size(record)
                .standard_information(FILETIME, 6)
                .file_name(root(), "$MFT", WIN32_AND_DOS)
                .non_resident(DATA, "", table)
                .non_resident(BITMAP, "", extent(&[(2000, 1)], records.div_ceil(8))),
        );
        volume.put(
            5,
            RecordBuilder::with_size(record)
                .sequence(5)
                .directory()
                .standard_information(FILETIME, 6)
                .file_name(root(), ".", WIN32_AND_DOS),
        );
        volume
    }

    pub fn put(&mut self, number: u64, record: RecordBuilder) {
        self.write(number, &record.build());
        self.set_in_use(number);
    }

    pub fn set_in_use(&mut self, number: u64) {
        self.in_use.insert(number);
        let at = 2000 * u64::from(self.geometry.bytes_per_cluster) + number / 8;
        self.disk.bytes[at as usize] |= 1 << (number % 8);
    }

    pub fn write(&mut self, number: u64, bytes: &[u8]) {
        for (i, sector) in bytes.chunks(512).enumerate() {
            let at = number * bytes.len() as u64 + i as u64 * 512;
            let at = self.offset(at) as usize;
            self.disk.bytes[at..at + 512].copy_from_slice(sector);
        }
    }

    /// Has the first `times` reads of a record find `bytes` in its place.
    pub fn put_before(&mut self, number: u64, bytes: Vec<u8>, times: usize) {
        let at = self.offset(number * bytes.len() as u64);
        self.disk.before.get_mut().unwrap().push((at, bytes, times));
    }

    /// Damages one sector of a record.
    pub fn damage(&mut self, number: u64, sector: u64) {
        let record = u64::from(self.geometry.bytes_per_record);
        let at = self.offset(number * record + sector * 512);
        self.disk.bad.push((at..at + 512, CRC));
    }

    /// Has the first `times` reads that touch a record fail.
    pub fn damage_at_first(&mut self, number: u64, code: Option<i32>, times: usize) {
        let record = u64::from(self.geometry.bytes_per_record);
        let at = self.offset(number * record);
        let bad = self.disk.bad_at_first.get_mut().unwrap();
        bad.push((at..at + 512, code, times));
    }

    /// Where a byte of the table is on the disk.
    pub fn offset(&self, stream: u64) -> u64 {
        let cluster = u64::from(self.geometry.bytes_per_cluster);
        let mut start = 0;
        for &(lcn, clusters) in &self.runs {
            if stream < start + clusters * cluster {
                return lcn * cluster + (stream - start);
            }
            start += clusters * cluster;
        }
        panic!("beyond the table");
    }

    pub fn scanner(self, fallback: Option<WalkScanner>) -> (NtfsScanner, Arc<Disk>) {
        let disk = Arc::new(self.disk);
        let scanner = NtfsScanner::with_source(
            "T:\\",
            Arc::clone(&disk) as Arc<dyn VolumeReader>,
            self.geometry,
            fallback,
        );
        (scanner, disk)
    }

    pub fn scan(self) -> ScanOutcome {
        self.scanner(None).0.scan(&Progress::default()).unwrap()
    }
}

pub fn named_list_entry(kind: u32, name: &str, reference: u64) -> Vec<u8> {
    let name = utf16(name);
    let mut entry = list_entry(kind, 0, reference);
    entry[6] = name.len() as u8;
    entry.truncate(0x1A);
    entry.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
    entry.resize(entry.len().next_multiple_of(8), 0);
    let length = entry.len() as u16;
    put16(&mut entry, 4, length);
    entry
}

pub fn list_entry(kind: u32, start_vcn: u64, reference: u64) -> Vec<u8> {
    let mut entry = vec![0; 0x20];
    put32(&mut entry, 0, kind);
    put16(&mut entry, 4, 0x20);
    entry[7] = 0x1A;
    put64(&mut entry, 0x08, start_vcn);
    put64(&mut entry, 0x10, reference);
    entry
}

/// A file whose base is record `base` and whose names and size are in two others.
pub fn put_spread_file(volume: &mut TestVolume, base: u64, extensions: [u64; 2]) {
    let own = reference(base, 7);
    let [names, sizes] = extensions;
    let list = [
        list_entry(STANDARD_INFORMATION, 0, own),
        list_entry(FILE_NAME, 0, own),
        list_entry(FILE_NAME, 0, reference(names, 2)),
        list_entry(FILE_NAME, 0, reference(names, 2)),
        list_entry(DATA, 0, reference(sizes, 4)),
        named_list_entry(DATA, "extra", reference(names, 2)),
    ]
    .concat();
    volume.put(
        base,
        RecordBuilder::new()
            .sequence(7)
            .standard_information(FILETIME, 0)
            .resident(ATTRIBUTE_LIST, "", &list)
            .file_name(root(), "one", WIN32),
    );
    volume.put(
        names,
        RecordBuilder::new()
            .sequence(2)
            .base(own)
            .file_name(root(), "two", WIN32)
            .file_name(root(), "three", WIN32)
            .non_resident(DATA, "extra", NonResident::plain(1, 9)),
    );
    volume.put(
        sizes,
        RecordBuilder::new().sequence(4).base(own).non_resident(
            DATA,
            "",
            NonResident::with_holes(COMPRESSED, 32, 4, 70_000),
        ),
    );
}
