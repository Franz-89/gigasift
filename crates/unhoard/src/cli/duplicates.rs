//! `unhoard duplicates`: the search for files and folders with the same content.

use std::cmp::Reverse;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;

use serde_json::{Value, json};
use unhoard_core::scan::Progress;
use unhoard_core::tree::{NodeId, Tree};
use unhoard_dupes::{Group, Options, Report, Source, find};
use unhoard_rules::project_internals;
use unhoard_win::act::places::protected_places;
use unhoard_win::act::{DupeSource, WinPlatform, excluded_from_chosen_folder};
use unhoard_win::facts::folders_of_passage;
use unhoard_win::fingerprints::Fingerprints;
use unhoard_win::locate::{Refusal, loses_a_name};
use unhoard_win::scanner::Target;
use unhoard_win::store::Store;
use unhoard_win::volume::{DriveKind, Volume, volume_of};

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

/// Files read at once from a disk that can serve them together.
const SOLID_STATE_READERS: NonZeroUsize = NonZeroUsize::new(4).unwrap();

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
    let protected = match protected_places(tree, &root) {
        Ok(protected) => protected,
        Err(error) => return Ok(failed(&words::places_error(&error))),
    };
    let chosen = match excluded_from_chosen_folder(tree, &protected) {
        Ok(chosen) => chosen,
        Err(why) => return Ok(failed(words::left_out(why))),
    };
    if chosen.left_out_place {
        warn(words::SEARCHING_LEFT_OUT);
    }
    let volume_id = outcome.meta.volume_id;
    let platform = match WinPlatform::new(&root, tree, volume_id, outcome.method) {
        Ok(platform) => platform,
        Err(error) => return Ok(failed(&error.to_string())),
    };
    let transient = folders_of_passage(tree, &root);
    // Copies that tools make inside projects are theirs, not the user's. The chosen folder is
    // searched whatever it is.
    let mut internals = project_internals(tree);
    internals.retain(|&node| node != tree.root());
    if !internals.is_empty() {
        warn(words::PROJECT_INTERNALS_LEFT_OUT);
    }
    let excluded = [chosen.excluded.as_slice(), &internals].concat();
    let options = Options {
        excluded: &excluded,
        unreadable: &outcome.unreadable_folders,
        transient: &transient,
        min_size: args.min_size.unwrap_or(Options::default().min_size),
        readers: readers(volume_of(&root).ok().as_ref()),
        ..Options::default()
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
        warn(&words::fingerprints_not_saved(why));
    }
    let Some(report) = searched.report else {
        let stopped = if searched.kept {
            words::SEARCH_STOPPED_AND_KEPT
        } else {
            words::SEARCH_STOPPED
        };
        say(&format!("unhoard: {stopped}"));
        return Ok(Exit::NotConfirmed);
    };
    if let Some(removal) = &args.delete {
        if !report.unread.is_empty() {
            say(&words::unread_files(report.unread.len()));
        }
        let places = protected.places;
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

struct Searched {
    /// `None` if the search was stopped.
    report: Option<Report>,
    /// Whether there is something for the next search. Not on a disk whose file ids do not last.
    kept: bool,
    /// Why what was learned could not be saved.
    unsaved: Option<String>,
}

/// Searches with what earlier searches of the volume learned, and keeps what this one did,
/// also when it is stopped, if that is anything new.
fn search<S: Source>(
    tree: &Tree,
    source: &S,
    options: &Options<'_>,
    saved: Option<&Fingerprints>,
    volume_id: u64,
    progress: &Progress,
) -> Searched {
    let known = saved.map_or_else(Vec::new, |saved| saved.load(volume_id));
    let (report, learned) = match find(tree, source, options, &known, progress) {
        Ok(mut report) => {
            let learned = std::mem::take(&mut report.fingerprints);
            (Some(report), learned)
        }
        Err(cancelled) => (None, cancelled.fingerprints),
    };
    let unsaved = match saved {
        _ if learned == known => None,
        Some(saved) => saved
            .save(volume_id, &learned)
            .err()
            .map(|error| error.to_string()),
        None => Some(words::NO_LOCAL_APP_DATA.to_string()),
    };
    Searched {
        report,
        // Nothing is saved for a volume without a number.
        kept: unsaved.is_none() && !learned.is_empty() && volume_id != 0,
        unsaved,
    }
}

/// One file at a time unless the disk is known to serve several as fast.
fn readers(volume: Option<&Volume>) -> NonZeroUsize {
    match volume {
        Some(volume) if volume.kind != DriveKind::Network && volume.rotational == Some(false) => {
            SOLID_STATE_READERS
        }
        _ => NonZeroUsize::MIN,
    }
}

fn warn(text: &str) {
    say(&format!("unhoard: warning: {}", printable(text)));
}

fn failed(why: &str) -> Exit {
    say(&format!("unhoard: {}", printable(why)));
    Exit::Failed
}

/// The groups to show, those that give back the most first. The order of the report is the
/// one in which copies can be deleted, so it is left as it is.
pub(super) fn shown(report: &Report, top: usize) -> Vec<&Group> {
    let mut groups: Vec<&Group> = report.groups.iter().collect();
    groups.sort_by_key(|group| Reverse(group.recoverable));
    groups.truncate(top);
    groups
}

/// The paths of a group, the copy proposed to stay first and the others in their order: that
/// of the ids can change from one scan to the next.
pub(super) fn ordered(tree: &Tree, group: &Group) -> Vec<(NodeId, String)> {
    let others = group.members.iter().filter(|&&node| node != group.keep);
    let mut copies: Vec<(NodeId, String)> =
        others.map(|&node| (node, full_path(tree, node))).collect();
    copies.sort_unstable_by(|a, b| a.1.cmp(&b.1));
    copies.insert(0, (group.keep, full_path(tree, group.keep)));
    copies
}

fn paths(tree: &Tree, group: &Group) -> Vec<String> {
    let copies = ordered(tree, group).into_iter();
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    use tempfile::TempDir;
    use unhoard_core::scan::{ScanOutcome, Scanner};
    use unhoard_dupes::Stamp;
    use unhoard_win::act::DupeFile;
    use unhoard_win::walk::WalkScanner;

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

    /// Cancels the search when it opens its file number `stop_at`.
    struct Stopping<'a> {
        source: DupeSource<'a>,
        opened: AtomicUsize,
        stop_at: usize,
        progress: &'a Progress,
    }

    impl Source for Stopping<'_> {
        type File = DupeFile;

        fn open(&self, node: NodeId) -> io::Result<DupeFile> {
            if self.opened.fetch_add(1, Ordering::Relaxed) + 1 == self.stop_at {
                self.progress.cancel();
            }
            self.source.open(node)
        }

        fn stamp(&self, file: &DupeFile) -> io::Result<Stamp> {
            self.source.stamp(file)
        }

        fn modified(&self, stamp: &Stamp) -> i64 {
            self.source.modified(stamp)
        }

        fn lasting_id(&self, file_id: u64) -> bool {
            self.source.lasting_id(file_id)
        }

        fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>> {
            self.source.list(node)
        }

        fn has_extra_data(&self, node: NodeId) -> io::Result<bool> {
            self.source.has_extra_data(node)
        }
    }

    #[test]
    fn a_stopped_search_keeps_what_it_read_and_the_next_does_not_read_it_again() {
        let folder = files();
        let data = tempfile::tempdir().unwrap();
        let saved = Fingerprints {
            dir: data.path().join("Unhoard").join("fingerprints"),
        };
        let (outcome, platform) = scan(folder.path());
        let volume_id = outcome.meta.volume_id;
        let options = Options::default();
        let read_by = |saved: Option<&Fingerprints>| {
            let progress = Progress::default();
            let source = DupeSource::new(&platform, &outcome.tree);
            let searched = search(
                &outcome.tree,
                &source,
                &options,
                saved,
                volume_id,
                &progress,
            );
            assert_eq!(searched.report.unwrap().groups.len(), 2);
            (progress.bytes_done(), searched.kept)
        };
        let (from_nothing, _) = read_by(None);

        let progress = Progress::default();
        let stopping = Stopping {
            source: DupeSource::new(&platform, &outcome.tree),
            opened: AtomicUsize::new(0),
            stop_at: 4,
            progress: &progress,
        };
        let searched = search(
            &outcome.tree,
            &stopping,
            &options,
            Some(&saved),
            volume_id,
            &progress,
        );

        assert!(searched.report.is_none());
        assert!(searched.kept);
        assert_eq!(searched.unsaved, None);
        assert!(!saved.load(volume_id).is_empty());
        let (resumed, _) = read_by(Some(&saved));
        assert!(resumed < from_nothing, "{resumed} of {from_nothing}");
        let (again, _) = read_by(Some(&saved));
        assert_eq!(again, 0);
    }

    #[test]
    fn a_search_that_learned_nothing_new_writes_nothing() {
        let folder = files();
        let data = tempfile::tempdir().unwrap();
        let saved = Fingerprints {
            dir: data.path().join("Unhoard").join("fingerprints"),
        };
        let (outcome, platform) = scan(folder.path());
        let volume_id = outcome.meta.volume_id;
        let source = DupeSource::new(&platform, &outcome.tree);
        let run = |min_size, saved: Option<&Fingerprints>| {
            let options = Options {
                min_size,
                ..Options::default()
            };
            let progress = Progress::default();
            search(
                &outcome.tree,
                &source,
                &options,
                saved,
                volume_id,
                &progress,
            )
        };
        let above_every_file = 100 * MIB as u64;

        // Nothing to compare: no file is made, and there is nothing to warn about.
        for saved in [Some(&saved), None] {
            let searched = run(above_every_file, saved);
            assert_eq!((searched.kept, searched.unsaved), (false, None));
        }
        assert!(!saved.dir.exists());

        assert!(run(1, Some(&saved)).kept);
        let file = fs::read_dir(&saved.dir).unwrap().next().unwrap().unwrap();
        // Held so that it cannot be replaced: writing it again would fail.
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(file.path())
            .unwrap();
        for min_size in [1, above_every_file] {
            let searched = run(min_size, Some(&saved));
            assert_eq!(
                (searched.kept, searched.unsaved),
                (true, None),
                "{min_size}"
            );
        }
        drop(held);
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
    fn only_a_solid_state_disk_of_this_computer_is_read_four_files_at_a_time() {
        let volume = |kind, rotational| Volume {
            root: r"C:\".to_string(),
            label: String::new(),
            file_system: "NTFS".to_string(),
            volume_id: 1,
            total: 0,
            free: 0,
            kind,
            rotational,
        };
        let of = |kind, rotational| readers(Some(&volume(kind, rotational))).get();

        assert_eq!(of(DriveKind::Fixed, Some(false)), 4);
        assert_eq!(of(DriveKind::Removable, Some(false)), 4);
        assert_eq!(of(DriveKind::Fixed, Some(true)), 1);
        assert_eq!(of(DriveKind::Fixed, None), 1);
        assert_eq!(of(DriveKind::Network, Some(false)), 1);
        assert_eq!(readers(None).get(), 1);
    }

    #[test]
    fn a_search_that_counts_nothing_yet_says_that_it_prepares() {
        let progress = Progress::default();
        assert_eq!(search_line(&progress), "Preparing the search");
        progress.set_bytes_total(2048);
        assert_ne!(search_line(&progress), "Preparing the search");
    }
}
