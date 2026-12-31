#[cfg(windows)]
use std::{io, sync::Arc, thread, time::Duration};
#[cfg(windows)]
use unhoard_actions::{Action, Failure, NoBin, PlaceKind, Request, Skip, Status, removal_changes};
#[cfg(windows)]
use unhoard_app::{
    display::display_name,
    host::{
        Host, HostError, LocalDateTime, OpenedScan, ScanSignals, ScanTarget, SkippedVolume,
        VolumeInfo, VolumeKey, VolumeKind, VolumeListing, VolumeSkipReason,
    },
    removal::{
        RemovalConsent, RemovalError, RemovalMode, RemovalResult, ResultItem, ReviewDetails,
        ReviewRefusal, describe_plan,
    },
    text::Locale,
};
#[cfg(windows)]
use unhoard_core::{
    change::{Change, OwnedLink, OwnedRecord},
    record::{Flags, Link, Record},
    scan::{Method, Progress, ScanOutcome},
    snapshot::SnapshotMeta,
    tree::TreeBuilder,
};
#[cfg(windows)]
#[path = "support/review.rs"]
mod review;
#[cfg(windows)]
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

#[cfg(windows)]
fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let locale = match args.as_slice() {
        [] => Locale::En,
        [flag, locale] if flag == "--locale" && locale == "en" => Locale::En,
        [flag, locale] if flag == "--locale" && locale == "it" => Locale::It,
        _ => return Err(io::Error::other("usage: window_fixture [--locale it|en]")),
    };
    // SAFETY: No window exists yet. The program itself has this in its manifest, which examples lack.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    unhoard_ui::run_window(fixture_host(), locale)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The window fixture runs on Windows.");
}

#[cfg(windows)]
#[derive(Default)]
struct Fixture {
    edits: Vec<(ScanTarget, Vec<Change>)>,
    archives_created: u64,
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
fn fixture_host() -> Box<dyn Host> {
    Box::new(Fixture::default())
}

#[cfg(windows)]
impl Fixture {
    fn scan_disk(
        &self,
        target: &ScanTarget,
        signals: ScanSignals,
        refresh: bool,
    ) -> Result<OpenedScan, HostError> {
        let mut opened = scan(target, signals, refresh)?;
        let tree = &mut opened.outcome.as_mut().unwrap().tree;
        for (_, edit) in self.edits.iter().filter(|(source, _)| source == target) {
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
        false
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
        mode: RemovalMode,
        progress: Arc<Progress>,
        review: &mut dyn FnMut(&ReviewDetails<'_, '_>) -> Option<RemovalConsent>,
    ) -> Result<Option<RemovalResult>, RemovalError> {
        for _ in 0..15 {
            if progress.is_cancelled() {
                return Err(RemovalError::Cancelled);
            }
            thread::sleep(Duration::from_millis(20));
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
        let mut moved = Vec::new();
        let mut archives = Vec::new();
        let mut cleared = Vec::with_capacity(items.len());
        for (index, (item, shown)) in items.iter().zip(description.items).enumerate() {
            for _ in 0..(150 / items.len()).max(10) {
                if progress.is_cancelled() {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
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
            let mut row = ResultItem::status(shown.path, &status);
            if let Action::Zip { archive } = item.action
                && !cancelled
                && ready
                && !busy
            {
                let mut name = tree.name(item.node).to_vec();
                name.extend_from_slice(b".zip");
                let parent = tree.parent(item.node).unwrap();
                let mut zip = std::path::PathBuf::new();
                for part in tree
                    .path(parent)
                    .into_iter()
                    .chain(std::iter::once(name.as_slice()))
                {
                    zip.push(display_name(part));
                }
                row.archive = Some(zip);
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
        let mut changes = removal_changes(tree, moved.into_iter());
        changes.extend(archives);
        self.edits.push((scan.target.clone(), changes));
        Ok(Some(result))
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
        choice: unhoard_actions::Choice::Recycle,
    });
    let report = host
        .remove(
            &mut opened,
            &requests,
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
    progress.set_bytes_total(limit * 4096);
    for batch in 0..20 {
        check()?;
        thread::sleep(Duration::from_millis(100));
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
