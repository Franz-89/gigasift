//! `unhoard scan`, and the benchmark of the reads it makes.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io::{self, Write};
use std::path::Path;
use std::time::Instant;

use serde_json::{Value, json};
use unhoard_core::scan::{FullScanReason, Method, ScanError};
use unhoard_core::tree::{NodeId, Tree};
use unhoard_win::locate::{has_wildcard, loses_a_name};
use unhoard_win::scanner::{NtfsScanner, Target, method_for};
use unhoard_win::store::{Opened, Store, open_unsaved};
use unhoard_win::volume::{Volume, is_elevated, plain_root, used_space, volume_of};
use unhoard_win::walk::{absolute, peak_memory};

use super::Failure;
use super::args::ScanArgs;
use crate::show::{envelope, joined, printable, size};
use crate::terminal::{progress, say, watch, watch_saying};
use crate::words;

/// Times the reads of a full scan of a volume.
pub fn bench_read(drive: &Path, out: &mut impl Write) -> Result<(), Failure> {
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
    let progress = progress();
    let started = Instant::now();
    watch(&progress, "Reading", || {
        NtfsScanner::new(&volume).read_only(&progress)
    })
    .map_err(fail)?;
    let bytes = progress.bytes_done();
    drop(progress);
    let value = json!({
        "read_seconds": started.elapsed().as_secs_f64(),
        "bytes": bytes,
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

pub fn run(args: &ScanArgs, out: &mut impl Write) -> Result<(), Failure> {
    let started = Instant::now();

    let (target, whole) = target_of(&args.target)?;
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
    let scanning = Instant::now();
    let opened = open_watched(&args.target, &target, store.as_ref(), args.full)?;
    let mut report = Report {
        opened,
        args,
        volume_used: whole.as_ref().map(used_space),
        scan_seconds: scanning.elapsed().as_secs_f64(),
        started,
    };
    show_and_save(&mut report, store.as_ref(), out, &mut io::stderr())?;
    Ok(())
}

/// What to scan for `path`: the whole volume if it is its root, which is then returned too,
/// and the folder otherwise. Says so if the index of the volume is out of reach.
pub(super) fn target_of(path: &Path) -> Result<(Target, Option<Volume>), Failure> {
    if has_wildcard(path) {
        return Err(Failure::Wildcard(path.to_path_buf()));
    }
    // Without the facts about the volume the folder can still be scanned.
    let volume = volume_of(path).ok();
    let fail = |error: io::Error| Failure::Scan(path.to_path_buf(), error.into());
    // Before anything is looked up: what is scanned must be what was typed.
    if loses_a_name(path) {
        return Err(fail(io::Error::other(words::WRITE_IN_FULL)));
    }
    let root = absolute(path).map_err(fail)?;
    if root.is_file() {
        return Err(Failure::File(path.to_path_buf()));
    }
    let whole = volume.filter(|volume| same_folder(&root, &volume.root));
    let target = match &whole {
        Some(volume) => Target::Volume(volume.clone()),
        None => Target::Folder(root),
    };
    let has_index = method_for(&target, true) == Method::FileIndex;
    if has_index && !is_elevated() {
        say(words::NOT_ELEVATED);
    }
    Ok((target, whole))
}

/// Scans `target`, showing how far it has got, and does not save the scan.
pub(super) fn open_watched(
    path: &Path,
    target: &Target,
    store: Option<&Store>,
    full: bool,
) -> Result<Opened, Failure> {
    // Told before the long way begins, not after it.
    let on_fallback = |reason: &ScanError| {
        let reason = printable(&reason.to_string());
        say(&words::no_index_for_all(&reason));
    };
    // Dropped with the scan: from here on Ctrl+C ends the program, also in a slow save, which
    // leaves the saved scan of before in place.
    let progress = progress();
    watch(&progress, words::SCANNING, || {
        open_unsaved(target, store, full, &progress, on_fallback)
    })
    .map_err(|error| Failure::Scan(path.to_path_buf(), error))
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
            "unhoard: warning: {}",
            words::scan_not_saved(&complaint)
        );
    }
    Ok(shown?)
}

/// Saves the scan if that is wanted and due; why it could not be, if it could not.
fn save(report: &mut Report<'_>, store: Option<&Store>) -> Option<String> {
    if report.args.no_save {
        return None;
    }
    save_watched(&mut report.opened, store)
}

/// Saves the scan in `store`, saying so meanwhile; why it could not be saved, if it was due.
pub(super) fn save_watched(opened: &mut Opened, store: Option<&Store>) -> Option<String> {
    match store {
        Some(store) => {
            let saving = || Some(words::SAVING_SCAN.to_string());
            watch_saying(saving, || opened.save(store));
            opened.save_error.as_ref().map(ToString::to_string)
        }
        None => opened
            .save_due
            .then(|| words::NO_LOCAL_APP_DATA.to_string()),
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
pub(super) fn same_folder(path: &Path, root: &str) -> bool {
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

pub(super) fn full_path(tree: &Tree, id: NodeId) -> String {
    joined(tree.path(id))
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
    // The save usually comes after this is written.
    let mut stages = json!({
        "load": report.opened.seconds.load,
        "refresh": report.opened.seconds.refresh,
        "scan": report.opened.seconds.scan,
    });
    if report.args.bench_store.is_some() {
        stages["save"] = json!(report.opened.seconds.save);
    }
    let method = words::method_name(report.opened.outcome.method);
    // Signed: a tree that counts more than the volume uses must show.
    let unattributed = report.volume_used.map(|used| {
        let rest = unattributed(used, totals.allocated);
        rest.clamp(i64::MIN.into(), i64::MAX.into()) as i64
    });
    let value = envelope(
        "scan",
        [
            ("method", json!(method)),
            (
                "full_scan_reason",
                json!(report.opened.full_scan_reason.map(reason_name)),
            ),
            ("scan_seconds", json!(report.scan_seconds)),
            (
                "total_seconds",
                json!(report.started.elapsed().as_secs_f64()),
            ),
            ("files", json!(totals.files)),
            ("dirs", json!(totals.dirs)),
            ("logical", json!(totals.logical)),
            ("allocated", json!(totals.allocated)),
            ("volume_used", json!(report.volume_used)),
            ("unattributed", json!(unattributed)),
            ("unreadable", json!(report.opened.outcome.unreadable)),
            ("entries", json!(tree.len())),
            ("tree_bytes", json!(tree.heap_bytes())),
            ("peak_memory", json!(peak_memory())),
            ("top", Value::Array(top)),
            ("stage_seconds", stages),
        ],
    );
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

#[cfg(test)]
mod tests {
    use unhoard_core::change::Change;
    use unhoard_core::record::{Flags, Link, Record};
    use unhoard_core::scan::ScanOutcome;
    use unhoard_core::snapshot::SnapshotMeta;
    use unhoard_core::tree::TreeBuilder;

    use unhoard_win::store::Stages;

    use std::path::PathBuf;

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

    /// As `suggest` and `duplicates` save: what was not saved is said, only if it was due.
    #[test]
    fn a_scan_with_nowhere_to_be_saved_is_told_of_if_it_was_to_be_saved() {
        let mut due = opened(None);
        assert_eq!(
            save_watched(&mut due, None).as_deref(),
            Some(words::NO_LOCAL_APP_DATA)
        );
        due.save_due = false;
        assert_eq!(save_watched(&mut due, None), None);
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
}
