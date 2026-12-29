//! The command line.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use serde_json::{Value, json};
use unhoard_core::scan::{FullScanReason, Method, Progress, ScanError};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_win::scanner::{NtfsScanner, Target, method_for};
use unhoard_win::store::{Opened, Store, open_unsaved};
use unhoard_win::volume::{
    DriveKind, SkipReason, SkippedVolume, Volume, is_elevated, plain_root, survey_volumes,
    used_space, volume_of,
};
use unhoard_win::walk::{absolute, peak_memory};

const USAGE: &str = "\
Usage:
  unhoard volumes [--json]   list the drives and how full they are
  unhoard scan <drive or folder> [--json] [--top N] [--full] [--no-save]
                             measure what takes up the space
  unhoard --help             show this help
  unhoard --version          show the version

Options of scan:
  --json      print the result as JSON
  --top N     list the N largest entries, files and folders (default 10)
  --full      scan from the start, ignoring a saved scan
  --no-save   do not save the scan
";

const DEFAULT_TOP: usize = 10;

enum Command {
    Help,
    Version,
    Volumes {
        json: bool,
    },
    Scan(ScanArgs),
    /// Not in the help: part of the benchmarks.
    BenchRead(PathBuf),
}

struct ScanArgs {
    target: PathBuf,
    json: bool,
    top: usize,
    full: bool,
    no_save: bool,
    /// Not in the help. The saved scan goes in this folder instead of the user's, and is
    /// written before the result so that the result can say how long it took.
    bench_store: Option<PathBuf>,
}

#[derive(Debug)]
enum Failure {
    Output(io::Error),
    /// Only where the save is part of what was asked.
    Save(String),
    Scan(PathBuf, ScanError),
    /// What the command was asked cannot be done here.
    Usage(&'static str),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

pub fn run(args: impl Iterator<Item = OsString>) -> ExitCode {
    let command = match parse(args) {
        Ok(command) => command,
        Err(complaint) => {
            let complaint = printable(&complaint);
            // Nothing is left to report to if standard error is gone.
            let _ = write!(io::stderr(), "unhoard: {complaint}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match execute(command, &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        // The reader has all it wanted, as in `unhoard volumes | more`.
        Err(Failure::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        Err(Failure::Output(error)) => {
            let error = printable(&error.to_string());
            let _ = writeln!(io::stderr(), "unhoard: cannot write the output: {error}");
            ExitCode::FAILURE
        }
        Err(Failure::Save(complaint)) => {
            let complaint = printable(&complaint);
            let _ = writeln!(io::stderr(), "unhoard: the scan was not saved: {complaint}");
            ExitCode::FAILURE
        }
        Err(Failure::Usage(complaint)) => {
            let _ = writeln!(io::stderr(), "unhoard: {complaint}");
            ExitCode::from(2)
        }
        Err(Failure::Scan(target, error)) => {
            let target = printable(&target.to_string_lossy());
            // The reason can name the path again.
            let error = printable(&error.to_string());
            let _ = writeln!(io::stderr(), "unhoard: cannot scan {target}: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let Some(first) = args.next() else {
        return Err("no command".to_string());
    };
    let mut command = match first.to_str() {
        Some("volumes") => Command::Volumes { json: false },
        Some("scan") => return parse_scan(args),
        Some("bench-read") => {
            return match (args.next(), args.next()) {
                (Some(drive), None) => Ok(Command::BenchRead(drive.into())),
                _ => Err("bench-read takes one drive".to_string()),
            };
        }
        Some("-h" | "--help") => Command::Help,
        Some("-V" | "--version") => Command::Version,
        _ => return Err(format!("unknown command '{}'", first.display())),
    };
    while let Some(arg) = args.next() {
        match (&mut command, arg.to_str()) {
            // Help on a command; nothing may follow it.
            (Command::Volumes { .. }, Some("-h" | "--help")) => {
                return match args.next() {
                    None => Ok(Command::Help),
                    Some(extra) => Err(format!("unexpected argument '{}'", extra.display())),
                };
            }
            (Command::Volumes { json }, Some("--json")) => *json = true,
            _ => return Err(format!("unexpected argument '{}'", arg.display())),
        }
    }
    Ok(command)
}

fn parse_scan(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut target = None;
    let (mut json, mut full, mut no_save, mut top) = (false, false, false, DEFAULT_TOP);
    let mut bench_store = None;
    let mut first = true;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            // Help on a command; nothing may follow it.
            Some("-h" | "--help") if first => {
                return match args.next() {
                    None => Ok(Command::Help),
                    Some(extra) => Err(format!("unexpected argument '{}'", extra.display())),
                };
            }
            Some("--json") => json = true,
            Some("--full") => full = true,
            Some("--no-save") => no_save = true,
            Some("--bench-store") => {
                bench_store = Some(args.next().ok_or("--bench-store needs a folder")?.into());
            }
            Some("--top") => {
                top = args
                    .next()
                    .and_then(|number| number.to_str()?.parse().ok())
                    .ok_or("--top needs a number")?;
            }
            option if target.is_some() || option.is_some_and(|o| o.starts_with('-')) => {
                return Err(format!("unexpected argument '{}'", arg.display()));
            }
            _ => target = Some(PathBuf::from(arg)),
        }
        first = false;
    }
    let target = target.ok_or("nothing to scan")?;
    Ok(Command::Scan(ScanArgs {
        target,
        json,
        top,
        full,
        no_save,
        bench_store,
    }))
}

fn execute(command: Command, out: &mut impl Write) -> Result<(), Failure> {
    match command {
        Command::Help => out.write_all(USAGE.as_bytes())?,
        Command::Version => writeln!(out, "unhoard {}", env!("CARGO_PKG_VERSION"))?,
        Command::Volumes { json } => {
            let survey = survey_volumes();
            // The list is still worth printing if the warnings cannot be.
            let _ = write_warnings(&survey.skipped, &mut io::stderr().lock());
            if json {
                write_json(&survey.volumes, out)?;
            } else {
                write_table(&survey.volumes, out)?;
            }
        }
        Command::Scan(args) => scan(&args, out)?,
        Command::BenchRead(drive) => bench_read(&drive, out)?,
    }
    Ok(())
}

/// Times the reads of a full scan of a volume.
fn bench_read(drive: &Path, out: &mut impl Write) -> Result<(), Failure> {
    let fail = |error| Failure::Scan(drive.to_path_buf(), error);
    let volume = volume_of(drive).map_err(fail)?;
    let root = absolute(drive).map_err(|error| fail(error.into()))?;
    let indexed = method_for(&Target::Volume(volume.clone()), true) == Method::FileIndex;
    // `C:` alone is the drive, though as a path it is the current folder on it.
    let whole = same_folder(&root, &volume.root)
        || drive
            .as_os_str()
            .eq_ignore_ascii_case(volume.root.trim_end_matches('\\'));
    if !whole || !indexed {
        return Err(Failure::Usage(
            "bench-read needs the root of an NTFS volume",
        ));
    }
    if !is_elevated() {
        return Err(Failure::Usage("bench-read needs administrator rights"));
    }
    let progress = Progress::default();
    let started = Instant::now();
    NtfsScanner::new(&volume)
        .read_only(&progress)
        .map_err(fail)?;
    let value = json!({
        "read_seconds": started.elapsed().as_secs_f64(),
        "bytes": progress.bytes_done(),
        "peak_memory": peak_memory(),
    });
    serde_json::to_writer_pretty(&mut *out, &value).map_err(io::Error::from)?;
    writeln!(out)?;
    Ok(())
}

struct Report<'a> {
    opened: Opened,
    args: &'a ScanArgs,
    /// Set when a whole volume was scanned.
    volume_used: Option<u64>,
    scan_seconds: f64,
    started: Instant,
}

fn scan(args: &ScanArgs, out: &mut impl Write) -> Result<(), Failure> {
    let started = Instant::now();
    let fail = |error| Failure::Scan(args.target.clone(), error);

    // Without the facts about the volume the folder can still be scanned.
    let volume = volume_of(&args.target).ok();
    let root = absolute(&args.target).map_err(|error| fail(error.into()))?;
    let whole = volume
        .as_ref()
        .filter(|volume| same_folder(&root, &volume.root));
    let target = match whole {
        Some(volume) => Target::Volume(volume.clone()),
        None => Target::Folder(root),
    };
    let has_index = method_for(&target, true) == Method::FileIndex;
    if has_index && !is_elevated() {
        let _ = writeln!(io::stderr(), "Not elevated: using the slower folder scan");
    }

    let store = match &args.bench_store {
        // A save closes the access list of its folder: not one that is in other use.
        Some(dir) if !holds_only_saved_scans(dir) => {
            return Err(Failure::Usage(
                "--bench-store needs a folder that is new, empty or holds only saved scans",
            ));
        }
        Some(dir) => Some(Store { dir: dir.clone() }),
        None => Store::for_user(),
    };
    // Told before the long way begins, not after it.
    let on_fallback = |reason: &ScanError| {
        let reason = printable(&reason.to_string());
        let _ = writeln!(
            io::stderr(),
            "The file index of the volume cannot be used ({reason}): using the slower folder scan"
        );
    };
    let scanning = Instant::now();
    let opened = open_unsaved(
        &target,
        store.as_ref(),
        args.full,
        &Progress::default(),
        on_fallback,
    )
    .map_err(fail)?;
    let mut report = Report {
        opened,
        args,
        volume_used: whole.map(used_space),
        scan_seconds: scanning.elapsed().as_secs_f64(),
        started,
    };
    show_and_save(&mut report, store.as_ref(), out, &mut io::stderr())?;
    Ok(())
}

/// Writes the whole result and only then saves, so that nobody waits for the save to see it
/// and an interruption leaves nothing half written. A failed save is only worth a warning.
fn show_and_save(
    report: &mut Report<'_>,
    store: Option<&Store>,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> Result<(), Failure> {
    let bench = report.args.bench_store.is_some();
    // A benchmark measures the save: one that fails leaves nothing to report.
    if bench && let Some(complaint) = save(report, store) {
        return Err(Failure::Save(complaint));
    }
    let shown = if report.args.json {
        write_report_json(report, out)
    } else {
        write_report_text(report, out)
    }
    .and_then(|()| out.flush());
    // Also for a reader that has stopped listening: the next scan gains all the same.
    if !bench && let Some(complaint) = save(report, store) {
        let complaint = printable(&complaint);
        // The result is out; a warning that cannot be written changes nothing.
        let _ = writeln!(
            warnings,
            "unhoard: warning: the scan was not saved: {complaint}"
        );
    }
    Ok(shown?)
}

/// Saves the scan if that is wanted and due; why it could not be, if it could not.
fn save(report: &mut Report<'_>, store: Option<&Store>) -> Option<String> {
    if report.args.no_save {
        return None;
    }
    match store {
        Some(store) => {
            report.opened.save(store);
            report.opened.save_error.as_ref().map(ToString::to_string)
        }
        None => report
            .opened
            .save_due
            .then(|| "LOCALAPPDATA does not name a folder".to_string()),
    }
}

/// Whether the folder is not there, empty, or holds nothing but saved scans.
fn holds_only_saved_scans(dir: &Path) -> bool {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => entries.all(|entry| {
            entry.is_ok_and(|entry| {
                let name = entry.file_name();
                entry.file_type().is_ok_and(|kind| kind.is_file())
                    && is_saved_scan(&name.to_string_lossy())
            })
        }),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// A saved scan, or one that was being written.
fn is_saved_scan(name: &str) -> bool {
    name.ends_with(".unhd") || (name.contains(".unhd.") && name.ends_with(".tmp"))
}

/// Whether `path` is the folder `root`, a root as the list of volumes spells it.
fn same_folder(path: &Path, root: &str) -> bool {
    plain_root(&path.to_string_lossy()).eq_ignore_ascii_case(root)
}

/// The entries below the root that take the most space, the largest first.
fn largest(tree: &Tree, count: usize) -> Vec<NodeId> {
    if count == 0 {
        return Vec::new();
    }
    // The smallest of those kept is on top. Equals are taken by id, which only keeps the order
    // stable: an entry can have a lower id than its folder.
    let mut kept = BinaryHeap::new();
    // After changes some ids name nothing, and live ones can be above the number of entries.
    for id in (0..tree.id_limit() as u32).map(NodeId) {
        if id == tree.root() || !tree.contains(id) {
            continue;
        }
        kept.push((Reverse(tree.totals(id).allocated), id.0));
        if kept.len() > count {
            kept.pop();
        }
    }
    kept.into_sorted_vec()
        .into_iter()
        .map(|(_, id)| NodeId(id))
        .collect()
}

fn full_path(tree: &Tree, id: NodeId) -> String {
    let mut path = Vec::new();
    for name in tree.path(id) {
        if !path.is_empty() && !path.ends_with(b"\\") {
            path.push(b'\\');
        }
        path.extend_from_slice(name);
    }
    String::from_utf8_lossy(&path).into_owned()
}

/// The space in use that no entry accounts for; negative if the entries add up to more than
/// the volume uses.
fn unattributed(used: u64, allocated: u64) -> i128 {
    i128::from(used) - i128::from(allocated)
}

fn reason_name(reason: FullScanReason) -> &'static str {
    match reason {
        FullScanReason::NoSnapshot => "no_snapshot",
        FullScanReason::SnapshotUnusable => "snapshot_unusable",
        FullScanReason::VolumeChanged => "volume_changed",
        FullScanReason::HistoryLost => "history_lost",
        FullScanReason::TooManyChanges => "too_many_changes",
        FullScanReason::Requested => "requested",
        FullScanReason::NotSupported => "not_supported",
    }
}

fn write_report_json(report: &Report<'_>, out: &mut impl Write) -> io::Result<()> {
    let tree = &report.opened.outcome.tree;
    let totals = tree.totals(tree.root());
    let top: Vec<Value> = largest(tree, report.args.top)
        .into_iter()
        .map(|id| json!({ "path": full_path(tree, id), "allocated": tree.totals(id).allocated }))
        .collect();
    let mut value = json!({
        "method": match report.opened.outcome.method {
            Method::FileIndex => "file_index",
            Method::Walk => "walk",
        },
        "full_scan_reason": report.opened.full_scan_reason.map(reason_name),
        "scan_seconds": report.scan_seconds,
        "total_seconds": report.started.elapsed().as_secs_f64(),
        "files": totals.files,
        "dirs": totals.dirs,
        "logical": totals.logical,
        "allocated": totals.allocated,
        "volume_used": report.volume_used,
        // Signed: a tree that counts more than the volume uses must show.
        "unattributed": report.volume_used.map(|used| {
            let rest = unattributed(used, totals.allocated);
            rest.clamp(i64::MIN.into(), i64::MAX.into()) as i64
        }),
        "unreadable": report.opened.outcome.unreadable,
        "entries": tree.len(),
        "tree_bytes": tree.heap_bytes(),
        "peak_memory": peak_memory(),
        "top": top,
        // The save usually comes after this is written.
        "stage_seconds": {
            "load": report.opened.seconds.load,
            "refresh": report.opened.seconds.refresh,
            "scan": report.opened.seconds.scan,
        },
    });
    if report.args.bench_store.is_some() {
        value["stage_seconds"]["save"] = json!(report.opened.seconds.save);
    }
    serde_json::to_writer_pretty(&mut *out, &value)?;
    writeln!(out)
}

fn write_report_text(report: &Report<'_>, out: &mut impl Write) -> io::Result<()> {
    let tree = &report.opened.outcome.tree;
    let totals = tree.totals(tree.root());
    writeln!(
        out,
        "Scanned {} in {:.1} s\n",
        printable(&full_path(tree, tree.root())),
        report.scan_seconds
    )?;
    let mut line = |label: &str, value: String| writeln!(out, "{label:<14}{value}");
    let method = match report.opened.outcome.method {
        Method::FileIndex => "file index",
        Method::Walk => "folder by folder",
    };
    line("Method", method.to_string())?;
    line("Size on disk", size(totals.allocated))?;
    line("File sizes", size(totals.logical))?;
    line("Files", totals.files.to_string())?;
    line("Folders", totals.dirs.to_string())?;
    if report.opened.outcome.unreadable > 0 {
        line("Unreadable", report.opened.outcome.unreadable.to_string())?;
    }
    if let Some(used) = report.volume_used {
        line("Volume used", size(used))?;
        let rest = unattributed(used, totals.allocated);
        // Cannot be above what either of the two numbers can be.
        let bytes = size(u64::try_from(rest.unsigned_abs()).unwrap_or(u64::MAX));
        let text = if rest < 0 {
            format!("-{bytes} (more counted than the volume uses)")
        } else {
            bytes
        };
        line("Unattributed", text)?;
    }

    let entries = largest(tree, report.args.top);
    if !entries.is_empty() {
        writeln!(out, "\nLargest entries:")?;
    }
    for id in entries {
        let allocated = size(tree.totals(id).allocated);
        writeln!(out, "{allocated:>12}  {}", printable(&full_path(tree, id)))?;
    }
    Ok(())
}

fn write_warnings(skipped: &[SkippedVolume], out: &mut impl Write) -> io::Result<()> {
    for volume in skipped {
        let reason = match volume.reason {
            SkipReason::Locked => "locked",
            SkipReason::NotResponding => "not responding",
            SkipReason::Unreadable => "unreadable",
        };
        let root = printable(&volume.root);
        writeln!(out, "unhoard: warning: {root} left out: {reason}")?;
    }
    Ok(())
}

fn kind_name(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::Fixed => "fixed",
        DriveKind::Removable => "removable",
        DriveKind::Network => "network",
        DriveKind::Other => "other",
    }
}

fn write_json(volumes: &[Volume], out: &mut impl Write) -> io::Result<()> {
    let volumes: Vec<_> = volumes
        .iter()
        .map(|volume| {
            json!({
                "root": volume.root,
                "label": volume.label,
                "file_system": volume.file_system,
                // A string: JSON readers that use doubles would round a 64-bit number.
                "volume_id": format!("{:016x}", volume.volume_id),
                "total": volume.total,
                "free": volume.free,
                "kind": kind_name(volume.kind),
                "rotational": volume.rotational,
            })
        })
        .collect();
    serde_json::to_writer_pretty(&mut *out, &volumes)?;
    writeln!(out)
}

fn write_table(volumes: &[Volume], out: &mut impl Write) -> io::Result<()> {
    let header = [
        "ROOT",
        "LABEL",
        "FILE SYSTEM",
        "KIND",
        "DISK",
        "TOTAL",
        "FREE",
    ]
    .map(String::from);
    let rows: Vec<[String; 7]> = std::iter::once(header)
        .chain(volumes.iter().map(|volume| {
            let disk = match volume.rotational {
                Some(true) => "HDD",
                Some(false) => "SSD",
                None => "-",
            };
            [
                printable(&volume.root),
                printable(&volume.label),
                printable(&volume.file_system),
                kind_name(volume.kind).to_string(),
                disk.to_string(),
                size(volume.total),
                size(volume.free),
            ]
        }))
        .collect();

    let mut widths = [0; 7];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    for row in &rows {
        let [root, label, file_system, kind, disk, total, free] = row;
        let [w0, w1, w2, w3, w4, w5, w6] = widths;
        writeln!(
            out,
            "{root:w0$}  {label:w1$}  {file_system:w2$}  {kind:w3$}  {disk:w4$}  \
             {total:>w5$}  {free:>w6$}"
        )?;
    }
    Ok(())
}

/// Names come from the disk: control characters must not reach the terminal.
fn printable(text: &str) -> String {
    text.replace(char::is_control, "?")
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 and more would print as "1024.0".
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use unhoard_core::change::Change;
    use unhoard_core::record::{Flags, Link, Record};
    use unhoard_core::scan::ScanOutcome;
    use unhoard_core::snapshot::SnapshotMeta;
    use unhoard_core::tree::TreeBuilder;

    use unhoard_win::store::Stages;

    use super::*;

    fn opened(full_scan_reason: Option<FullScanReason>) -> Opened {
        let mut builder = TreeBuilder::new(5, b"T:\\");
        builder.add(&Record {
            file_id: 24,
            links: &[Link {
                parent_id: 5,
                name: b"one",
            }],
            logical: 10,
            allocated: 4096,
            modified: 0,
            flags: Flags::default(),
        });
        Opened {
            outcome: ScanOutcome {
                tree: builder.finish(),
                meta: SnapshotMeta {
                    volume_id: 1,
                    taken_at: 0,
                    cursor: vec![0; 16],
                },
                method: Method::FileIndex,
                unreadable: 0,
                unreadable_folders: Vec::new(),
            },
            full_scan_reason,
            seconds: Stages {
                load: Some(0.25),
                refresh: Some(0.5),
                scan: None,
                save: None,
            },
            save_due: true,
            save_error: None,
        }
    }

    /// Keeps what was written, and whether the saved scan was there at the last flush.
    struct Watched<'a> {
        text: Vec<u8>,
        file: &'a Path,
        saved_at_flush: Option<bool>,
    }

    impl Write for Watched<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.text.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.saved_at_flush = Some(self.file.exists());
            Ok(())
        }
    }

    /// Shows and saves a scan: what was printed, whether the file was saved by then, and the
    /// warnings.
    fn shown(json: bool, no_save: bool, store: Option<&Store>) -> (String, Option<bool>, String) {
        let args = ScanArgs {
            target: PathBuf::from("T:"),
            json,
            top: 1,
            full: false,
            no_save,
            bench_store: None,
        };
        let mut report = Report {
            opened: opened(None),
            args: &args,
            volume_used: None,
            scan_seconds: 0.75,
            started: Instant::now(),
        };
        let file = store.map_or_else(PathBuf::new, |store| {
            store.dir.join("0000000000000001.unhd")
        });
        let mut out = Watched {
            text: Vec::new(),
            file: &file,
            saved_at_flush: None,
        };
        let mut warnings = Vec::new();
        show_and_save(&mut report, store, &mut out, &mut warnings).unwrap();
        (
            String::from_utf8(out.text).unwrap(),
            out.saved_at_flush,
            String::from_utf8(warnings).unwrap(),
        )
    }

    #[test]
    fn the_whole_result_is_out_before_the_save() {
        for json in [true, false] {
            let folder = tempfile::TempDir::new().unwrap();
            let store = Store {
                dir: folder.path().join("Unhoard").join("scans"),
            };

            let (text, saved_at_flush, warnings) = shown(json, false, Some(&store));

            assert_eq!(saved_at_flush, Some(false), "{json}");
            assert!(store.dir.join("0000000000000001.unhd").is_file());
            assert_eq!(warnings, "");
            if json {
                let report: Value = serde_json::from_str(&text).unwrap();
                assert!(report.get("full_scan_reason").unwrap().is_null());
                assert_eq!(
                    report["stage_seconds"],
                    json!({ "load": 0.25, "refresh": 0.5, "scan": null })
                );
            } else {
                assert!(text.contains("Largest entries"));
            }
        }
    }

    #[test]
    fn a_benchmark_saves_first_so_that_the_time_is_in_the_result() {
        let folder = tempfile::TempDir::new().unwrap();
        let store = Store {
            dir: folder.path().join("Unhoard").join("scans"),
        };
        let args = ScanArgs {
            target: PathBuf::from("T:"),
            json: true,
            top: 0,
            full: false,
            no_save: false,
            bench_store: Some(store.dir.clone()),
        };
        let mut report = Report {
            opened: opened(None),
            args: &args,
            volume_used: None,
            scan_seconds: 0.75,
            started: Instant::now(),
        };
        let file = store.dir.join("0000000000000001.unhd");
        let mut out = Watched {
            text: Vec::new(),
            file: &file,
            saved_at_flush: None,
        };

        show_and_save(&mut report, Some(&store), &mut out, &mut Vec::new()).unwrap();

        assert_eq!(out.saved_at_flush, Some(true));
        let written: Value = serde_json::from_slice(&out.text).unwrap();
        assert!(written["stage_seconds"]["save"].as_f64().unwrap() >= 0.0);
    }

    fn bench_args(store: &Path) -> ScanArgs {
        ScanArgs {
            target: PathBuf::from("T:"),
            json: true,
            top: 0,
            full: false,
            no_save: false,
            bench_store: Some(store.to_path_buf()),
        }
    }

    #[test]
    fn a_benchmark_is_told_of_a_failed_save_and_gets_no_result() {
        let folder = tempfile::TempDir::new().unwrap();
        let store = Store {
            dir: folder.path().join("missing").join("Unhoard").join("scans"),
        };
        for store in [Some(&store), None] {
            let args = bench_args(folder.path());
            let mut report = Report {
                opened: opened(None),
                args: &args,
                volume_used: None,
                scan_seconds: 0.75,
                started: Instant::now(),
            };
            let (mut out, mut warnings) = (Vec::new(), Vec::new());

            let result = show_and_save(&mut report, store, &mut out, &mut warnings);

            assert!(matches!(result, Err(Failure::Save(_))), "{result:?}");
            assert!(out.is_empty() && warnings.is_empty());
        }
    }

    /// A folder `d` with a file `b` in it, and a file `a`, of the sizes given.
    fn tree_of(a: u64, b: u64) -> Tree {
        let mut builder = TreeBuilder::new(5, b"T:\\");
        for (file_id, parent_id, name, allocated, flags) in [
            (10, 5, "a", a, Flags::default()),
            (20, 5, "d", 0, Flags::DIRECTORY),
            (21, 20, "b", b, Flags::default()),
        ] {
            builder.add(&Record {
                file_id,
                links: &[Link {
                    parent_id,
                    name: name.as_bytes(),
                }],
                logical: allocated,
                allocated,
                modified: 0,
                flags,
            });
        }
        builder.finish()
    }

    fn written(tree: Tree, used: Option<u64>, json: bool) -> String {
        let args = ScanArgs {
            json,
            top: 10,
            ..bench_args(Path::new("unused"))
        };
        let mut opened = opened(None);
        opened.outcome.tree = tree;
        let report = Report {
            opened,
            args: &args,
            volume_used: used,
            scan_seconds: 0.75,
            started: Instant::now(),
        };
        let mut out = Vec::new();
        if json {
            write_report_json(&report, &mut out).unwrap();
        } else {
            write_report_text(&report, &mut out).unwrap();
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_largest_entries_are_those_of_a_tree_that_has_changed() {
        let mut tree = tree_of(100, 50);
        // Leaves a free slot below the ids of the entries that stay.
        tree.apply(&[Change::Remove { file_id: 10 }]);

        let listed: Vec<_> = largest(&tree, 10)
            .into_iter()
            .map(|id| full_path(&tree, id))
            .collect();

        assert_eq!(listed, [r"T:\d", r"T:\d\b"]);
    }

    #[test]
    fn text_and_json_list_the_same_files_and_folders() {
        let report: Value = serde_json::from_str(&written(tree_of(8192, 100), None, true)).unwrap();
        let text = written(tree_of(8192, 100), None, false);

        let in_json: Vec<_> = report["top"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        let (_, list) = text.split_once("\nLargest entries:\n").unwrap();
        let in_text: Vec<_> = list
            .lines()
            .map(|line| line.trim_start().split_once("  ").unwrap().1)
            .collect();
        assert_eq!(in_json, [r"T:\a", r"T:\d", r"T:\d\b"]);
        assert_eq!(in_text, in_json);
    }

    #[test]
    fn unattributed_space_keeps_its_sign() {
        for (used, allocated, in_json, in_text) in [
            (10_000, 4096, 5_904, "5.8 KiB"),
            (
                1_000,
                4096,
                -3_096,
                "-3.0 KiB (more counted than the volume uses)",
            ),
            // Totals that have stopped at their limit do not turn into an excess of space.
            (
                100,
                u64::MAX,
                i64::MIN,
                "-16.0 EiB (more counted than the volume uses)",
            ),
        ] {
            let report = written(tree_of(allocated, 0), Some(used), true);
            let text = written(tree_of(allocated, 0), Some(used), false);

            let report: Value = serde_json::from_str(&report).unwrap();
            assert_eq!(report["unattributed"], in_json);
            let line = text.lines().find_map(|l| l.strip_prefix("Unattributed"));
            assert_eq!(line.map(str::trim), Some(in_text), "{text}");
        }
    }

    #[test]
    fn a_benchmark_store_is_a_folder_of_saved_scans_or_nothing() {
        let folder = tempfile::TempDir::new().unwrap();
        let dir = folder.path().join("scans");
        assert!(holds_only_saved_scans(&dir), "one that is not there");
        std::fs::create_dir(&dir).unwrap();
        assert!(holds_only_saved_scans(&dir), "an empty one");
        std::fs::write(dir.join("0000000000000001.unhd"), b"x").unwrap();
        assert!(holds_only_saved_scans(&dir), "a saved scan");

        std::fs::write(dir.join("letter.txt"), b"x").unwrap();
        assert!(!holds_only_saved_scans(&dir), "something else");
        std::fs::remove_file(dir.join("letter.txt")).unwrap();
        std::fs::create_dir(dir.join("0000000000000002.unhd")).unwrap();
        assert!(!holds_only_saved_scans(&dir), "a folder of that name");
        assert!(
            !holds_only_saved_scans(&dir.join("0000000000000001.unhd")),
            "a file"
        );
    }

    #[test]
    fn a_save_that_is_not_wanted_is_not_made() {
        let folder = tempfile::TempDir::new().unwrap();
        let store = Store {
            dir: folder.path().join("Unhoard").join("scans"),
        };

        let (_, _, warnings) = shown(true, true, Some(&store));

        assert_eq!(warnings, "");
        assert!(!store.dir.exists());
    }

    #[test]
    fn a_failed_save_is_a_warning() {
        let folder = tempfile::TempDir::new().unwrap();
        let store = Store {
            dir: folder.path().join("missing").join("Unhoard").join("scans"),
        };

        for store in [Some(&store), None] {
            let (text, _, warnings) = shown(true, false, store);

            assert!(serde_json::from_str::<Value>(&text).is_ok(), "{text}");
            assert!(
                warnings.starts_with("unhoard: warning: the scan was not saved: "),
                "{warnings}"
            );
            assert_eq!(warnings.lines().count(), 1, "{warnings}");
        }
    }

    #[test]
    fn sizes_use_binary_units() {
        for (bytes, text) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (1536, "1.5 KiB"),
            (1_048_575, "1.0 MiB"),
            (500 << 30, "500.0 GiB"),
            (u64::MAX, "16.0 EiB"),
        ] {
            assert_eq!(size(bytes), text, "{bytes}");
        }
    }

    #[test]
    fn a_volume_is_recognised_however_its_root_is_spelled() {
        for (path, root) in [
            (r"C:\", r"C:\"),
            (r"c:\", r"C:\"),
            (r"\\?\C:\", r"C:\"),
            (r"\\server\share", "\\\\server\\share\\"),
            (r"\\?\UNC\server\Share", "\\\\server\\share\\"),
            (r"\\?\Volume{0a}\", "\\\\?\\Volume{0a}\\"),
        ] {
            assert!(same_folder(Path::new(path), root), "{path}");
        }
        assert!(!same_folder(Path::new(r"C:\Windows"), r"C:\"));
    }

    #[test]
    fn every_reason_for_a_full_scan_has_its_name() {
        use FullScanReason::*;
        for (reason, name) in [
            (NoSnapshot, "no_snapshot"),
            (SnapshotUnusable, "snapshot_unusable"),
            (VolumeChanged, "volume_changed"),
            (HistoryLost, "history_lost"),
            (TooManyChanges, "too_many_changes"),
            (Requested, "requested"),
            (NotSupported, "not_supported"),
        ] {
            assert_eq!(reason_name(reason), name);
        }
    }

    #[test]
    fn every_volume_left_out_gets_a_warning_line() {
        let skipped = [
            (r"D:\", SkipReason::Locked),
            ("Z:\\", SkipReason::NotResponding),
            ("C:\\mnt\\a\x1b\\", SkipReason::Unreadable),
        ]
        .map(|(root, reason)| SkippedVolume {
            root: root.to_string(),
            reason,
        });
        let mut out = Vec::new();

        write_warnings(&skipped, &mut out).unwrap();

        assert_eq!(
            String::from_utf8(out).unwrap(),
            "unhoard: warning: D:\\ left out: locked\n\
             unhoard: warning: Z:\\ left out: not responding\n\
             unhoard: warning: C:\\mnt\\a?\\ left out: unreadable\n"
        );
    }

    #[test]
    fn control_characters_in_names_are_not_printed() {
        assert_eq!(printable("a\x1b[2Jb\r\n"), "a?[2Jb??");
        assert_eq!(printable("Dati é 東京"), "Dati é 東京");
    }
}
