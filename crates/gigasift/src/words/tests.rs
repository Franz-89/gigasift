use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gigasift_actions::{
    Action, Ending, Failure, ItemWarning, Loss, NoBin, NoZip, Place, PlaceKind, Reason, Refusal,
    Skip, Status, Stop, Warning,
};
use gigasift_archive::{ErrorKind, Reason as ZipReason, Refusals};
use gigasift_core::tree::NodeId;
use gigasift_dupes::{KeepReason, Mismatch, UnreadCause, VerifyError};
use gigasift_rules::{Action as Proposed, Evidence, Level, RuleId, Suggestion, Thresholds};
use gigasift_win::act::places::PlacesError;
use gigasift_win::act::{Altered, NotBegun, Unkept, Withheld};

use super::*;

fn size(bytes: u64) -> String {
    format!("<{bytes}>")
}

const LEFT: [Left; 11] = [
    Left::Small,
    Left::Cloud,
    Left::Driver,
    Left::Already,
    Left::NotSmaller,
    Left::Special,
    Left::InUse,
    Left::Denied,
    Left::Changed,
    Left::Missing,
    Left::Failed,
];

#[test]
fn compressing_in_place_has_its_words() {
    check(
        LEFT.iter().map(|&why| left_why_name(why)).collect(),
        "small in_cloud driver already not_smaller encrypted_or_sparse in_use access_denied \
         changed missing system_error",
    );
    for way in [Way::Compress, Way::Decompress] {
        LEFT.iter().for_each(|&why| styled(left_why(way, why)));
    }
    check(
        [Way::Compress, Way::Decompress].map(way_name).to_vec(),
        "compress decompress",
    );
    let would = |way, before, expected| would_take(way, "2 files", before, expected, size);
    assert_eq!(
        would(Way::Compress, 9, 4),
        "2 files, <9> on the disk: about <4> once compressed, <5> less"
    );
    assert_eq!(
        would(Way::Decompress, 4, 9),
        "2 files, <4> on the disk: <9> at their full size, <5> more"
    );
    assert_eq!(
        resized_now(Way::Compress, "2 files", 9, 4, size),
        "2 files compressed: from <9> to <4> on the disk"
    );
    assert_eq!(space_change(9, 4, size), "Freed: <5>");
    assert_eq!(space_change(4, 9, size), "Taken: <5>");
    let place = |kind| {
        Refusal::Protected(Place {
            node: NodeId(1),
            kind,
        })
    };
    assert!(not_resized(place(PlaceKind::RootOnly)).contains("inside it"));
    let locked = place(PlaceKind::Locked);
    assert_eq!(not_resized(locked), refusal(locked));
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
        !first.is_uppercase() || text.starts_with("Windows") || text.starts_with("Gigasift"),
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
fn the_reason_of_an_outcome_is_the_innermost_one() {
    let named = [
        Status::SetAside(NoBin::TooLarge),
        Status::Skipped(Skip::Changed),
        Status::Skipped(Skip::NoBin(NoBin::Full)),
        Status::Skipped(Skip::Refused(Arc::new(Withheld::CopyGone))),
        Status::Skipped(Skip::Refused(Arc::new(io::Error::other("odd")))),
        Status::Failed(Failure::InUse),
    ];
    let names = named.iter().filter_map(status_reason_name).collect();
    let copy_gone = withheld_name(&Withheld::CopyGone);
    check(
        names,
        &format!("too_large changed bin_full {copy_gone} check_failed in_use"),
    );
    for plain in [
        Status::InBin,
        Status::Deleted,
        Status::Partial { left: 1 },
        Status::NotReached,
    ] {
        assert_eq!(status_reason_name(&plain), None);
    }
}

#[test]
fn a_path_that_names_nothing_has_a_name_for_why() {
    use locate::Refusal::*;
    let all = [
        Nul,
        Wildcard,
        Device,
        Root,
        MountedVolume,
        NotAFolder,
        Nothing,
        LinkToServer,
        LinkOffShare,
        Unreadable,
        Unsure,
        Changed,
        NoMount,
        UnknownVolume,
    ];
    check(
        all.map(|why| unlocated_name(&why.into())).to_vec(),
        "null_character wildcard device volume_root mounted_volume not_a_folder missing \
         link_to_server link_off_share unreadable unsure changed no_mount unknown_volume",
    );
    assert_eq!(unlocated_name(&io::Error::other("odd")), "system_error");
}

#[test]
fn an_operation_that_did_not_begin_tells_why_whatever_kind_it_is() {
    let busy = NotBegun::Log(io::ErrorKind::WouldBlock.into());
    let expected = (not_begun(&busy), not_begun_name(&busy));
    let error = io::Error::new(io::ErrorKind::WouldBlock, busy);
    assert_eq!(
        (not_begun_error(&error), not_begun_error_name(&error)),
        expected
    );

    let gone = PlacesError::NotInTree(PathBuf::from("C:\\x"));
    let expected = (places_error(&gone), places_error_name(&gone));
    let error = io::Error::other(gone);
    assert_eq!(
        (not_begun_error(&error), not_begun_error_name(&error)),
        expected
    );

    let odd = io::Error::other("odd");
    assert_eq!(not_begun_error(&odd), "odd");
    assert_eq!(not_begun_error_name(&odd), "system_error");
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
    for context in [Context::Scan, Context::Bin] {
        statuses
            .iter()
            .for_each(|s| styled(&status(s, context, size)));
    }
    assert_eq!(
        status(&statuses[0], Context::Scan, size),
        "moved to the Recycle Bin, its space is not free yet"
    );
    assert_eq!(
        status(&statuses[2], Context::Scan, size),
        "only partly deleted, at least 3 items are left"
    );
    assert_eq!(
        status(&Status::Partial { left: 1 }, Context::Scan, size),
        "only partly deleted, at least 1 item is left"
    );
    assert_eq!(
        status(&statuses[3], Context::Scan, size),
        "not moved: it is too large for the Recycle Bin"
    );
    assert_eq!(
        status(&statuses[5], Context::Scan, size),
        "failed, check whether it is still there: another program is using it, close it and try again"
    );

    let endings = [
        Ending::InBin,
        Ending::Deleted,
        Ending::Partial { left: 3 },
        Ending::Resized {
            before: 9,
            after: 3,
        },
        Ending::SetAside(NoBin::TooLarge),
        Ending::Skipped(Skip::Missing),
        Ending::Failed(Failure::InUse),
    ];
    let mut names: Vec<_> = endings.iter().map(|e| ending_name(Some(e))).collect();
    names.push(ending_name(None));
    check(
        names,
        "in_bin deleted partly_deleted resized set_aside skipped failed unfinished",
    );
    // This one has no status: it is told with the sizes.
    let is_resized = |ending: &&Ending| matches!(ending, Ending::Resized { .. });
    let others = endings.iter().filter(|ending| !is_resized(ending));
    for (logged, live) in others.zip(&statuses) {
        for context in [Context::Scan, Context::Bin] {
            assert_eq!(
                ending(Some(logged), context, size),
                status(live, context, size)
            );
        }
    }
    styled(&ending(None, Context::Scan, size));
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
    for context in [Context::Scan, Context::Bin] {
        skips
            .iter()
            .for_each(|why| styled(&skip(why, context, size)));
    }
    assert_eq!(
        skip(&skips[8], Context::Scan, size),
        withheld(&Withheld::CopyGone, size)
    );
    let logged = Skip::Refused(Arc::from(Box::<dyn std::error::Error + Send + Sync>::from(
        "as written",
    )));
    assert_eq!(skip(&logged, Context::Scan, size), "as written");
    let unkept = Skip::Refused(Arc::new(Unkept::Unknown));
    assert_eq!(
        skip(&unkept, Context::Scan, size),
        super::unkept(&Unkept::Unknown)
    );
}

#[test]
fn a_skip_tells_what_helps_where_it_happened() {
    assert_eq!(Context::of(Action::DeleteFromBin), Context::Bin);
    for action in [
        Action::Recycle,
        Action::Zip { archive: 1 },
        Action::DeleteForGood,
    ] {
        assert_eq!(Context::of(action), Context::Scan);
    }
    let found_otherwise = [
        Skip::Missing,
        Skip::Replaced,
        Skip::Changed,
        Skip::Unexpected,
        Skip::ContentChanged,
    ];
    for why in &found_otherwise {
        let in_bin = skip(why, Context::Bin, size);
        assert!(
            in_bin.contains("Recycle Bin") && !in_bin.contains("scan"),
            "{in_bin}"
        );
        assert_ne!(in_bin, skip(why, Context::Scan, size));
    }
    // More than its content can have changed there.
    assert_eq!(
        skip(&Skip::Changed, Context::Bin, size),
        "it changed after it went to the Recycle Bin, check it there"
    );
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
    assert_eq!(stop_name(&log(true)), "last_not_logged");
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
        "locked contents_only program other_profile own_data synced \
         contents_only_in_protected removable_in_protected",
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
    // These may be files.
    for kind in [PlaceKind::Locked, PlaceKind::Free, PlaceKind::OwnData] {
        let text = place_text(kind);
        assert!(!text.starts_with("a folder"), "{text}");
    }
    assert_eq!(place_text(PlaceKind::OwnData), "Gigasift or its data");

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
    let told = errors.map(|kind| {
        let error = gigasift_archive::Error {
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
    let leftover = gigasift_archive::Error {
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
        "other_scan other_search other_disk now_protected new_warning operation_running",
    );
    all.iter().for_each(|why| styled(&not_begun(why)));
    assert_eq!(not_begun_name(&all[5]), "operation_running");
    let unwritable = NotBegun::Log(io::ErrorKind::PermissionDenied.into());
    assert_eq!(not_begun_name(&unwritable), "log_unavailable");
    styled(&not_begun(&unwritable));
    assert_eq!(
        not_begun(&all[5]),
        "another Gigasift operation is running, wait for it to end"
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
            use_unchecked: false,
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
        for action in [
            Proposed::Zip,
            Proposed::EmptyRecycleBin,
            Proposed::Choose,
            Proposed::Explain,
        ] {
            let mut proposed = suggestion(rule, Level::Info);
            proposed.action = action;
            proposed.evidence.app = None;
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
fn temporary_files_that_were_not_checked_say_so() {
    let mut temporary = suggestion(RuleId::TempFiles, Level::Review);
    temporary.evidence.use_unchecked = true;
    let text = why(&temporary, &Thresholds::default(), size);
    styled(&text);
    let said = "could not check whether a program is using them";
    assert!(text.contains(said), "{text}");
    assert!(!text.contains("not in use"), "{text}");
}

#[test]
fn what_a_suggestion_says_of_itself() {
    let mut backup = suggestion(RuleId::PhoneBackup, Level::Review);
    backup.evidence.days_still = Some(1);
    let text = why(&backup, &Thresholds::default(), size);
    assert!(text.ends_with(", last changed 1 day ago"), "{text}");

    let mut cache = suggestion(RuleId::BrowserCache, Level::Safe);
    assert!(why(&cache, &Thresholds::default(), size).contains("Tool"));
    assert!(!what_happens(&cache).contains("other devices"));
    cache.synced = true;
    assert!(what_happens(&cache).contains("deletes it on your other devices too"));

    let mut bin = suggestion(RuleId::RecycleBin, Level::Review);
    bin.action = Proposed::EmptyRecycleBin;
    assert!(what_happens(&bin).contains("cannot be undone"));

    let mut zip = suggestion(RuleId::StillFolders, Level::Review);
    zip.action = Proposed::Zip;
    assert!(!what_happens(&zip).contains("first"));
    zip.after = vec![NodeId(2)];
    assert!(what_happens(&zip).contains("first"));
}

/// What one is told of a suggestion that is only explained, or of a zip.
fn told_of(rule: RuleId, action: Proposed, app: Option<&'static str>) -> String {
    let mut proposed = suggestion(rule, Level::Info);
    proposed.action = action;
    proposed.evidence.app = app;
    what_happens(&proposed)
}

#[test]
fn advice_tells_what_is_lost() {
    let disk = |app| told_of(RuleId::VirtualDisk, Proposed::Explain, app);
    let docker = disk(Some("Docker"));
    for lost in [
        "stopped containers",
        "unused networks",
        "dangling images",
        "build cache",
        "deletes all of Docker's data",
    ] {
        assert!(docker.contains(lost), "{docker}");
    }
    let unknown = disk(None);
    assert!(
        unknown.contains("deletes all that is in it") && !unknown.contains("machine"),
        "{unknown}"
    );

    let old = told_of(RuleId::PreviousWindows, Proposed::Explain, None);
    assert!(
        old.contains("Clean up system files") && old.contains("all that is in Windows.old"),
        "{old}"
    );

    let regenerable = why(
        &suggestion(RuleId::Regenerable, Level::Safe),
        &Thresholds::default(),
        size,
    );
    assert!(regenerable.contains("or needing none"), "{regenerable}");

    let paging = told_of(RuleId::VirtualMemory, Proposed::Explain, None);
    assert!(!paging.contains("delete it,"), "{paging}");
}

#[test]
fn zips_say_when_space_is_free_and_what_comes_first() {
    let mut zip = suggestion(RuleId::StillFolders, Level::Review);
    zip.action = Proposed::Zip;
    zip.after = vec![NodeId(2)];
    let text = what_happens(&zip);
    assert!(text.contains("free once you empty it"), "{text}");
    assert!(
        text.find("first").unwrap() < text.find("unzip").unwrap(),
        "{text}"
    );

    let path = Path::new("P");
    let reason = ZipReason::Link;
    let single = cannot_keep(1, Some((path, reason)));
    assert_eq!(single, "a zip cannot keep 1 item: P (a link)");
    let more = cannot_keep(2, Some((path, reason)));
    assert_eq!(more, "a zip cannot keep 2 items, such as P (a link)");
}

#[test]
fn a_change_today_is_not_zero_days_ago() {
    let mut backup = suggestion(RuleId::PhoneBackup, Level::Review);
    backup.evidence.days_still = Some(0);
    let text = why(&backup, &Thresholds::default(), size);
    assert!(
        text.ends_with(", last changed less than a day ago"),
        "{text}"
    );
}

/// Every word that a `_name` function or constant of these sources can give. Read from the
/// text, so that a new one cannot be left out of the list by hand.
fn names_in(source: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut inside = false;
    for line in source.lines() {
        let start = line.strip_prefix("pub ").unwrap_or(line);
        let header = start
            .strip_prefix("fn ")
            .and_then(|rest| rest.split_once('('));
        inside |= header.is_some_and(|(name, _)| name.ends_with("_name"));
        if inside || start.starts_with("const ") && start.contains("_NAME:") {
            names.extend(line.split('"').skip(1).step_by(2));
        }
        inside &= line != "}";
    }
    names
}

#[test]
fn every_name_is_in_the_description_of_the_json() {
    let document = include_str!("../../../../docs/json.md");
    let sources = [
        include_str!("../words.rs"),
        include_str!("../cli/scan.rs"),
        include_str!("../cli/volumes.rs"),
    ];
    let names: Vec<&str> = sources.iter().flat_map(|source| names_in(source)).collect();

    // One from each way of writing them, so that the reading itself cannot fail silently.
    for known in [
        "in_bin",
        "too_large",
        "not_begun",
        "too_many_changes",
        "removable",
        "walk",
        "file_index",
        "folders",
    ] {
        assert!(names.contains(&known), "{known}");
    }
    let missing: Vec<&&str> = names
        .iter()
        .filter(|name| !document.contains(&format!("`{name}`")))
        .collect();
    assert!(missing.is_empty(), "not in docs/json.md: {missing:?}");
}

/// A name of Windows need not be valid UTF-16, and no two names may read the same.
#[test]
fn a_path_in_a_sentence_is_spelled_as_elsewhere() {
    use std::os::windows::ffi::OsStringExt;
    let path = PathBuf::from(std::ffi::OsString::from_wide(&[0x61, 0xD800]));
    let why = Withheld::Partial {
        file: path,
        why: Box::new(Withheld::NoCopyStays),
    };

    assert!(
        withheld(&why, size).contains("a<U+D800>"),
        "{}",
        withheld(&why, size)
    );
}
