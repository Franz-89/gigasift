#![cfg(windows)]

use std::path::Path;
use std::process::Command as Program;
use std::time::{Duration, Instant};

use gigasift_app::duplicates::{DuplicateRow, Duplicates, DuplicatesSummary};
use gigasift_app::host::ScanTarget;
use gigasift_app::settings::{Amount, SettingChange};
use gigasift_app::text::Locale;
use gigasift_app::{Command, RowKey, Submit, ToIgnore, Viewport, WindowApp, start_worker};
use gigasift_win::app_host::WinHost;
use gigasift_win::fingerprints::Fingerprints;
use serde_json::{Value, json};

const MIB: usize = 1 << 20;

fn window(folder: &Path, local: &Path) -> WindowApp {
    let fingerprints = Fingerprints {
        dir: local.join("Gigasift").join("fingerprints"),
    };
    let host = WinHost::with_store(None).keeping_fingerprints(fingerprints);
    let mut app = start_worker(Box::new(host), Locale::En, Box::new(|| {})).unwrap();
    let path = folder.as_os_str().as_encoded_bytes().to_vec();
    app.submit(Command::Open(ScanTarget::Folder { path }));
    app
}

/// Goes on until `done` gives something.
fn until<T>(app: &mut WindowApp, mut done: impl FnMut(&mut WindowApp) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < deadline, "{:?}", app.view());
        while app.try_event().is_some() {}
        assert_eq!(app.view().error, None);
        if let Some(value) = done(app) {
            return value;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What the window finds, with what each group gives back and the paths of its copies.
fn found(
    app: &mut WindowApp,
    within: Option<RowKey>,
) -> (DuplicatesSummary, Vec<(u64, Vec<String>)>) {
    until(app, |app| {
        let find = Command::FindDuplicates { within, limit: 50 };
        (app.submit(find) == Submit::Accepted).then_some(())
    });
    until(app, |app| {
        let page = match app.view().duplicates.clone() {
            Duplicates::Found(page) => page,
            Duplicates::Failed(problem) => panic!("{problem:?}"),
            _ => return None,
        };
        let mut groups = Vec::new();
        let mut closed = None;
        for row in &page.rows {
            match row {
                DuplicateRow::Group {
                    index,
                    recoverable,
                    open,
                    ..
                } => {
                    groups.push((*recoverable, Vec::new()));
                    if !open {
                        closed = closed.or(Some(*index));
                    }
                }
                DuplicateRow::Copy { path, keep, .. } => {
                    let copies: &mut Vec<String> = &mut groups.last_mut().unwrap().1;
                    assert_eq!(keep.is_some(), copies.is_empty());
                    copies.push(path.clone());
                }
            }
        }
        let Some(index) = closed else {
            return Some((page.summary, groups));
        };
        app.submit(Command::SetGroupOpen {
            id: page.id,
            index,
            open: true,
            viewport: Viewport {
                first: 0,
                limit: 50,
            },
        });
        None
    })
}

#[test]
fn the_window_finds_the_duplicates_of_the_command_line() {
    let local = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let inside = folder.path().join("inside");
    std::fs::create_dir(&inside).unwrap();
    for (name, byte, size) in [
        ("large.bin", 1, 3 * MIB),
        (r"inside\large too.bin", 1, 3 * MIB),
        (r"inside\one.bin", 2, MIB),
        (r"inside\two.bin", 2, MIB),
        (r"inside\three.bin", 2, MIB),
        // As long as the others, with something else in it.
        ("other.bin", 3, MIB),
        ("short.bin", 4, 1000),
        ("short too.bin", 4, 1000),
    ] {
        std::fs::write(folder.path().join(name), vec![byte; size]).unwrap();
    }

    let output = Program::new(env!("CARGO_BIN_EXE_gigasift"))
        .args(["duplicates", folder.path().to_str().unwrap(), "--json"])
        .env("LOCALAPPDATA", local.path())
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut app = window(folder.path(), local.path());
    let (summary, groups) = found(&mut app, None);

    let told = report["groups"].as_array().unwrap();
    assert_eq!((told.len(), groups.len()), (2, 2));
    for (told, (recoverable, copies)) in told.iter().zip(&groups) {
        assert_eq!(told["recoverable"], *recoverable);
        assert_eq!(told["members"], json!(copies));
    }
    assert_eq!(report["recoverable"], summary.recoverable);
    assert_eq!(report["recoverable_at_most"], summary.at_most);
    assert_eq!(report["unread"], summary.unread);
    assert!(summary.notes.data_of_programs && !summary.notes.not_kept);

    // Only what lies in one folder is compared.
    let rows = app.view().page.clone().unwrap().rows;
    let inside = rows
        .iter()
        .find(|row| row.cells.name == "inside")
        .unwrap()
        .key;
    let (summary, groups) = found(&mut app, Some(inside));
    assert_eq!((summary.groups, groups[0].1.len()), (1, 3));

    // The short files are compared only if asked for.
    let change = SettingChange::Amount(Amount::DuplicateSize, 0);
    app.change_setting(change);
    assert_eq!(found(&mut app, None).0.groups, 2, "1000 bytes are too few");
    app.change_setting(SettingChange::Amount(Amount::DuplicateSize, 2 * MIB as u64));
    assert_eq!(found(&mut app, None).0.groups, 1);

    // What is ignored is no copy of anything.
    app.change_setting(SettingChange::Reset);
    app.submit(Command::Ignore(ToIgnore::Row(inside)));
    until(&mut app, |app| {
        (!app.view().settings.ignored().is_empty()).then_some(())
    });
    let (summary, groups) = found(&mut app, None);
    assert!(summary.notes.ignored && groups.is_empty());
}

#[test]
fn a_folder_of_windows_is_not_searched() {
    let local = tempfile::tempdir().unwrap();
    let cursors = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("Cursors");
    let mut app = window(&cursors, local.path());
    let (summary, _) = found(&mut app, None);
    assert!(summary.notes.nothing_searched);
    assert_eq!(summary.groups, 0);
}
