#![cfg(windows)]

use std::fs::{File, FileTimes};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;
use unhoard_app::host::ScanTarget;
use unhoard_app::settings::{Amount, SettingChange};
use unhoard_app::suggest::{SuggestionRow, SuggestionSummary, Suggestions};
use unhoard_app::text::Locale;
use unhoard_app::{Command, Submit, Viewport, start_worker};
use unhoard_rules::{Level, RuleId};
use unhoard_win::app_host::WinHost;

/// `FILE_FLAG_BACKUP_SEMANTICS`.
const BACKUP_SEMANTICS: u32 = 0x0200_0000;

fn unhoard(local: &Path, args: &[&str]) -> Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_unhoard"))
        .args(args)
        .env("LOCALAPPDATA", local)
        .output()
        .unwrap()
}

/// Dates a file or a folder as last changed `days` ago.
fn age(path: &Path, days: u64) {
    let then = SystemTime::now() - Duration::from_secs(days * 86_400);
    let mut options = File::options();
    // Without which no folder is opened.
    options.write(true).custom_flags(BACKUP_SEMANTICS);
    let file = options.open(path).unwrap();
    file.set_times(FileTimes::new().set_modified(then)).unwrap();
}

/// A project that nobody has touched for two months. Returns its packages.
fn old_project(folder: &Path) -> PathBuf {
    let project = folder.join("site");
    let packages = project.join("node_modules");
    std::fs::create_dir_all(packages.join("left-pad")).unwrap();
    for file in [
        "package.json",
        "package-lock.json",
        r"node_modules\left-pad\index.js",
    ] {
        std::fs::write(project.join(file), vec![7; 64 * 1024]).unwrap();
        age(&project.join(file), 60);
    }
    for folder in [&packages.join("left-pad"), &packages, &project] {
        age(folder, 60);
    }
    packages
}

#[test]
fn the_packages_of_an_old_project_are_suggested_and_left_where_they_are() {
    let local = tempfile::tempdir().unwrap();
    // A temporary folder of its own: what lies this deep is judged as it would be anywhere.
    let folder = tempfile::tempdir().unwrap();
    let packages = old_project(folder.path());
    let target = folder.path().to_str().unwrap();

    let output = unhoard(local.path(), &["suggest", target, "--json"]);

    let warnings = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{warnings}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["command"], "suggest");
    let suggestions = report["suggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1, "{report:#}");
    assert_eq!(suggestions[0]["rule"], "regenerable");
    assert_eq!(suggestions[0]["level"], "safe");
    assert_eq!(suggestions[0]["use_unchecked"], false);
    let paths = suggestions[0]["paths"].as_array().unwrap();
    assert_eq!(paths.len(), 1);
    assert!(paths[0].as_str().unwrap().ends_with(r"\site\node_modules"));
    assert!(packages.is_dir());

    let text = unhoard(local.path(), &["suggest", target]);
    assert_eq!(text.status.code(), Some(0));
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("Safe to delete: "), "{text}");
    assert!(text.contains("node_modules"), "{text}");
    assert!(text.contains("unhoard delete <path>"), "{text}");
}

#[test]
fn an_empty_folder_has_nothing_to_suggest_and_a_missing_one_fails() {
    let local = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let empty = unhoard(local.path(), &["suggest", folder.path().to_str().unwrap()]);
    assert_eq!(empty.status.code(), Some(0));
    let text = String::from_utf8(empty.stdout).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(
        lines[0].starts_with("Only this folder was looked at"),
        "{text}"
    );
    assert_eq!(lines[1], "Nothing to suggest here.");

    let missing = folder.path().join("not-there");
    let missing = unhoard(local.path(), &["suggest", missing.to_str().unwrap()]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());

    let wrong = unhoard(local.path(), &["suggest"]);
    assert_eq!(wrong.status.code(), Some(2));
}

/// What the window finds in `folder`, with the paths of all the items.
fn found_by_the_window(
    folder: &Path,
    change: Option<SettingChange>,
) -> (SuggestionSummary, Vec<(RuleId, Level, u64)>, Vec<String>) {
    let host = Box::new(WinHost::with_store(None));
    let mut app = start_worker(host, Locale::En, Box::new(|| {})).unwrap();
    if let Some(change) = change {
        app.change_setting(change);
    }
    let path = folder.as_os_str().as_encoded_bytes().to_vec();
    app.submit(Command::Open(ScanTarget::Folder { path }));
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut asked = false;
    let (mut groups, mut paths) = (Vec::new(), Vec::new());
    loop {
        assert!(Instant::now() < deadline, "{:?}", app.view());
        while app.try_event().is_some() {}
        let view = app.view();
        assert_eq!(view.error, None);
        if !asked {
            asked = app.submit(Command::Suggest { limit: 50 }) == Submit::Accepted;
        }
        match view.suggestions {
            Suggestions::Found(page) => {
                groups.clear();
                paths.clear();
                let mut closed = None;
                for row in &page.rows {
                    match row {
                        SuggestionRow::Suggestion(group) => {
                            groups.push((group.rule, group.level, group.bytes));
                            if !group.open {
                                closed = closed.or(Some(group.index));
                            }
                        }
                        SuggestionRow::Item { path, .. } => paths.push(path.clone()),
                        SuggestionRow::Level { .. } | SuggestionRow::Programs { .. } => {}
                    }
                }
                let Some(index) = closed else {
                    return (page.summary, groups, paths);
                };
                let viewport = Viewport {
                    first: 0,
                    limit: 50,
                };
                let id = page.id;
                let open = true;
                app.submit(Command::SetSuggestionOpen {
                    id,
                    index,
                    open,
                    viewport,
                });
            }
            Suggestions::Failed(problem) => panic!("{problem:?}"),
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_window_suggests_what_the_command_line_does() {
    let local = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let packages = old_project(folder.path());
    let target = folder.path().to_str().unwrap();

    let output = unhoard(local.path(), &["suggest", target, "--json"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let told = report["suggestions"].as_array().unwrap();
    let (summary, groups, paths) = found_by_the_window(folder.path(), None);

    assert_eq!((told.len(), groups.len()), (1, 1));
    assert_eq!(told[0]["rule"], "regenerable");
    assert_eq!(told[0]["level"], "safe");
    let bytes = told[0]["bytes"].as_u64().unwrap();
    assert_eq!(groups[0], (RuleId::Regenerable, Level::Safe, bytes));
    assert_eq!(told[0]["paths"], serde_json::json!(paths));
    assert_eq!(report["sums"]["safe"], summary.safe);
    assert_eq!(report["sums"]["review"], summary.review);
    assert_eq!(report["whole_volume"], summary.whole_volume);
    assert_eq!(report["cloud_drive"], summary.cloud_drive);
    assert_eq!(summary.preselected, 1);

    // A longer wait, and two months are no longer enough to call it safe.
    let wait = SettingChange::Amount(Amount::ProjectDays, 90);
    let (summary, groups, _) = found_by_the_window(folder.path(), Some(wait));
    assert_eq!(groups, [(RuleId::Regenerable, Level::Review, bytes)]);
    assert_eq!((summary.preselected, summary.ignored), (0, false));

    let ignore = SettingChange::Ignore(packages.to_str().unwrap().into());
    let (summary, groups, _) = found_by_the_window(folder.path(), Some(ignore));
    assert_eq!((groups.len(), summary.ignored), (0, true));
    assert!(packages.is_dir());
}
