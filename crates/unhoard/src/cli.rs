//! The command line.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use serde_json::{Value, json};
use unhoard_core::record::Flags;
use unhoard_core::scan::{FullScanReason, Method, Progress, ScanError};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_win::scanner::{Target, method_for};
use unhoard_win::store::{Opened, Stages, Store, open_unsaved};
use unhoard_win::volume::{
    DriveKind, SkipReason, SkippedVolume, Volume, is_elevated, plain_root, survey_volumes,
    volume_of,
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
  --top N     list the N largest entries (default 10)
  --full      scan from the start, ignoring a saved scan
  --no-save   do not save the scan
";

const DEFAULT_TOP: usize = 10;

enum Command {
    Help,
    Version,
    Volumes { json: bool },
    Scan(ScanArgs),
}

struct ScanArgs {
    target: PathBuf,
    json: bool,
    top: usize,
    full: bool,
    no_save: bool,
}

enum Failure {
    Output(io::Error),
    Scan(PathBuf, ScanError),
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
            let _ = writeln!(io::stderr(), "unhoard: cannot write the output: {error}");
            ExitCode::FAILURE
        }
        Err(Failure::Scan(target, error)) => {
            let target = printable(&target.to_string_lossy());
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
    }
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
    let elevated = is_elevated();
    if has_index && !elevated {
        let _ = writeln!(io::stderr(), "Not elevated: using the slower folder scan");
    }

    let store = Store::for_user();
    let scanning = Instant::now();
    let opened =
        open_unsaved(&target, store.as_ref(), args.full, &Progress::default()).map_err(fail)?;
    if has_index && elevated && opened.outcome.method == Method::Walk {
        let _ = writeln!(
            io::stderr(),
            "The file index of the volume cannot be used: this is the slower folder scan"
        );
    }
    let mut report = Report {
        opened,
        args,
        volume_used: whole.map(|volume| volume.total.saturating_sub(volume.free)),
        scan_seconds: scanning.elapsed().as_secs_f64(),
        started,
    };
    // The result first: nobody should wait for the save to see it.
    let shown = if args.json {
        write_report_json(&report, out)
    } else {
        write_report_text(&report, out)
    }
    .and_then(|()| out.flush());
    // Also for a reader that has stopped listening: the next scan gains all the same.
    if !args.no_save {
        save(&mut report.opened, store.as_ref());
    }
    shown?;
    if args.json {
        write_stages_json(&report.opened.seconds, out)?;
    }
    Ok(())
}

/// Saves the scan if that is due; a failure is only worth a warning.
fn save(opened: &mut Opened, store: Option<&Store>) {
    let complaint = match store {
        Some(store) => {
            opened.save(store);
            opened.save_error.as_ref().map(ToString::to_string)
        }
        None => opened
            .save_due
            .then(|| "LOCALAPPDATA does not name a folder".to_string()),
    };
    if let Some(complaint) = complaint {
        let complaint = printable(&complaint);
        let _ = writeln!(
            io::stderr(),
            "unhoard: warning: the scan was not saved: {complaint}"
        );
    }
}

/// Whether `path` is the folder `root`, a root as the list of volumes spells it.
fn same_folder(path: &Path, root: &str) -> bool {
    plain_root(&path.to_string_lossy()).eq_ignore_ascii_case(root)
}

/// The entries below the root that take the most space, the largest first.
fn largest(tree: &Tree, count: usize, wanted: impl Fn(NodeId) -> bool) -> Vec<NodeId> {
    if count == 0 {
        return Vec::new();
    }
    // The smallest of those kept is on top. Every parent has a lower id than its entries, so
    // it comes first among equals.
    let mut kept = BinaryHeap::new();
    for id in (0..tree.len() as u32).map(NodeId) {
        if id == tree.root() || !wanted(id) {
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

/// The report without its end: [`write_stages_json`] closes it, once the save is timed.
fn write_report_json(report: &Report<'_>, out: &mut impl Write) -> io::Result<()> {
    let tree = &report.opened.outcome.tree;
    let totals = tree.totals(tree.root());
    let top: Vec<Value> = largest(tree, report.args.top, |_| true)
        .into_iter()
        .map(|id| json!({ "path": full_path(tree, id), "allocated": tree.totals(id).allocated }))
        .collect();
    let value = json!({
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
        "unattributed": report.volume_used.map(|used| used.saturating_sub(totals.allocated)),
        "unreadable": report.opened.outcome.unreadable,
        "peak_memory": peak_memory(),
        "top": top,
    });
    let text = serde_json::to_string_pretty(&value)?;
    let open = text.strip_suffix("\n}").unwrap_or(&text);
    out.write_all(open.as_bytes())
}

fn write_stages_json(seconds: &Stages, out: &mut impl Write) -> io::Result<()> {
    let stages = json!({
        "load": seconds.load,
        "refresh": seconds.refresh,
        "scan": seconds.scan,
        "save": seconds.save,
    });
    writeln!(out, ",\n  \"stage_seconds\": {stages}\n}}")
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
        line("Unattributed", size(used.saturating_sub(totals.allocated)))?;
    }

    let folders = largest(tree, report.args.top, |id| {
        tree.flags(id).contains(Flags::DIRECTORY)
    });
    if !folders.is_empty() {
        writeln!(out, "\nLargest folders:")?;
    }
    for id in folders {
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
    use super::*;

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
