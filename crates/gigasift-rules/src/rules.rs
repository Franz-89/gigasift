//! What is worth proposing, in the order it is claimed. A new application is a
//! new entry here; the engine needs no change.
//!
//! A path lies below the folders of a place, one component for each level,
//! matched as [`crate::pattern`] tells.

use gigasift_core::record::Flags;
use gigasift_core::tree::NodeId;

use crate::engine::{Group, Run, Use};
use crate::pattern::matches;
use crate::types::PlaceKind::{
    self, LocalData, Profile, Programs, RoamingData, SharedData, Temp, Windows,
};
use crate::types::{Action, Level, RuleId, Thresholds};
use crate::{projects, still, system, user};

#[derive(Clone, Copy)]
pub(crate) enum Entry {
    Paths(Row),
    /// A rule with logic of its own.
    Custom(fn(&mut Run<'_>)),
}

/// What the last component of a path may be.
#[derive(Clone, Copy)]
enum Only {
    Files,
    Folders,
}

#[derive(Clone, Copy)]
pub(crate) struct Row {
    rule: RuleId,
    level: Level,
    app: Option<&'static str>,
    /// Executables that must all be closed.
    processes: &'static [&'static str],
    /// Days a node must have been still for more than.
    min_age: Option<fn(&Thresholds) -> u32>,
    place: PlaceKind,
    paths: &'static [&'static str],
    only: Only,
}

const ADOBE: &[&str] = &[
    "Adobe Premiere Pro.exe",
    "Adobe Premiere.exe",
    "AfterFX.exe",
    "Adobe Media Encoder.exe",
    "Adobe Audition.exe",
    "Adobe Prelude.exe",
];

const fn row(rule: RuleId, place: PlaceKind, paths: &'static [&'static str]) -> Row {
    Row {
        rule,
        level: Level::Safe,
        app: None,
        processes: &[],
        min_age: None,
        place,
        paths,
        only: Only::Folders,
    }
}

const fn browser(
    app: &'static str,
    processes: &'static [&'static str],
    place: PlaceKind,
    paths: &'static [&'static str],
) -> Entry {
    Entry::Paths(Row {
        app: Some(app),
        processes,
        ..row(RuleId::BrowserCache, place, paths)
    })
}

const fn app(
    app: &'static str,
    processes: &'static [&'static str],
    place: PlaceKind,
    paths: &'static [&'static str],
) -> Entry {
    Entry::Paths(Row {
        level: Level::Review,
        app: Some(app),
        processes,
        ..row(RuleId::AppCache, place, paths)
    })
}

const fn reports(place: PlaceKind, only: Only, paths: &'static [&'static str]) -> Entry {
    Entry::Paths(Row {
        only,
        min_age: Some(|t| t.report_days),
        ..row(RuleId::CrashReports, place, paths)
    })
}

/// The caches of every profile and the shared shader caches.
macro_rules! chromium {
    ($data:literal) => {
        &[
            concat!($data, r"\Default|Guest Profile|Profile #\Cache"),
            concat!($data, r"\Default|Guest Profile|Profile #\Code Cache"),
            concat!($data, r"\Default|Guest Profile|Profile #\GPUCache"),
            concat!($data, r"\ShaderCache"),
            concat!($data, r"\GrShaderCache"),
        ]
    };
}

/// Folders of Windows Error Reporting.
macro_rules! wer {
    () => {
        &[
            r"Microsoft\Windows\WER\ReportArchive|ReportQueue\AppCrash_*|AppHang_*|Critical_*|Kernel_*|NonCritical_*",
        ]
    };
}

/// What a package manager downloads again. No process is checked: they are
/// command-line tools, and one caught running only has to be run again.
const fn packages(app: &'static str, place: PlaceKind, paths: &'static [&'static str]) -> Entry {
    Entry::Paths(Row {
        level: Level::Review,
        app: Some(app),
        ..row(RuleId::PackageCache, place, paths)
    })
}

pub(crate) const TABLE: &[Entry] = &[
    // What is only explained goes first: it is claimed, so that no rule deletes
    // it or a folder holding it.
    Entry::Custom(system::system_files),
    Entry::Custom(system::virtual_disks),
    Entry::Custom(temporary_files),
    browser(
        "Google Chrome",
        &["chrome.exe"],
        LocalData,
        chromium!(r"Google\Chrome\User Data"),
    ),
    browser(
        "Microsoft Edge",
        &["msedge.exe"],
        LocalData,
        chromium!(r"Microsoft\Edge\User Data"),
    ),
    browser(
        "Brave",
        &["brave.exe"],
        LocalData,
        chromium!(r"BraveSoftware\Brave-Browser\User Data"),
    ),
    browser(
        "Vivaldi",
        &["vivaldi.exe"],
        LocalData,
        chromium!(r"Vivaldi\User Data"),
    ),
    browser(
        "Opera",
        &["opera.exe"],
        LocalData,
        &[
            r"Opera Software\Opera Stable\Cache",
            r"Opera Software\Opera Stable\Code Cache",
            r"Opera Software\Opera Stable\GPUCache",
            r"Opera Software\Opera Stable\Default\Cache",
            r"Opera Software\Opera Stable\Default\Code Cache",
            r"Opera Software\Opera Stable\Default\GPUCache",
        ],
    ),
    browser(
        "Opera",
        &["opera.exe"],
        RoamingData,
        &[
            r"Opera Software\Opera Stable\Code Cache",
            r"Opera Software\Opera Stable\GPUCache",
            r"Opera Software\Opera Stable\Default\Code Cache",
            r"Opera Software\Opera Stable\Default\GPUCache",
            r"Opera Software\Opera Stable\ShaderCache",
            r"Opera Software\Opera Stable\GrShaderCache",
        ],
    ),
    browser(
        "Opera GX",
        &["opera.exe"],
        LocalData,
        &[
            r"Opera Software\Opera GX Stable\Cache",
            r"Opera Software\Opera GX Stable\Code Cache",
            r"Opera Software\Opera GX Stable\GPUCache",
            r"Opera Software\Opera GX Stable\Default\Cache",
            r"Opera Software\Opera GX Stable\Default\Code Cache",
            r"Opera Software\Opera GX Stable\Default\GPUCache",
        ],
    ),
    browser(
        "Opera GX",
        &["opera.exe"],
        RoamingData,
        &[
            r"Opera Software\Opera GX Stable\Code Cache",
            r"Opera Software\Opera GX Stable\GPUCache",
            r"Opera Software\Opera GX Stable\Default\Code Cache",
            r"Opera Software\Opera GX Stable\Default\GPUCache",
            r"Opera Software\Opera GX Stable\ShaderCache",
            r"Opera Software\Opera GX Stable\GrShaderCache",
        ],
    ),
    browser(
        "Firefox",
        &["firefox.exe"],
        LocalData,
        &[r"Mozilla\Firefox\Profiles\*\cache2"],
    ),
    Entry::Paths(Row {
        only: Only::Files,
        ..row(
            RuleId::Thumbnails,
            LocalData,
            &[
                r"Microsoft\Windows\Explorer\thumbcache_*.db",
                r"Microsoft\Windows\Explorer\iconcache_*.db",
            ],
        )
    }),
    Entry::Paths(row(
        RuleId::GraphicsCache,
        LocalData,
        &[
            r"D3DSCache",
            r"NVIDIA\DXCache",
            r"NVIDIA\GLCache",
            r"AMD\DxCache",
            r"AMD\DxcCache",
            r"AMD\VkCache",
        ],
    )),
    Entry::Paths(row(
        RuleId::GraphicsCache,
        Profile,
        &[r"AppData\LocalLow\NVIDIA\PerDriverVersion\DXCache"],
    )),
    reports(LocalData, Only::Files, &[r"CrashDumps\*.dmp|*.mdmp"]),
    reports(LocalData, Only::Folders, wer!()),
    reports(SharedData, Only::Folders, wer!()),
    reports(
        Windows,
        Only::Files,
        &[
            r"Minidump\*.dmp|*.mdmp",
            r"MEMORY.DMP",
            r"LiveKernelReports\*.dmp",
            r"LiveKernelReports\*\*.dmp",
        ],
    ),
    app(
        "Discord",
        &["Discord.exe"],
        RoamingData,
        &[r"discord\Cache", r"discord\Code Cache", r"discord\GPUCache"],
    ),
    app(
        "Slack",
        &["slack.exe"],
        RoamingData,
        &[r"Slack\Cache", r"Slack\Code Cache", r"Slack\GPUCache"],
    ),
    app(
        "Microsoft Teams (classic)",
        &["Teams.exe"],
        RoamingData,
        &[
            r"Microsoft\Teams\Cache",
            r"Microsoft\Teams\Code Cache",
            r"Microsoft\Teams\GPUCache",
        ],
    ),
    app(
        "Microsoft Teams",
        &["ms-teams.exe", "msedgewebview2.exe"],
        LocalData,
        &[
            r"Packages\MSTeams_8wekyb3d8bbwe\LocalCache\Microsoft\MSTeams\EBWebView\Default|WV2Profile_*\Cache",
            r"Packages\MSTeams_8wekyb3d8bbwe\LocalCache\Microsoft\MSTeams\EBWebView\Default|WV2Profile_*\Code Cache",
            r"Packages\MSTeams_8wekyb3d8bbwe\LocalCache\Microsoft\MSTeams\EBWebView\Default|WV2Profile_*\GPUCache",
        ],
    ),
    app(
        "Spotify",
        &["Spotify.exe"],
        LocalData,
        &[r"Spotify\Browser\Cache"],
    ),
    app(
        "Adobe",
        ADOBE,
        RoamingData,
        &[
            r"Adobe\Common\Media Cache Files",
            r"Adobe\Common\Media Cache",
        ],
    ),
    app(
        "Steam",
        &["steam.exe"],
        Programs,
        &[r"Steam\steamapps\shadercache"],
    ),
    packages("npm", LocalData, &[r"npm-cache\_cacache"]),
    packages("Yarn", LocalData, &[r"Yarn\Cache"]),
    packages("pip", LocalData, &[r"pip\Cache"]),
    packages(
        "Cargo",
        Profile,
        &[r".cargo\registry\cache", r".cargo\registry\src"],
    ),
    packages("NuGet", Profile, &[r".nuget\packages"]),
    packages("NuGet", LocalData, &[r"NuGet\v3-cache"]),
    // Only the downloaded files: the rest of the caches is built here.
    packages("Gradle", Profile, &[r".gradle\caches\modules-*\files-*"]),
    packages("Go", Profile, &[r"go\pkg\mod\cache\download"]),
    packages("Composer", LocalData, &[r"Composer\files|repo"]),
    // Not Maven's repository: it also holds what was built on this computer.
    // Nor uv's cache: environments link to its files.
    Entry::Custom(user::installers),
    Entry::Custom(user::old_downloads),
    Entry::Custom(user::phone_backups),
    Entry::Custom(user::recycle_bin),
    // After the downloads: an old one is better removed whole.
    Entry::Custom(projects::regenerable),
    // A zip keeps the data, so it goes before picking single files.
    Entry::Custom(still::still_folders),
    // Last: it takes whatever no other rule has a better word for.
    Entry::Custom(user::large_files),
];

pub(crate) fn apply(entry: Entry, run: &mut Run<'_>) {
    match entry {
        Entry::Paths(row) => apply_row(&row, run),
        Entry::Custom(rule) => rule(run),
    }
}

fn apply_row(row: &Row, run: &mut Run<'_>) {
    if run.may_be_running(row.processes) {
        return;
    }
    let mut group = Group::new(row.rule, row.level, Action::Delete);
    group.app = row.app;
    let places = run.places(row.place);
    for path in row.paths {
        for node in matching(run, &places, path) {
            let folder = run.tree.flags(node).contains(Flags::DIRECTORY);
            match row.only {
                Only::Files if folder => continue,
                Only::Folders if !folder => continue,
                _ => {}
            }
            // What was not read may not be a cache at all.
            if run.partly_unread(node) {
                continue;
            }
            let min_age = row.min_age.map(|days| days(&run.facts.thresholds));
            if min_age.is_some_and(|days| !run.older_than(node, days)) {
                continue;
            }
            if let Some(candidate) = run.candidate(node, row.place) {
                run.propose(group, candidate);
            }
        }
    }
}

/// The nodes at `path` below any of the folders.
pub(crate) fn matching(run: &Run<'_>, folders: &[NodeId], path: &str) -> Vec<NodeId> {
    let mut found = folders.to_vec();
    for pattern in path.split('\\') {
        found = found
            .iter()
            .flat_map(|&folder| run.tree.children(folder))
            .filter(|&child| matches(pattern, run.tree.name(child)))
            .collect();
    }
    found
}

/// Every element of the temporary folders, graded by how long it has been still.
fn temporary_files(run: &mut Run<'_>) {
    let thresholds = run.facts.thresholds;
    let mut folders = run.places(Temp);
    // Outermost first: what it proposes takes the folders inside along.
    folders.sort_by_key(|&folder| run.position(folder));
    for folder in folders {
        if !run.only_temporary(folder) {
            continue;
        }
        let elements: Vec<NodeId> = run.tree.children(folder).collect();
        for node in elements {
            if run.tree.flags(node).contains(Flags::SYSTEM) {
                continue;
            }
            let level = if run.older_than(node, thresholds.temp_safe_days) {
                Level::Safe
            } else if run.at_least(node, thresholds.temp_review_days) {
                Level::Review
            } else {
                continue;
            };
            let Some(candidate) = run.candidate(node, Temp) else {
                continue;
            };
            if let Some(found) = run.use_of(node) {
                // What was not checked is never selected in advance.
                let unchecked = found == Use::Unchecked;
                let level = if unchecked { Level::Review } else { level };
                let mut group = Group::new(RuleId::TempFiles, level, Action::Delete);
                group.unchecked = unchecked;
                run.propose(group, candidate);
            }
        }
    }
}
