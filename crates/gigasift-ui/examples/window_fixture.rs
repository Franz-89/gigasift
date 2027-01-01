#[cfg(windows)]
use gigasift_actions::{
    Action, Ending, Failure, History, Irrevocable, Logged, NoBin, PlaceKind, Request, Skip, Status,
    removal_changes,
};
#[cfg(windows)]
use gigasift_app::{
    change_journal::{ChangeJournal, Enlargement, JournalError, VolumeJournal},
    display::display_name,
    host::{
        Host, HostError, LocalDateTime, OpenedScan, ScanSignals, ScanTarget, SkippedVolume,
        VolumeInfo, VolumeKey, VolumeKind, VolumeListing, VolumeSkipReason,
    },
    removal::{
        FinalItem, FollowUp, FollowUpDetails, ItemFate, RemovalConsent, RemovalError, RemovalMode,
        RemovalResult, ResultItem, ReviewDetails, ReviewRefusal, ReviewRow, describe_plan,
    },
    suggest::Suggester,
    text::{Locale, freed_fate},
};
#[cfg(windows)]
use gigasift_core::{
    change::{Change, OwnedLink, OwnedRecord},
    record::{Flags, Link, Record},
    scan::{Method, Progress, ScanOutcome},
    snapshot::SnapshotMeta,
    tree::TreeBuilder,
};
#[cfg(windows)]
use std::{io, sync::Arc, thread, time::Duration};
#[cfg(windows)]
#[path = "support/duplicates.rs"]
mod duplicates;
#[cfg(windows)]
#[path = "support/map.rs"]
mod map;
#[path = "support/programs.rs"]
mod programs;
#[cfg(windows)]
#[path = "support/review.rs"]
mod review;
#[cfg(windows)]
#[path = "support/shrink.rs"]
mod shrink;
#[path = "support/suggestions.rs"]
mod suggestions;
#[cfg(windows)]
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

#[cfg(windows)]
fn main() -> io::Result<()> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    // As if the window had administrator rights.
    let admin = args.pop_if(|last| last == "--admin").is_some();
    let locale = match args.as_slice() {
        [] => Locale::En,
        [flag, locale] if flag == "--locale" && locale == "en" => Locale::En,
        [flag, locale] if flag == "--locale" && locale == "it" => Locale::It,
        _ => {
            return Err(io::Error::other(
                "usage: window_fixture [--locale it|en] [--admin]",
            ));
        }
    };
    // SAFETY: No window exists yet. The program itself has this in its manifest, which examples lack.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    gigasift_ui::run_window(fixture_host(admin), locale)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The window fixture runs on Windows.");
}

#[cfg(windows)]
#[derive(Default)]
struct Fixture {
    /// Shared with what compresses, on a thread of its own.
    edits: shrink::Edits,
    archives_created: u64,
    /// What the last action put in the simulated Bin, and what that did not take.
    last: Vec<FinalItem>,
    history: History,
    /// How far a change journal can grow, if the window is to have administrator rights.
    journal: Option<u64>,
}

#[cfg(windows)]
const REVIEW_SAMPLE: u64 = 1_000_000;

#[cfg(windows)]
const DRIVES: [(&str, &str, &str); 3] = [
    ("V:", "Paper Moons", "NTFS"),
    ("W:", "Weather Kites", "NTFS"),
    ("X:", "Tin Boats", "exFAT"),
];

#[cfg(windows)]
fn fixture_host(admin: bool) -> Box<dyn Host> {
    Box::new(Fixture {
        journal: admin.then_some(32 << 20),
        history: review::history(),
        ..Fixture::default()
    })
}

#[cfg(windows)]
impl Fixture {
    fn record(&mut self, path: &[Vec<u8>], action: Action, size: u64, status: &Status) {
        let ending = match status {
            Status::InBin => Ending::InBin,
            Status::Deleted => Ending::Deleted,
            Status::Partial { left } => Ending::Partial { left: *left },
            Status::SetAside(why) => Ending::SetAside(*why),
            Status::Skipped(why) => Ending::Skipped(why.clone()),
            Status::Failed(why) => Ending::Failed(why.clone()),
            Status::NotReached => return,
        };
        let now = std::time::SystemTime::now();
        let started = now.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        self.history.operations.push(Logged {
            started,
            ended: Some(started),
            path: path.to_vec(),
            action,
            size,
            ending: Some(ending),
        });
    }

    fn offer(&self, report: &mut RemovalResult) {
        let count = |follow_up| {
            let items = self.last.iter();
            items.filter(|item| item.follow_up == follow_up).count() as u64
        };
        report.can_free = count(FollowUp::FreeFromBin);
        report.can_delete = count(FollowUp::DeleteSetAside);
    }

    fn scan_disk(
        &self,
        target: &ScanTarget,
        signals: ScanSignals,
        refresh: bool,
    ) -> Result<OpenedScan, HostError> {
        let mut opened = scan(target, signals, refresh)?;
        let tree = &mut opened.outcome.as_mut().unwrap().tree;
        let edits = self.edits.lock().unwrap();
        for (_, edit) in edits.iter().filter(|(source, _)| source == target) {
            tree.apply(edit);
        }
        Ok(opened)
    }
}

#[cfg(windows)]
impl Host for Fixture {
    fn volumes(&mut self) -> VolumeListing {
        let volumes = DRIVES
            .iter()
            .enumerate()
            .map(|(index, &(root, label, file_system))| VolumeInfo {
                key: VolumeKey::new(index as u64),
                root: root.into(),
                label: label.into(),
                file_system: file_system.into(),
                kind: VolumeKind::Fixed,
                total: 32 << 30,
                free: 24 << 30,
            })
            .collect();
        VolumeListing {
            volumes,
            skipped: vec![SkippedVolume {
                root: "Y:".into(),
                reason: VolumeSkipReason::Locked,
            }],
        }
    }

    fn is_elevated(&self) -> bool {
        self.journal.is_some()
    }

    fn change_journals(&mut self) -> Vec<VolumeJournal> {
        let of = |key, root: &str, journal| VolumeJournal {
            volume: VolumeKey::new(key),
            root: root.into(),
            free: 24 << 30,
            journal,
        };
        vec![
            of(
                0,
                "V:",
                Ok(ChangeJournal {
                    id: 1,
                    limit: self.journal.unwrap_or(0),
                }),
            ),
            of(1, "W:", Err(JournalError::Absent)),
        ]
    }

    fn enlarge_journal(&mut self, asked: &Enlargement) -> Result<ChangeJournal, JournalError> {
        asked.check(
            ChangeJournal {
                id: 1,
                limit: self.journal.unwrap_or(0),
            },
            24 << 30,
        )?;
        self.journal = Some(asked.to());
        Ok(ChangeJournal {
            id: 1,
            limit: asked.to(),
        })
    }

    fn open_scan(
        &mut self,
        target: &ScanTarget,
        signals: ScanSignals,
    ) -> Result<OpenedScan, HostError> {
        self.scan_disk(target, signals, false)
    }

    fn refresh_scan(
        &mut self,
        target: &ScanTarget,
        previous: &mut OpenedScan,
        signals: ScanSignals,
    ) -> Result<(), HostError> {
        *previous = self.scan_disk(target, signals, true)?;
        Ok(())
    }

    fn save_scan(&mut self, _: &mut OpenedScan) -> Result<(), HostError> {
        Ok(())
    }

    fn remove(
        &mut self,
        scan: &mut OpenedScan,
        requests: &[Request],
        _: &[gigasift_dupes::Group],
        mode: RemovalMode,
        progress: Arc<Progress>,
        review: &mut dyn FnMut(&ReviewDetails<'_, '_>) -> Option<RemovalConsent>,
    ) -> Result<Option<RemovalResult>, RemovalError> {
        for _ in 0..15 {
            if progress.is_cancelled() {
                return Err(RemovalError::Cancelled);
            }
            pause(Duration::from_millis(20));
        }
        let places = [
            (REVIEW_SAMPLE + 4, PlaceKind::Locked),
            (REVIEW_SAMPLE + 6, PlaceKind::Synced),
        ];
        let tree = &scan.outcome.as_ref().unwrap().tree;
        let mut approved = None;
        review::offer(scan, requests, &places, mode, &progress, &mut |details| {
            let consent = review(details)?;
            let plan = &details.prepared.plan;
            let description = describe_plan(plan, details.all_names);
            let items = plan.items().to_vec();
            let refused = details
                .zip_refusals
                .iter()
                .map(|(node, why)| {
                    ResultItem::refused(
                        tree.path(*node).into_iter().map(<[u8]>::to_vec).collect(),
                        &why.into(),
                    )
                })
                .collect::<Vec<_>>();
            approved = Some((description, items, refused));
            Some(consent)
        })?;
        let Some((description, items, mut refused)) = approved else {
            return Ok(None);
        };
        refused.extend(description.refused.into_iter().map(|(path, reason)| {
            ResultItem::refused(path.unwrap_or_default(), &ReviewRefusal::Plan(reason))
        }));
        let mut result = RemovalResult {
            undone: refused.len() as u64,
            executed: true,
            ..Default::default()
        };
        self.last.clear();
        let mut moved = Vec::new();
        let mut archives = Vec::new();
        let mut cleared = Vec::with_capacity(items.len());
        for (index, (item, shown)) in items.iter().zip(description.items).enumerate() {
            for _ in 0..(150 / items.len()).max(10) {
                if progress.is_cancelled() {
                    break;
                }
                pause(Duration::from_millis(20));
            }
            let cancelled = progress.is_cancelled();
            result.cancelled |= cancelled;
            let busy = tree.name(item.node) == b"Delivery copy in use";
            let ready = item.after.iter().all(|&before| cleared[before]);
            let status = if cancelled {
                Status::NotReached
            } else if !ready {
                Status::Skipped(Skip::NotCleared)
            } else if busy {
                Status::Skipped(Skip::Unreadable(Failure::InUse))
            } else if items.len() > 1 && index + 1 == items.len() {
                match mode {
                    RemovalMode::Recycle => Status::SetAside(NoBin::Full),
                    RemovalMode::Zip => Status::Skipped(Skip::NoBin(NoBin::Full)),
                }
            } else {
                Status::InBin
            };
            let in_bin = matches!(status, Status::InBin);
            cleared.push(in_bin);
            if in_bin {
                moved.push(item.node);
                result.completed += 1;
                result.in_bin += item.space;
            } else {
                result.undone += 1;
            }
            let set_aside = match status {
                Status::SetAside(why) => Some(why),
                _ => None,
            };
            if in_bin || set_aside.is_some() {
                self.last.push(FinalItem {
                    follow_up: match set_aside {
                        Some(_) => FollowUp::DeleteSetAside,
                        None => FollowUp::FreeFromBin,
                    },
                    path: shown.path.clone(),
                    space: item.space,
                    is_directory: tree.flags(item.node).contains(Flags::DIRECTORY),
                    zipped: matches!(item.action, Action::Zip { .. }),
                    warnings: Vec::new(),
                    refused_by_bin: set_aside,
                });
            }
            self.record(&shown.path, item.action, item.space, &status);
            let mut row = ResultItem::status(shown.path, &status);
            if let Action::Zip { archive } = item.action
                && !cancelled
                && ready
                && !busy
            {
                let mut name = tree.name(item.node).to_vec();
                name.extend_from_slice(b".zip");
                let parent = tree.parent(item.node).unwrap();
                let mut zip = Vec::new();
                for part in tree
                    .path(parent)
                    .into_iter()
                    .chain(std::iter::once(name.as_slice()))
                {
                    zip.push(display_name(part));
                }
                row.archive = Some(zip.join("\\").into());
                result.written += archive;
                archives.push(Change::Set(OwnedRecord {
                    file_id: REVIEW_SAMPLE + 100 + self.archives_created,
                    links: vec![OwnedLink {
                        parent_id: tree.file_id(parent),
                        name,
                    }],
                    logical: archive,
                    allocated: archive,
                    modified: 1_589_448_600,
                    flags: Flags::default(),
                }));
                self.archives_created += 1;
            }
            result.rows.push(row);
            if !cancelled {
                progress.add_items(1);
            }
        }
        for (path, item) in description.included {
            result
                .rows
                .push(ResultItem::included(path, &result.rows[item]));
        }
        result.in_bin += description
            .shared
            .iter()
            .filter(|shared| shared.items.iter().all(|&item| cleared[item]))
            .map(|shared| shared.allocated)
            .sum::<u64>();
        result.in_bin_at_most = !description.all_names && result.in_bin > 0;
        result.rows.extend(refused);
        self.offer(&mut result);
        let mut changes = removal_changes(tree, moved.into_iter());
        changes.extend(archives);
        let edit = (scan.target.clone(), changes);
        self.edits.lock().unwrap().push(edit);
        Ok(Some(result))
    }

    fn follow_up(
        &mut self,
        scan: &OpenedScan,
        follow_up: FollowUp,
        report: &mut RemovalResult,
        progress: Arc<Progress>,
        review: &mut dyn FnMut(&FollowUpDetails) -> Option<Irrevocable>,
    ) -> Result<bool, RemovalError> {
        let chosen: Vec<_> = self
            .last
            .iter()
            .filter(|item| item.follow_up == follow_up)
            .cloned()
            .collect();
        let details = FollowUpDetails {
            follow_up,
            actions: chosen.len() as u64,
            space: chosen.iter().map(|item| item.space).sum(),
            rows: chosen.iter().cloned().map(ReviewRow::Final).collect(),
            all_names: true,
        };
        if review(&details).is_none() {
            return Ok(false);
        }
        report.begin_follow_up();
        let tree = &scan.outcome.as_ref().unwrap().tree;
        let mut deleted = Vec::new();
        for item in &chosen {
            for _ in 0..(150 / chosen.len()).max(10) {
                if progress.is_cancelled() {
                    break;
                }
                pause(Duration::from_millis(20));
            }
            if progress.is_cancelled() {
                report.cancelled = true;
                break;
            }
            let mut names = item.path.iter().skip(1);
            deleted.extend(names.try_fold(tree.root(), |parent, name| {
                tree.children(parent).find(|&node| tree.name(node) == name)
            }));
            let status = Status::Deleted;
            let action = match follow_up {
                FollowUp::FreeFromBin => Action::DeleteFromBin,
                FollowUp::DeleteSetAside => Action::DeleteForGood,
            };
            self.record(&item.path, action, item.space, &status);
            report.update(&item.path, |row| {
                row.follow(
                    freed_fate(&status),
                    ItemFate::from_bin(&status),
                    &status,
                    |_, _| None,
                );
            });
            report.freed += item.space;
            if follow_up == FollowUp::FreeFromBin {
                report.in_bin = report.in_bin.saturating_sub(item.space);
            }
            self.last.retain(|kept| kept.path != item.path);
            progress.add_items(1);
        }
        report.settle();
        self.offer(report);
        if follow_up == FollowUp::DeleteSetAside {
            let changes = removal_changes(tree, deleted.into_iter());
            let edit = (scan.target.clone(), changes);
            self.edits.lock().unwrap().push(edit);
        }
        Ok(true)
    }

    fn finder(&self) -> Box<dyn gigasift_app::duplicates::Finder> {
        Box::new(duplicates::Demo {
            step: Duration::from_millis(700),
        })
    }

    fn programs(&self) -> Box<dyn gigasift_app::programs::Programs> {
        Box::new(programs::Demo::new(Duration::from_millis(1500)))
    }

    /// Where the disk of the demo is NTFS.
    fn shrinker(&self, scan: &OpenedScan) -> Option<Box<dyn gigasift_app::shrink::Shrinker>> {
        let can = match &scan.target {
            ScanTarget::Volume { key } => {
                let mut drives = DRIVES.iter().enumerate();
                let drive = drives.find(|(index, _)| VolumeKey::new(*index as u64) == *key);
                drive.is_some_and(|(_, (_, _, file_system))| *file_system == "NTFS")
            }
            ScanTarget::Folder { .. } => true,
        };
        can.then(|| {
            Box::new(shrink::Demo {
                step: Duration::from_millis(600),
                edits: Arc::clone(&self.edits),
                program_folders: vec![r"V:\Programs".into()],
            }) as _
        })
    }

    fn previewer(&self) -> Box<dyn gigasift_app::duplicates::Previewer> {
        Box::new(duplicates::Pictures)
    }

    fn suggester(&self) -> Box<dyn Suggester> {
        Box::new(suggestions::Demo {
            step: Duration::from_secs(2),
        })
    }

    fn action_history(&self) -> Result<History, HostError> {
        Ok(self.history.clone())
    }

    fn close_removal_result(&mut self) {
        self.last.clear();
    }

    fn display_path(&self, parts: &[Vec<u8>]) -> String {
        parts
            .iter()
            .map(|name| display_name(name))
            .collect::<Vec<_>>()
            .join("\\")
    }

    fn local_date(&self, _: i64) -> Option<LocalDateTime> {
        Some(LocalDateTime {
            year: 2020,
            month: 5,
            day: 14,
            hour: 9,
            minute: 30,
        })
    }
}

/// What makes the demo slow enough to be watched. The tests need not wait for it.
#[cfg(windows)]
fn pause(time: Duration) {
    if !cfg!(test) {
        thread::sleep(time);
    }
}

#[cfg(all(test, windows))]
#[test]
fn fixture_exercises_the_whole_removal_flow_in_memory() {
    use gigasift_actions::Choice;

    struct Demo {
        host: Fixture,
        target: ScanTarget,
        opened: OpenedScan,
    }

    impl Demo {
        fn signals() -> ScanSignals {
            ScanSignals {
                progress: Arc::default(),
                fallback: std::sync::mpsc::channel().0,
            }
        }

        fn new(drive: u64) -> Self {
            let mut host = Fixture::default();
            let key = VolumeKey::new(drive);
            let target = ScanTarget::Volume { key };
            let opened = host.open_scan(&target, Self::signals()).unwrap();
            Self {
                host,
                target,
                opened,
            }
        }

        fn there(&self, offset: u64) -> bool {
            let tree = &self.opened.outcome.as_ref().unwrap().tree;
            !tree.nodes_of(REVIEW_SAMPLE + offset).is_empty()
        }

        /// The files with these offsets from the first sample. `None` if the person said no.
        fn remove(
            &mut self,
            offsets: &[u64],
            mode: RemovalMode,
            answer: impl Fn(&Progress) -> bool,
        ) -> Option<RemovalResult> {
            let tree = &self.opened.outcome.as_ref().unwrap().tree;
            let requests: Vec<_> = offsets
                .iter()
                .map(|offset| Request {
                    node: tree.nodes_of(REVIEW_SAMPLE + offset)[0],
                    choice: Choice::Recycle,
                })
                .collect();
            let progress = Arc::new(Progress::default());
            let asked = Arc::clone(&progress);
            let review = &mut |_: &ReviewDetails<'_, '_>| {
                answer(&asked).then(RemovalConsent::confirmed_by_user)
            };
            self.host
                .remove(&mut self.opened, &requests, &[], mode, progress, review)
                .unwrap()
        }

        fn follow_up(&mut self, kind: FollowUp, report: &mut RemovalResult, yes: bool) -> bool {
            let review = &mut |details: &FollowUpDetails| {
                assert_eq!(details.actions, 1);
                yes.then(Irrevocable::confirmed_by_user)
            };
            self.host
                .follow_up(&self.opened, kind, report, Arc::default(), review)
                .unwrap()
        }

        fn refresh(&mut self) -> Result<(), HostError> {
            self.host
                .refresh_scan(&self.target, &mut self.opened, Self::signals())
        }
    }

    let counts = |report: &RemovalResult| (report.completed, report.can_free, report.can_delete);
    let yes = |_: &Progress| true;
    let mut demo = Demo::new(2);

    // A no at the first list changes nothing.
    assert!(demo.remove(&[8], RemovalMode::Recycle, |_| false).is_none());
    let untouched = demo.host.edits.lock().unwrap().is_empty();
    assert!(untouched && demo.host.history.operations.is_empty());

    // A nested file goes to the Bin, which refuses the last one. The protected folder stays.
    let mut report = demo.remove(&[1, 4, 8], RemovalMode::Recycle, yes).unwrap();
    assert_eq!(counts(&report), (1, 1, 1));
    // The one set aside, the protected folder and the file that the demo adds from it.
    assert_eq!(report.undone, 3);
    demo.refresh().unwrap();
    assert!(!demo.there(1) && demo.there(4) && demo.there(8));

    // Each of the two permanent actions deletes only after its own yes.
    for kind in [FollowUp::FreeFromBin, FollowUp::DeleteSetAside] {
        let freed = report.freed;
        assert!(!demo.follow_up(kind, &mut report, false));
        assert_eq!(report.freed, freed);
        assert!(demo.follow_up(kind, &mut report, true));
        assert!(report.freed > freed);
    }
    assert_eq!((report.can_free, report.can_delete), (0, 0));
    demo.refresh().unwrap();
    assert!(!demo.there(8));

    // What is in use stays, and so does all that a cancelled zip had not reached.
    let report = demo.remove(&[2], RemovalMode::Recycle, yes).unwrap();
    assert_eq!((counts(&report), report.undone), ((0, 0, 0), 1));
    let stop = |progress: &Progress| {
        progress.cancel();
        true
    };
    let report = demo.remove(&[0], RemovalMode::Zip, stop).unwrap();
    assert!(report.cancelled && report.written == 0);
    assert_eq!(counts(&report), (0, 0, 0));
    let report = demo.remove(&[0], RemovalMode::Zip, yes).unwrap();
    assert!(report.completed == 1 && report.written > 0 && report.in_bin == 0);
    demo.refresh().unwrap();
    assert!(!demo.there(0) && demo.there(2) && demo.there(100));

    // Two of the first action, one for each permanent one, one in use and one zip.
    let history = demo.host.action_history().unwrap();
    assert_eq!(history.operations.len(), 6);
    assert!(
        history
            .operations
            .iter()
            .all(|entry| entry.ending.is_some())
    );

    // The result does not depend on a refresh that fails.
    let mut demo = Demo::new(1);
    let report = demo.remove(&[8], RemovalMode::Recycle, yes).unwrap();
    assert_eq!(counts(&report), (1, 1, 0));
    assert!(matches!(demo.refresh(), Err(HostError::AccessDenied)));
}

#[cfg(all(test, windows))]
#[test]
fn demo_refreshes_the_simulated_disk_after_a_partial_zip() {
    let mut host = Fixture::default();
    let target = ScanTarget::Volume {
        key: VolumeKey::new(2),
    };
    let signals = || ScanSignals {
        progress: Arc::new(Progress::default()),
        fallback: std::sync::mpsc::channel().0,
    };
    let mut opened = host.open_scan(&target, signals()).unwrap();
    let tree = &opened.outcome.as_ref().unwrap().tree;
    let requests = [REVIEW_SAMPLE, REVIEW_SAMPLE + 2].map(|id| Request {
        node: tree.nodes_of(id)[0],
        choice: gigasift_actions::Choice::Recycle,
    });
    let report = host
        .remove(
            &mut opened,
            &requests,
            &[],
            RemovalMode::Zip,
            Arc::new(Progress::default()),
            &mut |_| Some(RemovalConsent::confirmed_by_user()),
        )
        .unwrap()
        .unwrap();
    assert_eq!(report.completed, 1);
    assert!(report.undone > 0 && report.written > 0);
    host.refresh_scan(&target, &mut opened, signals()).unwrap();
    let tree = &opened.outcome.as_ref().unwrap().tree;
    assert!(tree.nodes_of(REVIEW_SAMPLE).is_empty());
    assert!(tree.nodes_of(REVIEW_SAMPLE + 1).is_empty());
    assert_eq!(tree.nodes_of(REVIEW_SAMPLE + 2).len(), 1);
    let zip = tree.nodes_of(REVIEW_SAMPLE + 100);
    assert_eq!(zip.len(), 1);
    assert!(tree.name(zip[0]).ends_with(b".zip"));
    assert_eq!(tree.own(zip[0]).logical, report.written);
}

#[cfg(windows)]
fn scan(target: &ScanTarget, signals: ScanSignals, refresh: bool) -> Result<OpenedScan, HostError> {
    let drive = match target {
        ScanTarget::Volume { key } => Some(
            DRIVES
                .iter()
                .enumerate()
                .find(|(index, _)| VolumeKey::new(*index as u64) == *key)
                .ok_or(HostError::NotFound)?,
        ),
        ScanTarget::Folder { .. } => None,
    };
    let progress = signals.progress;
    let check = || {
        if progress.is_cancelled() {
            Err(HostError::Cancelled)
        } else {
            Ok(())
        }
    };
    let wide = drive.is_some_and(|(index, _)| index == 0);
    let limit = if wide { 300_000 } else { 200 };
    let root = drive.map_or("Sample folder", |(_, (root, _, _))| root);
    let mut builder = TreeBuilder::new(1, root.as_bytes());
    for (offset, parent, name, size, flags) in [
        (
            0,
            1,
            "Winter workshop illustrations and original source materials for the travelling exhibition",
            0,
            Flags::DIRECTORY,
        ),
        (1, REVIEW_SAMPLE, "Plate proofs", 6 << 30, Flags::default()),
        (2, 1, "Delivery copy in use", 0, Flags::DIRECTORY),
        (
            3,
            REVIEW_SAMPLE + 2,
            "Catalog plates",
            3 << 30,
            Flags::default(),
        ),
        (4, 1, "Protected studio files", 0, Flags::DIRECTORY),
        (5, REVIEW_SAMPLE + 4, "Settings", 2 << 30, Flags::default()),
        (6, 1, "Cloud working copies", 0, Flags::DIRECTORY),
        (7, REVIEW_SAMPLE + 6, "Synced proof", 1 << 30, Flags::CLOUD),
        (
            8,
            1,
            "Single contact sheet.jpg",
            512 << 20,
            Flags::default(),
        ),
        (9, 1, "Shared prints", 0, Flags::DIRECTORY),
        (10, 1, "Reference prints", 0, Flags::DIRECTORY),
    ] {
        add(
            &mut builder,
            REVIEW_SAMPLE + offset,
            parent,
            name.as_bytes(),
            size,
            flags,
        );
    }
    builder.add(&Record {
        file_id: REVIEW_SAMPLE + 11,
        links: &[
            Link {
                parent_id: REVIEW_SAMPLE + 9,
                name: b"Print.png",
            },
            Link {
                parent_id: REVIEW_SAMPLE + 10,
                name: b"Reference.png",
            },
        ],
        logical: 768 << 20,
        allocated: 768 << 20,
        modified: 1_589_448_600,
        flags: Flags::default(),
    });
    suggestions::add_items(&mut builder);
    programs::add_items(&mut builder);
    duplicates::add_items(&mut builder);
    map::add_items(&mut builder);
    progress.set_bytes_total(limit * 4096);
    for batch in 0..20 {
        check()?;
        pause(Duration::from_millis(100));
        check()?;
        if refresh && batch == 4 && drive.is_some_and(|(index, _)| index == 1) {
            return Err(HostError::AccessDenied);
        }
        let batch_size = limit / 20;
        for index in batch * batch_size..(batch + 1) * batch_size {
            let name = format!("Lantern {index:06}.txt");
            let (name, flags) = match index {
                0 => (b"Deep branch".as_slice(), Flags::DIRECTORY),
                1 => (b"Empty folder".as_slice(), Flags::DIRECTORY),
                2 => (b"Unreadable folder".as_slice(), Flags::DIRECTORY),
                3 => (b"Odd\x1b\xe2\x80\xaename.txt".as_slice(), Flags::default()),
                _ => (name.as_bytes(), Flags::default()),
            };
            let size = if flags.contains(Flags::DIRECTORY) {
                0
            } else {
                (1 + index % 151) * 4096
            };
            add(&mut builder, index + 2, 1, name, size, flags);
        }
        progress.add_items(batch_size);
        progress.add_bytes(batch_size * 4096);
    }
    let mut parent = 2;
    for level in 0..24 {
        let id = limit + 2 + level;
        let name = format!("Level {:02}", level + 1);
        add(
            &mut builder,
            id,
            parent,
            name.as_bytes(),
            0,
            Flags::DIRECTORY,
        );
        parent = id;
    }
    add(
        &mut builder,
        parent + 1,
        parent,
        b"Hidden lantern.txt",
        4096,
        Flags::default(),
    );
    if refresh {
        add(
            &mut builder,
            parent + 2,
            1,
            b"Fresh report.txt",
            1 << 20,
            Flags::default(),
        );
    }
    let tree = builder.try_finish(check)?;
    let unreadable_folders = tree.nodes_of(4);
    Ok(OpenedScan {
        target: target.clone(),
        outcome: Some(ScanOutcome {
            tree,
            meta: SnapshotMeta {
                volume_id: 0,
                taken_at: 1_589_448_600,
                cursor: vec![],
            },
            method: Method::Walk,
            unreadable: 1,
            unreadable_folders,
        }),
        full_scan_reason: None,
        used_bytes: None,
        save_due: false,
        save_history: Default::default(),
    })
}

#[cfg(windows)]
fn add(
    builder: &mut TreeBuilder,
    file_id: u64,
    parent_id: u64,
    name: &[u8],
    size: u64,
    flags: Flags,
) {
    builder.add(&Record {
        file_id,
        links: &[Link { parent_id, name }],
        logical: size,
        allocated: size,
        modified: 1_589_448_600,
        flags,
    });
}
