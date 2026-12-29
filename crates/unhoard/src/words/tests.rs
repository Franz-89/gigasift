use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use unhoard_actions::{
    Action, Ending, Failure, ItemWarning, Loss, NoBin, NoZip, Place, PlaceKind, Reason, Refusal,
    Skip, Status, Stop, Warning,
};
use unhoard_archive::{ErrorKind, Reason as ZipReason, Refusals};
use unhoard_core::tree::NodeId;
use unhoard_dupes::{KeepReason, Mismatch, UnreadCause, VerifyError};
use unhoard_rules::{Action as Proposed, Evidence, Level, RuleId, Suggestion, Thresholds};
use unhoard_win::act::places::PlacesError;
use unhoard_win::act::{Altered, NotBegun, Unkept, Withheld};

use super::*;

fn size(bytes: u64) -> String {
    format!("<{bytes}>")
}

/// The names are a promise to other programs: each list is written out here.
fn check(names: Vec<&str>, expected: &str) {
    assert_eq!(names, expected.split_whitespace().collect::<Vec<_>>());
    let mut unique = names.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), names.len(), "{names:?}");
    for name in names {
        let snake = |c: char| c.is_ascii_lowercase() || c == '_';
        assert!(name.chars().all(snake), "{name}");
    }
}

/// Every text starts in lower case and has no full stop.
fn styled(text: &str) {
    assert!(!text.is_empty() && !text.ends_with('.'), "{text:?}");
    let first = text.chars().next().unwrap();
    assert!(
        !first.is_uppercase() || text.starts_with("Windows"),
        "{text:?}"
    );
}

fn place(kind: PlaceKind) -> Place {
    Place {
        node: NodeId(1),
        kind,
    }
}

const PLACES: [PlaceKind; 8] = [
    PlaceKind::Locked,
    PlaceKind::RootOnly,
    PlaceKind::Program,
    PlaceKind::OtherProfile,
    PlaceKind::OwnData,
    PlaceKind::Synced,
    PlaceKind::FreeInside,
    PlaceKind::Free,
];

const NO_BINS: [NoBin; 7] = [
    NoBin::Disabled,
    NoBin::TooLarge,
    NoBin::Full,
    NoBin::PathTooLong,
    NoBin::Unsupported,
    NoBin::CloudOnly,
    NoBin::Unknown,
];

fn failures() -> [Failure; 4] {
    [
        Failure::Missing,
        Failure::InUse,
        Failure::Denied,
        Failure::Other("odd".into()),
    ]
}

fn skips() -> Vec<Skip> {
    vec![
        Skip::Missing,
        Skip::Replaced,
        Skip::Changed,
        Skip::Unexpected,
        Skip::ContentChanged,
        Skip::Ambiguous,
        Skip::Unreadable(Failure::Denied),
        Skip::NotCleared,
        Skip::Refused(Arc::new(Withheld::CopyGone)),
        Skip::NoBin(NoBin::Full),
        Skip::Cancelled,
        Skip::NoReceipt,
    ]
}

#[test]
fn outcomes_have_a_text_and_a_name() {
    let statuses = [
        Status::InBin,
        Status::Deleted,
        Status::Partial { left: 3 },
        Status::SetAside(NoBin::TooLarge),
        Status::Skipped(Skip::Missing),
        Status::Failed(Failure::InUse),
        Status::NotReached,
    ];
    check(
        statuses.iter().map(status_name).collect(),
        "in_bin deleted partly_deleted set_aside skipped failed not_reached",
    );
    statuses.iter().for_each(|s| styled(&status(s, size)));
    assert_eq!(
        status(&statuses[0], size),
        "moved to the Recycle Bin, its space is not free yet"
    );
    assert_eq!(
        status(&statuses[2], size),
        "only partly deleted, at least 3 items are left"
    );
    assert_eq!(
        status(&Status::Partial { left: 1 }, size),
        "only partly deleted, at least 1 item is left"
    );
    assert_eq!(
        status(&statuses[3], size),
        "not moved: it is too large for the Recycle Bin"
    );
    assert_eq!(
        status(&statuses[5], size),
        "failed, check whether it is still there: another program is using it, close it and try again"
    );

    let endings = [
        Ending::InBin,
        Ending::Deleted,
        Ending::Partial { left: 3 },
        Ending::SetAside(NoBin::TooLarge),
        Ending::Skipped(Skip::Missing),
        Ending::Failed(Failure::InUse),
    ];
    let mut names: Vec<_> = endings.iter().map(|e| ending_name(Some(e))).collect();
    names.push(ending_name(None));
    check(
        names,
        "in_bin deleted partly_deleted set_aside skipped failed unfinished",
    );
    for (logged, live) in endings.iter().zip(&statuses) {
        assert_eq!(ending(Some(logged), size), status(live, size));
    }
    styled(&ending(None, size));
}

#[test]
fn why_something_stayed_has_a_text_and_a_name() {
    check(
        NO_BINS.map(no_bin_name).to_vec(),
        "bin_off too_large bin_full path_too_long no_bin cloud_only bin_unsure",
    );
    NO_BINS.iter().for_each(|&why| styled(no_bin(why)));

    let failures = failures();
    check(
        failures.iter().map(failure_name).collect(),
        "missing in_use access_denied system_error",
    );
    assert_eq!(failure(&failures[3]), "odd");

    let skips = skips();
    check(
        skips.iter().map(skip_name).collect(),
        "missing replaced changed new_content content_changed ambiguous unreadable \
         not_cleared check_failed no_bin cancelled not_found_in_bin",
    );
    skips.iter().for_each(|why| styled(&skip(why, size)));
    assert_eq!(skip(&skips[8], size), withheld(&Withheld::CopyGone, size));
    let logged = Skip::Refused(Arc::from(Box::<dyn std::error::Error + Send + Sync>::from(
        "as written",
    )));
    assert_eq!(skip(&logged, size), "as written");
    let unkept = Skip::Refused(Arc::new(Unkept::Unknown));
    assert_eq!(skip(&unkept, size), super::unkept(&Unkept::Unknown));
}

#[test]
fn stops_and_actions() {
    let log = |unrecorded| Stop::Ledger {
        error: io::Error::other("full"),
        unrecorded,
    };
    let stops = [Stop::Cancelled, log(false)];
    check(
        stops.iter().map(stop_name).collect(),
        "cancelled log_failed",
    );
    stops.iter().for_each(|s| styled(&stop(s)));
    assert_eq!(
        stop(&log(true)),
        "the log could not be written (full), and the last item acted on is not in it"
    );

    let actions = [
        Action::Recycle,
        Action::Zip { archive: 1 },
        Action::DeleteForGood,
        Action::DeleteFromBin,
    ];
    check(
        actions.map(action_name).to_vec(),
        "recycle zip delete_for_good delete_from_bin",
    );
    actions.iter().for_each(|&a| styled(action(a)));
    assert!(action(actions[1]).contains("read-only"));

    let proposed = [
        Proposed::Delete,
        Proposed::Zip,
        Proposed::EmptyRecycleBin,
        Proposed::Choose,
        Proposed::Explain,
    ];
    check(
        proposed.map(proposed_action_name).to_vec(),
        "recycle zip empty_bin choose explain",
    );
    proposed.iter().for_each(|&a| styled(proposed_action(a)));
}

#[test]
fn refusals_and_warnings() {
    check(
        PLACES.map(place_name).to_vec(),
        "locked contents_only program other_profile own_data synced free_inside free",
    );
    PLACES.iter().for_each(|&kind| styled(place_text(kind)));

    let guard = [
        Refusal::NotInTree,
        Refusal::Root,
        Refusal::Unplaced,
        Refusal::Protected(place(PlaceKind::Program)),
        Refusal::Holds(place(PlaceKind::OwnData)),
        Refusal::ListedTwice,
    ];
    check(
        guard.map(refusal_name).to_vec(),
        "not_in_scan scanned_root no_position protected holds_protected listed_twice",
    );
    guard.iter().for_each(|&r| styled(&refusal(r)));
    assert!(refusal(guard[3]).contains("uninstall"));
    let only_itself = refusal(Refusal::Protected(place(PlaceKind::RootOnly)));
    assert!(!only_itself.contains("inside a"), "{only_itself}");

    let zips = [
        NoZip::NotAFolder,
        NoZip::Link,
        NoZip::SeveralNames,
        NoZip::Cloud,
    ];
    check(
        zips.map(no_zip_name).to_vec(),
        "zip_needs_folder zip_link zip_several_names zip_cloud_only",
    );
    zips.iter().for_each(|&z| styled(no_zip(z)));

    let reasons = guard
        .into_iter()
        .map(Reason::Guard)
        .chain([Reason::Conflict])
        .chain(zips.map(Reason::CannotZip));
    check(
        reasons.clone().map(refused_name).collect(),
        "not_in_scan scanned_root no_position protected holds_protected listed_twice conflict \
         zip_needs_folder zip_link zip_several_names zip_cloud_only",
    );
    reasons.for_each(|r| styled(&refused(r)));

    let warnings = [
        Warning::InSynced(NodeId(1)),
        Warning::HoldsSynced(NodeId(1)),
    ];
    check(
        warnings.map(warning_name).to_vec(),
        "in_synced holds_synced",
    );
    let items: Vec<_> = warnings
        .into_iter()
        .map(ItemWarning::Guard)
        .chain([ItemWarning::CloudPlaceholder])
        .collect();
    check(
        items.iter().map(|&w| item_warning_name(w)).collect(),
        "in_synced holds_synced cloud_only",
    );
    items.iter().for_each(|&w| styled(item_warning(w)));

    let losses = [Loss::NotFound, Loss::Changed];
    check(losses.map(loss_name).to_vec(), "not_found changed");
    losses.iter().for_each(|&l| styled(loss(l)));
}

#[test]
fn duplicates() {
    let keep = [
        KeepReason::InsideKept,
        KeepReason::SeveralNames,
        KeepReason::OutsideTransient,
        KeepReason::Oldest,
        KeepReason::ShortestPath,
    ];
    check(
        keep.map(keep_reason_name).to_vec(),
        "in_kept_folder several_names outside_passing_folders oldest shortest_path",
    );
    keep.iter().for_each(|&k| styled(keep_reason(k)));

    let unread = [
        UnreadCause::Changed,
        UnreadCause::Io(io::Error::other("bad")),
    ];
    check(
        unread.iter().map(unread_name).collect(),
        "changed unreadable",
    );
    unread.iter().for_each(|u| styled(&unread_cause(u)));

    let mismatches = [
        Mismatch::Changed,
        Mismatch::Missing,
        Mismatch::Io(io::Error::other("bad")),
        Mismatch::ExtraData,
        Mismatch::Listing,
    ];
    check(
        mismatches.iter().map(mismatch_name).collect(),
        "changed missing unreadable extra_data names_changed",
    );
    mismatches.iter().for_each(|m| styled(&mismatch(m)));

    let errors = [
        VerifyError::KeepNotMember,
        VerifyError::NothingDoomed,
        VerifyError::Repeated(NodeId(1)),
        VerifyError::KeepDoomed,
        VerifyError::NotMember(NodeId(1)),
        VerifyError::Nested(NodeId(1)),
        VerifyError::Cancelled,
        VerifyError::Keep(Mismatch::Missing),
    ];
    check(
        errors.iter().map(verify_error_name).collect(),
        "keep_not_in_group nothing_chosen chosen_twice keep_chosen not_in_group nested \
         cancelled keep_failed",
    );
    errors.iter().for_each(|e| styled(&verify_error(e)));
}

#[test]
fn checks_before_a_move_and_before_freeing() {
    let path = || PathBuf::from("P");
    let all = [
        Withheld::NoCopyStays,
        Withheld::CopyGone,
        Withheld::CopyUnread {
            path: path(),
            why: Altered::InUse,
        },
        Withheld::Copy(Mismatch::Changed),
        Withheld::Kept(Mismatch::Missing),
        Withheld::Group(VerifyError::Cancelled),
        Withheld::Folder(Failure::Denied),
        Withheld::Unverifiable("network".into()),
        Withheld::Zip(ErrorKind::DiskFull.into()),
        Withheld::Panicked("boom".into()),
        Withheld::NotHeld("denied".into()),
        Withheld::Partial {
            file: path(),
            why: Box::new(Withheld::CopyGone),
        },
        Withheld::ArchiveStays {
            archive: path(),
            why: Box::new(Withheld::CopyGone),
        },
    ];
    check(
        all.iter().map(withheld_name).collect(),
        "no_copy_stays copy_gone copy_unchecked copy_differs kept_copy_differs group_mismatch \
         folder_unopened zip_unverifiable zip_failed program_error zip_unprotected \
         unfinished_zip_left zip_left",
    );
    all.iter().for_each(|w| styled(&withheld(w, size)));
    let left = withheld(&all[12], size);
    assert!(left.contains("P") && left.contains(&withheld(&Withheld::CopyGone, size)));

    let altered = [
        Altered::Missing,
        Altered::Changed,
        Altered::InUse,
        Altered::Untellable,
        Altered::Unreadable("odd".into()),
    ];
    check(
        altered.iter().map(altered_name).collect(),
        "missing changed in_use untellable unreadable",
    );
    altered.iter().for_each(|a| styled(&super::altered(a)));

    let unkept = [
        Unkept::Unknown,
        Unkept::Archive {
            path: path(),
            why: Altered::Missing,
        },
        Unkept::Copy {
            path: path(),
            why: Altered::Changed,
        },
    ];
    check(
        unkept.iter().map(unkept_name).collect(),
        "nothing_stands_for_it zip_altered copy_altered",
    );
    unkept.iter().for_each(|u| styled(&super::unkept(u)));
}

#[test]
fn zips() {
    let errors = [
        ErrorKind::Refused(Refusals::default()),
        ErrorKind::Cancelled,
        ErrorKind::InUse("P".into()),
        ErrorKind::Changed("P".into()),
        ErrorKind::NoSpace { needed: 2, free: 1 },
        ErrorKind::DiskFull,
        ErrorKind::Exists("P".into()),
        ErrorKind::Corrupt("P".into()),
        ErrorKind::Io {
            path: "P".into(),
            source: io::Error::other("bad"),
        },
    ];
    check(
        errors.iter().map(archive_error_name).collect(),
        "cannot_zip cancelled in_use changed no_space disk_full zip_exists zip_corrupt io_error",
    );
    let mut told = errors.map(|kind| {
        let error = unhoard_archive::Error {
            kind,
            leftover: None,
        };
        archive_error(&error, size)
    });
    told.iter().for_each(|text| styled(text));
    assert_eq!(
        told[4],
        "not enough free space for the zip: <2> needed, <1> free"
    );
    told.sort();
    let leftover = unhoard_archive::Error {
        kind: ErrorKind::DiskFull,
        leftover: Some("T".into()),
    };
    assert!(archive_error(&leftover, size).contains("T"));

    let reasons = [
        ZipReason::Link,
        ZipReason::SeveralNames,
        ZipReason::Encrypted,
        ZipReason::Cloud,
        ZipReason::ExtraStreams,
        ZipReason::NotUnicode,
        ZipReason::AmbiguousName,
        ZipReason::Special,
        ZipReason::NameTooLong,
    ];
    check(
        reasons.map(zip_reason_name).to_vec(),
        "link several_names encrypted cloud_only extra_streams not_unicode ambiguous_name \
         special name_too_long",
    );
    reasons.iter().for_each(|&r| styled(zip_reason(r)));
}

#[test]
fn why_nothing_was_done() {
    let path = || PathBuf::from("P");
    let all = [
        NotBegun::OtherScan,
        NotBegun::OtherSearch,
        NotBegun::OtherDisk,
        NotBegun::Protected {
            node: NodeId(1),
            path: path(),
            refusal: Refusal::Root,
        },
        NotBegun::Warned {
            node: NodeId(1),
            path: path(),
            warning: Warning::InSynced(NodeId(1)),
        },
        NotBegun::Log(io::ErrorKind::WouldBlock.into()),
    ];
    check(
        all.iter().map(not_begun_name).collect(),
        "other_scan other_search other_disk now_protected new_warning log_unavailable",
    );
    all.iter().for_each(|why| styled(&not_begun(why)));
    assert_eq!(
        not_begun(&all[5]),
        "another Unhoard operation is running, wait for it to end"
    );

    let places = [
        PlacesError::Root(io::Error::other("bad")),
        PlacesError::System(io::Error::other("bad")),
        PlacesError::Unreadable(path()),
        PlacesError::NotInTree(path()),
    ];
    check(
        places.iter().map(places_error_name).collect(),
        "root_unreadable places_unknown place_unreadable scan_outdated",
    );
    places.iter().for_each(|why| styled(&places_error(why)));
}

/// `NotBegun` is non_exhaustive, so the compiler cannot tell of a new variant.
#[test]
fn every_reason_for_not_beginning_has_words() {
    let source = include_str!("../../../unhoard-win/src/act/operate/begun.rs");
    let variants: Vec<&str> = source
        .lines()
        .skip_while(|line| *line != "pub enum NotBegun {")
        .skip(1)
        .take_while(|line| *line != "}")
        .filter_map(|line| line.strip_prefix("    "))
        .filter(|line| line.starts_with(|c: char| c.is_ascii_uppercase()))
        .map(|line| line.split(['(', ' ', ',']).next().unwrap())
        .collect();
    assert_eq!(
        variants,
        [
            "OtherScan",
            "OtherSearch",
            "OtherDisk",
            "Protected",
            "Warned",
            "Log"
        ]
    );
}

const RULES: [RuleId; 20] = [
    RuleId::TempFiles,
    RuleId::BrowserCache,
    RuleId::Thumbnails,
    RuleId::GraphicsCache,
    RuleId::CrashReports,
    RuleId::AppCache,
    RuleId::Installers,
    RuleId::OldDownloads,
    RuleId::PhoneBackup,
    RuleId::RecycleBin,
    RuleId::Regenerable,
    RuleId::PackageCache,
    RuleId::StillFolders,
    RuleId::LargeFiles,
    RuleId::VirtualMemory,
    RuleId::Hibernation,
    RuleId::PreviousWindows,
    RuleId::WindowsComponents,
    RuleId::WindowsUpdates,
    RuleId::VirtualDisk,
];

fn suggestion(rule: RuleId, level: Level) -> Suggestion {
    Suggestion {
        rule,
        level,
        action: Proposed::Delete,
        nodes: vec![NodeId(1)],
        bytes: 1,
        after: Vec::new(),
        evidence: Evidence {
            app: Some("Tool"),
            days_still: None,
        },
        synced: false,
    }
}

#[test]
fn rules_and_levels() {
    check(
        RULES.map(rule_name).to_vec(),
        "temp_files browser_cache thumbnails graphics_cache crash_reports app_cache installers \
         old_downloads phone_backup recycle_bin regenerable package_cache still_folders \
         large_files virtual_memory hibernation previous_windows windows_components \
         windows_updates virtual_disk",
    );
    let levels = [Level::Safe, Level::Review, Level::Info];
    check(levels.map(level_name).to_vec(), "safe review info");
    levels.iter().for_each(|&l| styled(level(l)));
    for rule in RULES {
        styled(rule_title(rule));
        for level in levels {
            let proposed = suggestion(rule, level);
            styled(&why(&proposed, &Thresholds::default(), size));
            styled(&what_happens(&proposed));
        }
    }
}

#[test]
fn reasons_take_their_numbers_from_the_thresholds() {
    let thresholds = Thresholds {
        temp_safe_days: 11,
        temp_review_days: 12,
        report_days: 13,
        installer_days: 14,
        old_download_days: 15,
        old_download_bytes: 16,
        large_file_bytes: 17,
        large_file_days: 18,
        virtual_disk_bytes: 19,
        project_still_days: 20,
        still_folder_days: 21,
        still_folder_bytes: 22,
        zip_saving_percent: 23,
    };
    let told = |rule, level| why(&suggestion(rule, level), &thresholds, size);
    for (rule, level, numbers) in [
        (RuleId::TempFiles, Level::Safe, &["11 days"][..]),
        (RuleId::TempFiles, Level::Review, &["12 days"]),
        (RuleId::CrashReports, Level::Safe, &["13 days"]),
        (RuleId::Installers, Level::Review, &["14 days"]),
        (RuleId::OldDownloads, Level::Review, &["15 days", "<16>"]),
        (RuleId::LargeFiles, Level::Review, &["<17>", "18 days"]),
        (RuleId::VirtualDisk, Level::Info, &["<19>"]),
        (RuleId::Regenerable, Level::Safe, &["20 days"]),
        (
            RuleId::StillFolders,
            Level::Review,
            &["<22>", "21 days", "23%"],
        ),
    ] {
        let text = told(rule, level);
        for number in numbers {
            assert!(text.contains(number), "{text}");
        }
    }
}

#[test]
fn what_a_suggestion_says_of_itself() {
    let mut backup = suggestion(RuleId::PhoneBackup, Level::Review);
    backup.evidence.days_still = Some(1);
    let text = why(&backup, &Thresholds::default(), size);
    assert!(text.ends_with(", last changed 1 day ago"), "{text}");

    let mut cache = suggestion(RuleId::BrowserCache, Level::Safe);
    assert!(why(&cache, &Thresholds::default(), size).contains("Tool"));
    assert!(!what_happens(&cache).contains("cloud"));
    cache.synced = true;
    assert!(what_happens(&cache).contains("cloud"));

    let mut bin = suggestion(RuleId::RecycleBin, Level::Review);
    bin.action = Proposed::EmptyRecycleBin;
    assert!(what_happens(&bin).contains("cannot be undone"));

    let mut zip = suggestion(RuleId::StillFolders, Level::Review);
    zip.action = Proposed::Zip;
    assert!(!what_happens(&zip).contains("first"));
    zip.after = vec![NodeId(2)];
    assert!(what_happens(&zip).contains("first"));
}
