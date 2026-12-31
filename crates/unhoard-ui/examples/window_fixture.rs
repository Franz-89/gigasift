#[cfg(windows)]
use std::{io, sync::Arc, thread, time::Duration};
#[cfg(windows)]
use unhoard_actions::{PlaceKind, Request};
#[cfg(windows)]
use unhoard_app::{
    display::display_name,
    host::{
        Host, HostError, LocalDateTime, OpenedScan, ScanSignals, ScanTarget, SkippedVolume,
        VolumeInfo, VolumeKey, VolumeKind, VolumeListing, VolumeSkipReason,
    },
    removal::{RemovalConsent, RemovalError, RemovalMode, RemovalResult, ReviewDetails},
    text::Locale,
};
#[cfg(windows)]
use unhoard_core::{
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
struct Fixture {}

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
        scan(target, signals, false)
    }

    fn refresh_scan(
        &mut self,
        target: &ScanTarget,
        previous: &mut OpenedScan,
        signals: ScanSignals,
    ) -> Result<(), HostError> {
        *previous = scan(target, signals, true)?;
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
        let mut actions = 0;
        let mut refused = 0;
        let confirmed = review::offer(scan, requests, &places, mode, &progress, &mut |details| {
            actions = details.prepared.plan.items().len() as u64;
            refused = (details.prepared.plan.refused().len() + details.zip_refusals.len()) as u64;
            review(details)
        })?;
        if !confirmed {
            return Ok(None);
        }
        let mut result = RemovalResult {
            undone: actions + refused,
            ..Default::default()
        };
        for item in 0..actions {
            for _ in 0..(150 / actions).max(10) {
                if progress.is_cancelled() {
                    result.cancelled = true;
                    return Ok(Some(result));
                }
                thread::sleep(Duration::from_millis(20));
            }
            if item + 1 < actions {
                result.completed += 1;
                result.undone -= 1;
            }
            progress.add_items(1);
        }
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
