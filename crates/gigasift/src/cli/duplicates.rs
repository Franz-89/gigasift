//! `gigasift duplicates`: the search for files and folders with the same content.

use std::io::{self, Write};
use std::path::PathBuf;

use gigasift_app::duplicates::{ordered, shown};
use gigasift_core::scan::Progress;
use gigasift_core::tree::Tree;
use gigasift_dupes::{Group, Options, Report};
use gigasift_win::act::{DupeSource, WinPlatform};
use gigasift_win::duplicates::{Grounds, NotSearched, Unsaved, search};
use gigasift_win::fingerprints::Fingerprints;
use gigasift_win::locate::{Refusal, loses_a_name};
use gigasift_win::scanner::Target;
use gigasift_win::store::Store;
use serde_json::{Value, json};

use super::args::DuplicatesArgs;
use super::remove::{self, has_all_names};
use super::scan::{full_path, open_watched, save_watched, target_of};
use super::{Exit, Failure};
use crate::show::{envelope, printable, size, spelled};
use crate::terminal::{Talk, progress, say, terminal, watch_saying};
use crate::words;

/// What is told of a search that is running.
fn search_line(progress: &Progress) -> String {
    let most = progress.bytes_total();
    if most == 0 {
        // Sizes are being grouped and folders compared, which nothing counts.
        return words::PREPARING_SEARCH.to_owned();
    }
    words::comparing(progress.items(), progress.bytes_done(), most, size)
}

pub fn run(args: &DuplicatesArgs, out: &mut impl Write) -> Result<Exit, Failure> {
    // What acts gives no advice to write the name in full: it would not act on it then either.
    if args.delete.is_some() && loses_a_name(&args.target) {
        let why = io::Error::from(Refusal::DotOrSpace);
        return Ok(failed(&format!("{}: {why}", spelled(&args.target))));
    }
    // Before the search, which can take long.
    if args.delete.is_some() && !terminal().is_interactive() {
        return Err(Failure::Usage(words::NO_TERMINAL_TO_CHOOSE));
    }
    let (target, _) = target_of(&args.target)?;
    let root = match &target {
        Target::Volume(volume) => PathBuf::from(&volume.root),
        Target::Folder(folder) => folder.clone(),
    };
    let store = Store::for_user();
    let mut opened = open_watched(&args.target, &target, store.as_ref(), false)?;
    let unsaved = save_watched(&mut opened, store.as_ref());
    // Once is enough, also if it failed.
    opened.save_due = false;
    if let Some(why) = &unsaved {
        warn(&words::scan_not_saved(why));
    }

    let outcome = &opened.outcome;
    let tree = &outcome.tree;
    let grounds = match Grounds::of(tree, &root) {
        Ok(grounds) => grounds,
        Err(NotSearched::Places(error)) => return Ok(failed(&words::places_error(&error))),
        Err(NotSearched::LeftOut(why)) => return Ok(failed(words::left_out(why))),
    };
    if grounds.left_out_place {
        warn(words::SEARCHING_LEFT_OUT);
    }
    let volume_id = outcome.meta.volume_id;
    let platform = match WinPlatform::new(&root, tree, volume_id, outcome.method) {
        Ok(platform) => platform,
        Err(error) => return Ok(failed(&error.to_string())),
    };
    if grounds.internals_left_out {
        warn(words::PROJECT_INTERNALS_LEFT_OUT);
    }
    let options = Options {
        min_size: args.min_size.unwrap_or(Options::default().min_size),
        ..grounds.options(&outcome.unreadable_folders)
    };

    let saved = Fingerprints::for_user();
    let searched = {
        // Kept until the fingerprints are saved, so that Ctrl+C does not end the program.
        let progress = progress();
        let line = || Some(search_line(&progress));
        watch_saying(line, || {
            let source = DupeSource::new(&platform, tree);
            search(
                tree,
                &source,
                &options,
                saved.as_ref(),
                volume_id,
                &progress,
            )
        })
    };
    if let Some(why) = &searched.unsaved {
        let why = match why {
            Unsaved::NoFolder => words::NO_LOCAL_APP_DATA.to_owned(),
            Unsaved::Failed(error) => error.to_string(),
        };
        warn(&words::fingerprints_not_saved(&why));
    }
    let Some(report) = searched.report else {
        let stopped = if searched.kept {
            words::SEARCH_STOPPED_AND_KEPT
        } else {
            words::SEARCH_STOPPED
        };
        say(&format!("gigasift: {stopped}"));
        return Ok(Exit::NotConfirmed);
    };
    if let Some(removal) = &args.delete {
        if !report.unread.is_empty() {
            say(&words::unread_files(report.unread.len()));
        }
        let places = grounds.places;
        return remove::copies::run(
            removal, target, opened, places, platform, &report, args.top, out,
        );
    }
    let at_most = !has_all_names(outcome);
    if args.json {
        write_json(tree, &report, args.top, at_most, out)?;
    } else {
        write_text(tree, &report, args.top, at_most, out)?;
    }
    out.flush()?;
    Ok(Exit::Done)
}

fn warn(text: &str) {
    say(&format!("gigasift: warning: {}", printable(text)));
}

fn failed(why: &str) -> Exit {
    say(&format!("gigasift: {}", printable(why)));
    Exit::Failed
}

fn paths(tree: &Tree, group: &Group) -> Vec<String> {
    let copies = ordered(group, |node| full_path(tree, node)).into_iter();
    copies.map(|(_, path)| path).collect()
}

fn write_text(
    tree: &Tree,
    report: &Report,
    top: usize,
    at_most: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let groups = shown(report, top);
    for (number, group) in groups.iter().enumerate() {
        let heading = words::group_heading(
            group.kind,
            group.members.len(),
            tree.totals(group.keep).logical,
            group.recoverable,
            at_most,
            size,
        );
        writeln!(out, "{}. {heading}", number + 1)?;
        for (index, path) in paths(tree, group).iter().enumerate() {
            let path = printable(path);
            if index == 0 {
                let why = words::proposed_to_stay(group.reason);
                writeln!(out, "  * {path}  ({why})")?;
            } else {
                writeln!(out, "    {path}")?;
            }
        }
        writeln!(out)?;
    }
    let (all, shown) = (report.groups.len(), groups.len());
    let total = words::groups_total(all, shown, report.recoverable, at_most, size);
    writeln!(out, "{total}")?;
    if !report.unread.is_empty() {
        writeln!(out, "{}", words::unread_files(report.unread.len()))?;
    }
    Ok(())
}

fn write_json(
    tree: &Tree,
    report: &Report,
    top: usize,
    at_most: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let groups: Vec<Value> = shown(report, top)
        .into_iter()
        .map(|group| {
            let digest: String = group.digest.iter().map(|b| format!("{b:02x}")).collect();
            json!({
                "kind": words::group_kind_name(group.kind),
                "logical": tree.totals(group.keep).logical,
                "recoverable": group.recoverable,
                "digest": digest,
                "keep": full_path(tree, group.keep),
                "reason": words::keep_reason_name(group.reason),
                "members": paths(tree, group),
            })
        })
        .collect();
    let value = envelope(
        "duplicates",
        [
            ("groups", Value::Array(groups)),
            ("recoverable", json!(report.recoverable)),
            (
                "recoverable_at_most",
                json!(at_most && report.recoverable > 0),
            ),
            ("group_count", json!(report.groups.len())),
            ("unread", json!(report.unread.len())),
        ],
    );
    serde_json::to_writer_pretty(&mut *out, &value)?;
    writeln!(out)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use gigasift_core::scan::{ScanOutcome, Scanner};
    use gigasift_dupes::find;
    use gigasift_win::walk::WalkScanner;
    use tempfile::TempDir;

    use super::*;

    const MIB: usize = 1 << 20;

    /// A folder with a pair of 3 MiB, three files of 1 MiB and a file with no copy.
    fn files() -> TempDir {
        let folder = tempfile::tempdir().unwrap();
        let write = |name: &str, byte: u8, length: usize| {
            let path = folder.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![byte; length]).unwrap();
            // One date for all, so that age never says which copy to keep.
            let file = fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1 << 30))
                .unwrap();
        };
        write("big.bin", 1, 3 * MIB);
        write(r"deeper\big copy.bin", 1, 3 * MIB);
        for name in ["a.bin", "b.bin", "c.bin"] {
            write(name, 2, MIB);
        }
        write("alone.bin", 3, 2 * MIB);
        folder
    }

    fn scan(root: &Path) -> (ScanOutcome, WinPlatform) {
        let scanner = WalkScanner {
            root: root.to_path_buf(),
            threads: 2,
        };
        let outcome = scanner.scan(&Progress::default()).unwrap();
        let platform =
            WinPlatform::new(root, &outcome.tree, outcome.meta.volume_id, outcome.method).unwrap();
        (outcome, platform)
    }

    fn found(root: &Path) -> (ScanOutcome, Report) {
        let (outcome, platform) = scan(root);
        let source = DupeSource::new(&platform, &outcome.tree);
        let progress = Progress::default();
        let report = find(&outcome.tree, &source, &Options::default(), &[], &progress).unwrap();
        (outcome, report)
    }

    fn text(tree: &Tree, report: &Report, top: usize) -> String {
        let mut out = Vec::new();
        write_text(tree, report, top, false, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn value(tree: &Tree, report: &Report, top: usize) -> Value {
        let mut out = Vec::new();
        write_json(tree, report, top, false, &mut out).unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    #[test]
    fn what_can_have_unseen_names_is_said_to_give_back_at_most() {
        let folder = files();
        let (outcome, report) = found(folder.path());
        let mut out = Vec::new();

        write_text(&outcome.tree, &report, 20, true, &mut out).unwrap();

        let shown = String::from_utf8(out).unwrap();
        assert!(
            shown.contains("each, at most 3.0 MiB recoverable\n"),
            "{shown}"
        );
        let total = "\n2 groups, at most 5.0 MiB recoverable in all\n";
        assert!(shown.ends_with(total), "{shown}");
        let mut out = Vec::new();
        write_json(&outcome.tree, &report, 20, true, &mut out).unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["recoverable_at_most"], true);
        // A walk, as of any folder.
        assert!(!has_all_names(&outcome));
    }

    #[test]
    fn groups_are_shown_by_what_they_give_back_with_the_copy_proposed_to_stay() {
        let folder = files();
        let (outcome, mut report) = found(folder.path());
        // Whatever order the report has, which deleting needs.
        report.groups.sort_by_key(|group| group.recoverable);
        let order: Vec<u64> = report
            .groups
            .iter()
            .map(|group| group.recoverable)
            .collect();

        let shown = text(&outcome.tree, &report, 20);

        let root = folder.path().display();
        let expected = format!(
            "1. 2 files of 3.0 MiB each, 3.0 MiB recoverable\n  \
             * {root}\\big.bin  (proposed to stay: "
        );
        assert!(shown.starts_with(&expected), "{shown}");
        assert!(
            shown.contains(&format!("\n    {root}\\deeper\\big copy.bin\n")),
            "{shown}"
        );
        assert!(
            shown.contains("2. 3 files of 1.0 MiB each, 2.0 MiB recoverable"),
            "{shown}"
        );
        assert!(
            shown.ends_with("\n2 groups, 5.0 MiB recoverable in all\n"),
            "{shown}"
        );
        assert!(!shown.contains("alone.bin"), "{shown}");
        assert_eq!(
            order,
            report
                .groups
                .iter()
                .map(|group| group.recoverable)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn json_has_the_groups_asked_for_and_the_totals_of_all() {
        let folder = files();
        let (outcome, report) = found(folder.path());

        let value = value(&outcome.tree, &report, 1);

        assert_eq!(
            (&value["format"], &value["command"]),
            (&json!(1), &json!("duplicates"))
        );
        assert_eq!(value["group_count"], 2);
        assert_eq!(value["recoverable"], 5 * MIB as u64);
        assert_eq!(value["unread"], 0);
        let groups = value["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        let group = &groups[0];
        assert_eq!(group["kind"], "files");
        assert_eq!(group["logical"], 3 * MIB as u64);
        assert!(group["size"].is_null());
        assert_eq!(group["recoverable"], 3 * MIB as u64);
        assert_eq!(group["digest"].as_str().unwrap().len(), 64);
        assert_eq!(group["keep"], group["members"][0]);
        assert_eq!(group["members"].as_array().unwrap().len(), 2);
        assert_eq!(group["reason"], "shortest_path");
        let one_shown = text(&outcome.tree, &report, 1);
        assert!(one_shown.ends_with("in all, 1 shown\n"), "{one_shown}");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_counted() {
        let folder = files();
        let (outcome, platform) = scan(folder.path());
        // Held so that nothing else can read it.
        let held = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(folder.path().join("big.bin"))
            .unwrap();
        let source = DupeSource::new(&platform, &outcome.tree);

        let searched = search(
            &outcome.tree,
            &source,
            &Options::default(),
            None,
            outcome.meta.volume_id,
            &Progress::default(),
        );

        drop(held);
        let report = searched.report.unwrap();
        assert_eq!(report.unread.len(), 1);
        let shown = text(&outcome.tree, &report, 20);
        assert!(shown.ends_with("\n1 file could not be read\n"), "{shown}");
    }

    #[test]
    fn the_copies_after_the_one_to_stay_are_in_the_order_of_their_paths() {
        let folder = files();
        let (outcome, mut report) = found(folder.path());
        let three = |report: &Report| {
            let group = report.groups.iter().find(|g| g.members.len() == 3).unwrap();
            paths(&outcome.tree, group)
        };
        let listed = three(&report);

        for group in &mut report.groups {
            group.members.reverse();
        }

        assert_eq!(three(&report), listed);
        assert!(listed[1].ends_with("\\b.bin"), "{listed:?}");
        assert!(listed[2].ends_with("\\c.bin"), "{listed:?}");
    }

    #[test]
    fn a_search_that_counts_nothing_yet_says_that_it_prepares() {
        let progress = Progress::default();
        assert_eq!(search_line(&progress), "Preparing the search");
        progress.set_bytes_total(2048);
        assert_ne!(search_line(&progress), "Preparing the search");
    }
}
