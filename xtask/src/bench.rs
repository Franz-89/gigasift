//! `cargo xtask bench <drive>`: measures the scans of a volume the same way every time.
//!
//! Each run is a process of its own, so that its peak memory is that of a fresh one. The saved
//! scans go to a folder of the benchmark, never to that of the user.

mod machine;
mod report;
mod scratch;

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use unhoard_win::volume::{DriveKind, Volume, is_elevated, volume_of};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::core::BOOL;

use report::{Round, Run, tables};
use scratch::{Scratch, remove_leftovers};

const USAGE: &str = "Usage: cargo xtask bench <drive> [--rounds N]";
/// Measured rounds, after the first one that is shown apart.
const ROUNDS: usize = 5;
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
    if !drive
        .to_string_lossy()
        .trim_end_matches('\\')
        .eq_ignore_ascii_case(volume.root.trim_end_matches('\\'))
    {
        return Err("give the root of a drive, such as C:".to_string());
    }
    if volume.file_system != "NTFS" {
        return Err("only NTFS volumes have a file table".to_string());
    }
    Ok((volume, rounds))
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
    let unhoard = build()?;
    // SAFETY: the handler only stores to an atomic and sleeps, on a thread of its own.
    if unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) } == 0 {
        return Err("cannot watch for Ctrl+C".to_string());
    }

    let temporary = std::env::temp_dir();
    let root = PathBuf::from(&volume.root);
    let left = remove_leftovers(&temporary) + remove_leftovers(&root);
    if left > 0 {
        eprintln!("removed {left} folders left by earlier runs");
    }

    let drive = volume.root.trim_end_matches('\\');
    let found = volume_of(&real_path(&temporary)).ok();
    let places = places(found.as_ref(), volume);
    match places {
        Places::Temporary => {}
        Places::Apart => eprintln!(
            "the temporary folder is on another drive: the files are made at the root of {drive}"
        ),
        Places::Measured => eprintln!(
            "the temporary folder cannot keep the saved scans private: they and the files are \
             made at the root of {drive}"
        ),
    }
    let create = |parent: &Path| {
        Scratch::create(parent).map_err(|error| {
            let at = parent.display();
            format!("cannot make the folder of the benchmark in {at}: {error}")
        })
    };
    let mut scratch = create(match places {
        Places::Measured => &root,
        Places::Temporary | Places::Apart => &temporary,
    })?;
    let mut elsewhere = match places {
        Places::Apart => Some(create(&root)?),
        Places::Temporary | Places::Measured => None,
    };

    let measured = measure_rounds(
        &unhoard,
        volume,
        rounds,
        &scratch.store(),
        elsewhere.as_mut().unwrap_or(&mut scratch),
    );
    let removed = elsewhere
        .as_mut()
        .map_or(Ok(()), Scratch::remove)
        .and(scratch.remove());
    if let Err(error) = removed {
        let dir = scratch.dir().display();
        return Err(format!(
            "could not remove everything, look for {dir}: {error}"
        ));
    }

    let mut out = machine::describe(volume);
    let _ = write!(out, "\nRounds: 1 first, then {rounds} measured.\n\n");
    out.push_str(&tables(&measured?));
    Ok(out)
}

/// Where a run makes its folders.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Places {
    /// Everything in the temporary folder.
    Temporary,
    /// The saved scans in the temporary folder, the files on the measured volume.
    Apart,
    /// Everything on the measured volume.
    Measured,
}

/// `temporary` is the volume of the temporary folder, if it could be found out.
fn places(temporary: Option<&Volume>, measured: &Volume) -> Places {
    // The saved scans hold the name of every file: without access lists, or on a server,
    // others could read them.
    let private = temporary.filter(|found| {
        matches!(found.file_system.as_str(), "NTFS" | "ReFS") && found.kind != DriveKind::Network
    });
    match private {
        Some(found) if same_root(found, measured) => Places::Temporary,
        Some(_) => Places::Apart,
        None => Places::Measured,
    }
}

fn same_root(one: &Volume, other: &Volume) -> bool {
    one.root.eq_ignore_ascii_case(&other.root)
}

/// Where `path` really leads, past junctions and links.
fn real_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn measure_rounds(
    unhoard: &Path,
    volume: &Volume,
    rounds: usize,
    store: &Path,
    scratch: &mut Scratch,
) -> Result<Vec<Round>, String> {
    let failed = |error: io::Error| format!("cannot work on the files of the benchmark: {error}");
    let files = scratch.make_dir("files").map_err(failed)?;
    // Only changes on the measured volume are in its journal.
    if !volume_of(&real_path(&files)).is_ok_and(|found| same_root(&found, volume)) {
        let root = &volume.root;
        return Err(format!("the files of the benchmark would not be on {root}"));
    }
    let drive = volume.root.trim_end_matches('\\');

    let read = || -> Result<(f64, u64, u64), String> {
        let (json, _) = run_unhoard(unhoard, &["bench-read".as_ref(), drive.as_ref()])?;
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
        if kind == Kind::Full {
            args.push("--full".as_ref());
        }
        let (json, seconds) = run_unhoard(unhoard, &args)?;
        parse_run(&json, kind, seconds)
    };

    let mut measured = Vec::new();
    for round in 0..=rounds {
        eprintln!("round {} of {}", round + 1, rounds + 1);
        // The read and the full scan take turns at going first.
        let (read_figures, full) = if round % 2 == 0 {
            let read_figures = read()?;
            (read_figures, scan(Kind::Full)?)
        } else {
            let full = scan(Kind::Full)?;
            (read()?, full)
        };
        let saved_bytes = saved_bytes(store).map_err(failed)?;
        let unchanged = scan(Kind::Reopen)?;
        for index in 0..FILES {
            check_interrupted()?;
            let file = files.join(format!("{index:05}"));
            scratch.make_file(&file, b"unhoard").map_err(failed)?;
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
        unattributed: whole(json, "/unattributed")? as f64 / used.max(1) as f64,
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
fn run_unhoard(unhoard: &Path, args: &[&OsStr]) -> Result<(Value, f64), String> {
    check_interrupted()?;
    let started = Instant::now();
    let output = Command::new(unhoard)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run unhoard: {error}"))?;
    let seconds = started.elapsed().as_secs_f64();
    check_interrupted()?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(format!("unhoard failed: {}", said.trim()));
    }
    let json = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("unhoard did not print a result: {error}"))?;
    Ok((json, seconds))
}

/// Builds the release of the program and returns where it is.
fn build() -> Result<PathBuf, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["build", "--release", "--package", "unhoard"])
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
        .filter(|message| message["target"]["name"] == "unhoard")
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

    fn volume(root: &str, file_system: &str, kind: DriveKind) -> Volume {
        Volume {
            root: root.to_string(),
            label: String::new(),
            file_system: file_system.to_string(),
            volume_id: 1,
            total: 0,
            free: 0,
            kind,
            rotational: None,
        }
    }

    #[test]
    fn the_files_go_on_the_measured_volume_and_the_scans_where_they_can_be_private() {
        let measured = volume("C:\\", "NTFS", DriveKind::Fixed);
        for (temporary, expected) in [
            (Some(("c:\\", "NTFS", DriveKind::Fixed)), Places::Temporary),
            (Some(("D:\\", "NTFS", DriveKind::Fixed)), Places::Apart),
            (Some(("D:\\", "ReFS", DriveKind::Removable)), Places::Apart),
            // No access lists, or not to be had from this computer.
            (Some(("G:\\", "FAT32", DriveKind::Fixed)), Places::Measured),
            (
                Some(("E:\\", "exFAT", DriveKind::Removable)),
                Places::Measured,
            ),
            (Some(("Z:\\", "NTFS", DriveKind::Network)), Places::Measured),
            (None, Places::Measured),
        ] {
            let found = temporary.map(|(root, system, kind)| volume(root, system, kind));
            assert_eq!(places(found.as_ref(), &measured), expected, "{temporary:?}");
        }
    }

    #[test]
    fn a_junction_is_on_the_volume_it_leads_to() {
        let folder = tempfile::TempDir::new().unwrap();
        let target = folder.path().join("target");
        fs::create_dir(&target).unwrap();
        let link = folder.path().join("link");
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success());

        assert_eq!(real_path(&link), fs::canonicalize(&target).unwrap());
        // One that is not there is taken as written.
        let missing = folder.path().join("missing");
        assert_eq!(real_path(&missing), missing);
    }

    #[test]
    fn the_number_of_rounds_can_be_chosen() {
        let parsed = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            parse(&args).map(|(drive, rounds)| (drive.into_string().unwrap(), rounds))
        };

        assert_eq!(parsed(&["C:"]), Some(("C:".to_string(), 5)));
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
