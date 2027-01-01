//! `cargo xtask bench <drive>`: measures the scans of a volume the same way every time.
//!
//! Each run is a process of its own, so that its peak memory is that of a fresh one. The saved
//! scans go to a folder of the benchmark, never to that of the user.

mod machine;
mod report;
mod scratch;

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gigasift_win::volume::{DriveKind, Volume, is_elevated, is_substituted, volume_of};
use serde_json::Value;
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::core::BOOL;

use report::{Round, Run, tables};
use scratch::{Scratch, remove_leftovers};

const USAGE: &str = "Usage: cargo xtask bench <drive> [--rounds N]";
/// Measured rounds, after the first one that is shown apart. Even, so that the read and the full
/// scan each go first in half of them.
const ROUNDS: usize = 6;
/// Between two runs, after the flush, for the disk to come to rest.
const PAUSE: Duration = Duration::from_secs(2);
const FILES: usize = 10_000;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

pub fn run(args: &[OsString]) -> ExitCode {
    let (volume, rounds) = match asked(args) {
        Ok(asked) => asked,
        Err(complaint) => {
            eprintln!("{complaint}");
            return ExitCode::from(2);
        }
    };
    match measure(&volume, rounds) {
        Ok(results) => match io::stdout().write_all(results.as_bytes()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("cannot write the results: {error}");
                ExitCode::FAILURE
            }
        },
        Err(complaint) => {
            eprintln!("{complaint}");
            ExitCode::FAILURE
        }
    }
}

/// The volume to measure and the number of rounds, or why nothing can be measured.
fn asked(args: &[OsString]) -> Result<(Volume, usize), String> {
    let (drive, rounds) = parse(args).ok_or(USAGE)?;
    if !is_elevated() {
        return Err(
            "the benchmark needs administrator rights: without them there is no \
                    file table to read"
                .to_string(),
        );
    }
    let volume = volume_of(Path::new(&drive)).map_err(|error| error.to_string())?;
    match refusal(&drive, &volume, is_substituted(&volume.root)) {
        Some(reason) => Err(reason.to_string()),
        None => Ok((volume, rounds)),
    }
}

/// Why the volume of what was given cannot be measured.
fn refusal(drive: &OsStr, volume: &Volume, substituted: bool) -> Option<&'static str> {
    let drive = drive.to_string_lossy();
    let drive = drive.trim_end_matches('\\');
    // A volume mounted in a folder cannot be flushed by its path, and has no drive's root.
    let letter = matches!(drive.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic());
    if !letter || !drive.eq_ignore_ascii_case(volume.root.trim_end_matches('\\')) {
        Some("give the root of a drive, such as C:")
    } else if substituted {
        Some("a substituted drive stands for a folder: give the drive that holds it")
    } else if volume.kind == DriveKind::Network {
        Some("network drives are not measured")
    } else if volume.file_system != "NTFS" {
        Some("only NTFS volumes have a file table")
    } else {
        None
    }
}

fn parse(args: &[OsString]) -> Option<(OsString, usize)> {
    match args {
        [drive] => Some((drive.clone(), ROUNDS)),
        [drive, option, number] if option == "--rounds" => {
            let rounds = number.to_str()?.parse().ok().filter(|&n| n > 0)?;
            Some((drive.clone(), rounds))
        }
        _ => None,
    }
}

fn measure(volume: &Volume, rounds: usize) -> Result<String, String> {
    let gigasift = build()?;
    // SAFETY: the handler only stores to an atomic and sleeps, on a thread of its own.
    if unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) } == 0 {
        return Err("cannot watch for Ctrl+C".to_string());
    }

    // Everything the run makes is on the measured drive, at its root: what is made there is in
    // its journal, and only administrators can change it.
    let root = PathBuf::from(&volume.root);
    let found = remove_leftovers(&root);
    if found.removed > 0 {
        eprintln!("removed {} folders left by earlier runs", found.removed);
    }
    for (dir, reason) in found.left {
        eprintln!("left {} alone: {reason}", dir.display());
    }
    let mut scratch = Scratch::create(&root)
        .map_err(|error| format!("cannot make the folder of the benchmark: {error}"))?;

    let measured = measure_rounds(&gigasift, volume, rounds, &mut scratch);
    let removed = scratch.remove().map_err(|error| {
        let dir = scratch.dir().display();
        format!("could not remove everything, look for {dir}: {error}")
    });
    let measured = match (measured, removed) {
        (Ok(measured), Ok(())) => measured,
        (Err(one), Err(other)) => return Err(format!("{one}\n{other}")),
        (Err(complaint), Ok(())) | (Ok(_), Err(complaint)) => return Err(complaint),
    };

    let mut out = machine::describe(volume);
    let _ = write!(out, "\nRounds: 1 first, then {rounds} measured.\n\n");
    out.push_str(&tables(&measured));
    Ok(out)
}

/// Writes out what is waiting to reach the disk, such as a saved scan, and lets it rest, so
/// that one run does not slow the next one down.
fn settle(volume: &Volume) -> Result<(), String> {
    // Flushing takes the right to write; nothing is written through this handle.
    let device = format!(r"\\.\{}", volume.root.trim_end_matches('\\'));
    OpenOptions::new()
        .write(true)
        .open(device)
        .and_then(|device| device.sync_all())
        .map_err(|error| format!("cannot flush the drive: {error}"))?;
    thread::sleep(PAUSE);
    Ok(())
}

/// The read goes first in every second round, and the full scan in the others.
fn read_goes_first(round: usize) -> bool {
    round.is_multiple_of(2)
}

fn measure_rounds(
    gigasift: &Path,
    volume: &Volume,
    rounds: usize,
    scratch: &mut Scratch,
) -> Result<Vec<Round>, String> {
    let failed = |error: io::Error| format!("cannot work on the files of the benchmark: {error}");
    let store = scratch.store();
    let drive = volume.root.trim_end_matches('\\');

    let read = || -> Result<(f64, u64, u64), String> {
        settle(volume)?;
        let (json, _) = run_gigasift(gigasift, &["bench-read".as_ref(), drive.as_ref()])?;
        Ok((
            number(&json, "/read_seconds")?,
            whole(&json, "/bytes")?,
            whole(&json, "/peak_memory")?,
        ))
    };
    let scan = |kind: Kind| -> Result<Run, String> {
        let mut args: Vec<&OsStr> = ["scan", drive, "--json", "--top", "0", "--bench-store"]
            .map(OsStr::new)
            .to_vec();
        args.push(store.as_ref());
        settle(volume)?;
        if kind == Kind::Full {
            args.push("--full".as_ref());
        }
        let (json, seconds) = run_gigasift(gigasift, &args)?;
        parse_run(&json, kind, seconds)
    };

    let mut measured = Vec::new();
    for round in 0..=rounds {
        eprintln!("round {} of {}", round + 1, rounds + 1);
        let (read_figures, full) = if read_goes_first(round) {
            let read_figures = read()?;
            (read_figures, scan(Kind::Full)?)
        } else {
            let full = scan(Kind::Full)?;
            (read()?, full)
        };
        let saved_bytes = saved_bytes(&store).map_err(failed)?;
        let unchanged = scan(Kind::Reopen)?;
        for index in 0..FILES {
            check_interrupted()?;
            scratch
                .make_file(&format!("{index:05}"), b"gigasift")
                .map_err(failed)?;
        }
        scratch.delete_files().map_err(failed)?;
        let changed = scan(Kind::Reopen)?;

        let (read_seconds, read_bytes, read_peak_memory) = read_figures;
        measured.push(Round {
            read_seconds,
            read_bytes,
            read_peak_memory,
            full,
            unchanged,
            changed,
            saved_bytes,
        });
    }
    Ok(measured)
}

fn saved_bytes(store: &Path) -> io::Result<u64> {
    fs::read_dir(store)?.try_fold(0, |sum, entry| Ok(sum + entry?.metadata()?.len()))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Full,
    Reopen,
}

/// The figures of a scan, refused if it was not of the kind that was to be measured.
fn parse_run(json: &Value, kind: Kind, process_seconds: f64) -> Result<Run, String> {
    if json["method"] != "file_index" {
        return Err("the file table was not used".to_string());
    }
    let reason = &json["full_scan_reason"];
    match kind {
        Kind::Reopen if !reason.is_null() => {
            return Err(format!(
                "a full scan was made instead of reopening: {reason}"
            ));
        }
        Kind::Full if reason != "requested" => {
            return Err("a full scan was not made".to_string());
        }
        _ => {}
    }
    let stage = |name: &str| number(json, &format!("/stage_seconds/{name}"));
    let used = whole(json, "/volume_used")?;
    Ok(Run {
        scan_seconds: number(json, "/scan_seconds")?,
        load_seconds: match kind {
            Kind::Reopen => Some(stage("load")?),
            Kind::Full => None,
        },
        refresh_seconds: match kind {
            Kind::Reopen => Some(stage("refresh")?),
            Kind::Full => None,
        },
        // A reopening rarely saves; a full scan must, or there is nothing to reopen.
        save_seconds: match kind {
            Kind::Reopen => stage("save").ok(),
            Kind::Full => Some(stage("save")?),
        },
        process_seconds,
        peak_memory: whole(json, "/peak_memory")?,
        entries: whole(json, "/entries")?,
        tree_bytes: whole(json, "/tree_bytes")?,
        unattributed: number(json, "/unattributed")? / used.max(1) as f64,
    })
}

fn number(json: &Value, at: &str) -> Result<f64, String> {
    json.pointer(at)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("the result has no number at {at}"))
}

fn whole(json: &Value, at: &str) -> Result<u64, String> {
    json.pointer(at)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("the result has no number at {at}"))
}

/// Runs the program once: its result and how long the process took.
fn run_gigasift(gigasift: &Path, args: &[&OsStr]) -> Result<(Value, f64), String> {
    check_interrupted()?;
    let started = Instant::now();
    let output = Command::new(gigasift)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run gigasift: {error}"))?;
    let seconds = started.elapsed().as_secs_f64();
    check_interrupted()?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(format!("gigasift failed: {}", said.trim()));
    }
    let json = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("gigasift did not print a result: {error}"))?;
    Ok((json, seconds))
}

/// Builds the release of the program and returns where it is.
fn build() -> Result<PathBuf, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["build", "--release", "--package", "gigasift"])
        .arg("--message-format=json-render-diagnostics")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    if !output.status.success() {
        return Err("the release build failed".to_string());
    }
    output
        .stdout
        .split(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(|message| message["target"]["name"] == "gigasift")
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| "cargo did not say where the program is".to_string())
}

fn check_interrupted() -> Result<(), String> {
    match INTERRUPTED.load(Ordering::Relaxed) {
        true => Err("interrupted".to_string()),
        false => Ok(()),
    }
}

/// Lets the run end by itself, so that it removes what it made.
unsafe extern "system" fn on_console_event(event: u32) -> BOOL {
    INTERRUPTED.store(true, Ordering::Relaxed);
    // The process is ended once this returns from a closed window or the like.
    if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
        thread::sleep(Duration::from_secs(10));
    }
    1
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn result(reason: Value) -> Value {
        json!({
            "method": "file_index",
            "full_scan_reason": reason,
            "scan_seconds": 2.5,
            "volume_used": 1000,
            "unattributed": 5,
            "peak_memory": 300,
            "entries": 7,
            "tree_bytes": 700,
            "stage_seconds": { "load": 0.5, "refresh": 0.25, "scan": null, "save": null },
        })
    }

    #[test]
    fn the_figures_of_a_reopening_are_read() {
        let run = parse_run(&result(Value::Null), Kind::Reopen, 3.0).unwrap();

        assert_eq!(
            run,
            Run {
                scan_seconds: 2.5,
                load_seconds: Some(0.5),
                refresh_seconds: Some(0.25),
                save_seconds: None,
                process_seconds: 3.0,
                peak_memory: 300,
                entries: 7,
                tree_bytes: 700,
                unattributed: 0.005,
            }
        );
    }

    #[test]
    fn a_run_of_another_kind_than_asked_is_refused() {
        let reason = parse_run(&result(json!("history_lost")), Kind::Reopen, 3.0).unwrap_err();
        assert!(reason.contains("history_lost"), "{reason}");

        assert!(parse_run(&result(Value::Null), Kind::Full, 3.0).is_err());

        let mut walked = result(Value::Null);
        walked["method"] = json!("walk");
        assert!(parse_run(&walked, Kind::Reopen, 3.0).is_err());
    }

    #[test]
    fn a_full_scan_has_to_say_how_long_saving_took() {
        let mut full = result(json!("requested"));
        assert!(parse_run(&full, Kind::Full, 3.0).is_err());

        full["stage_seconds"]["save"] = json!(1.5);
        let run = parse_run(&full, Kind::Full, 3.0).unwrap();

        assert_eq!(run.save_seconds, Some(1.5));
        assert_eq!((run.load_seconds, run.refresh_seconds), (None, None));
    }

    #[test]
    fn only_a_whole_local_ntfs_drive_is_measured() {
        let volume = |file_system: &str, kind| Volume {
            root: "D:\\".to_string(),
            label: String::new(),
            file_system: file_system.to_string(),
            volume_id: 1,
            total: 0,
            free: 0,
            kind,
            rotational: None,
        };
        let ntfs = volume("NTFS", DriveKind::Fixed);
        for drive in ["D:", "d:\\"] {
            assert_eq!(refusal(OsStr::new(drive), &ntfs, false), None, "{drive}");
        }
        for (drive, volume) in [
            ("D:\\folder", &ntfs),
            ("D:", &volume("FAT32", DriveKind::Fixed)),
            ("D:", &volume("NTFS", DriveKind::Network)),
            // A volume mounted in a folder is no drive.
            (
                "C:\\mnt\\data",
                &Volume {
                    root: "C:\\mnt\\data\\".to_string(),
                    ..volume("NTFS", DriveKind::Fixed)
                },
            ),
        ] {
            assert!(
                refusal(OsStr::new(drive), volume, false).is_some(),
                "{drive}"
            );
        }
        // What `subst` makes is a folder: the run would not be at the root of a drive.
        assert!(refusal(OsStr::new("D:"), &ntfs, true).is_some());
    }

    #[test]
    fn the_read_and_the_scan_go_first_equally_often() {
        let first = (1..=ROUNDS).filter(|&round| read_goes_first(round)).count();

        assert_eq!(2 * first, ROUNDS);
    }

    #[test]
    fn an_excess_over_the_volume_is_read_with_its_sign() {
        let mut over = result(Value::Null);
        over["unattributed"] = json!(-500);

        let run = parse_run(&over, Kind::Reopen, 3.0).unwrap();

        assert_eq!(run.unattributed, -0.5);
    }

    #[test]
    fn the_number_of_rounds_can_be_chosen() {
        let parsed = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            parse(&args).map(|(drive, rounds)| (drive.into_string().unwrap(), rounds))
        };

        assert_eq!(parsed(&["C:"]), Some(("C:".to_string(), 6)));
        assert_eq!(
            parsed(&["D:", "--rounds", "2"]),
            Some(("D:".to_string(), 2))
        );
        for args in [
            &[][..],
            &["C:", "--rounds"],
            &["C:", "--rounds", "0"],
            &["C:", "D:"],
        ] {
            assert_eq!(parsed(args), None, "{args:?}");
        }
    }
}
