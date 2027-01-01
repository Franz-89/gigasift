use gigasift_app::CheckState;
use gigasift_app::host::LocalDateTime;
use gigasift_app::removal::RemovalMode;
use gigasift_app::suggest::Suggested;
use gigasift_app::text::{Locale, TextKey, format_date, text};
use gigasift_app::text::{SuggestNote, level_title, suggestion_text};
use gigasift_rules::{Action, Evidence, Level, RuleId, Thresholds};

#[test]
fn review_confirmation_names_the_operation_and_action_count() {
    let recycle = TextKey::ReviewConfirm(RemovalMode::Recycle.into(), 3);
    let zip = TextKey::ReviewConfirm(RemovalMode::Zip.into(), 2);
    assert_eq!(text(Locale::It, recycle), "Sposta 3 elementi nel Cestino");
    assert_eq!(
        text(Locale::It, zip),
        "Crea 2 zip e sposta gli originali nel Cestino"
    );
    assert_eq!(text(Locale::En, recycle), "Move 3 items to the Recycle Bin");
    assert_eq!(
        text(Locale::En, zip),
        "Create 2 zips and move originals to the Recycle Bin"
    );
    for (count, label) in [
        (0, "Crea zip e sposta gli originali nel Cestino"),
        (1, "Crea 1 zip e sposta l’originale nel Cestino"),
    ] {
        assert_eq!(
            text(
                Locale::It,
                TextKey::ReviewConfirm(RemovalMode::Zip.into(), count)
            ),
            label
        );
    }
}

#[test]
fn selection_counts_and_space_are_localized() {
    use gigasift_app::{SelectionSummary, text::selection_status};

    let selection = SelectionSummary {
        count: 1,
        allocated: 4096,
        share: Some(1250),
    };
    assert_eq!(
        selection_status(Locale::It, selection, 32768),
        "1 elemento selezionato · 4,0 KiB su 32,0 KiB analizzati (12,50%)"
    );
    assert_eq!(
        selection_status(Locale::En, selection, 32768),
        "1 item selected · 4.0 KiB of 32.0 KiB scanned (12.50%)"
    );
    assert_eq!(
        text(Locale::It, TextKey::SelectedItems(2)),
        "2 elementi selezionati"
    );
    assert_eq!(
        text(Locale::En, TextKey::SelectedItems(2)),
        "2 items selected"
    );
}

#[test]
fn dates_and_labels_follow_the_window_language() {
    let local = Some(LocalDateTime {
        year: 2026,
        month: 12,
        day: 29,
        hour: 19,
        minute: 35,
    });

    assert_eq!(format_date(Locale::It, local), "29/12/2026 19:35");
    assert_eq!(format_date(Locale::En, local), "2026-12-29 19:35");
    assert_eq!(format_date(Locale::It, None), "—");
    assert_eq!(format_date(Locale::En, None), "—");
    assert_eq!(text(Locale::It, TextKey::Folders), "Cartelle");
    assert_eq!(text(Locale::En, TextKey::Folders), "Folders");
}

#[test]
fn signed_space_is_localized_and_keeps_its_sign() {
    use gigasift_app::text::space_status;
    assert_eq!(
        space_status(Locale::En, 1024, 2048),
        ["Used: 1.0 KiB", "Unattributed space: −1.0 KiB"]
    );
    assert_eq!(
        space_status(Locale::It, 2048, 1024),
        ["Usati: 2,0 KiB", "Spazio non attribuito: +1,0 KiB"]
    );
    assert_eq!(
        space_status(Locale::En, 0, 0)[1],
        "Unattributed space: +0 B"
    );
}

#[test]
fn window_names_drives_and_counts_matches() {
    use gigasift_app::{SearchState, host::VolumeSkipReason};

    assert_eq!(text(Locale::It, TextKey::Volumes), "Dischi");
    assert_eq!(text(Locale::It, TextKey::ChooseVolume), "Scegli un disco.");
    assert_eq!(
        text(Locale::It, TextKey::SkippedVolume(VolumeSkipReason::Locked)),
        "Il disco è bloccato. Sbloccalo e riprova."
    );
    let status = TextKey::SearchStatus(SearchState {
        found: 2,
        running: false,
        limited: false,
    });
    assert_eq!(text(Locale::It, status), "Trovati: 2");
    assert_eq!(text(Locale::En, status), "Found: 2");
}

#[test]
fn problem_text_ends_with_a_sentence_when_the_scan_is_lost() {
    use gigasift_app::{Problem, ViewState};

    let view = ViewState {
        error: Some(Problem::ReadFailed),
        no_scan_to_show: true,
        ..ViewState::default()
    };
    for (locale, sentence) in [
        (Locale::En, "There is no scan to show."),
        (Locale::It, "Non c’è nessuna analisi da mostrare."),
    ] {
        let problem = text(locale, TextKey::Problem(Problem::ReadFailed));
        assert_eq!(
            view.problem_text(locale),
            Some(format!("{problem} {sentence}"))
        );
    }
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

fn suggested(rule: RuleId, level: Level, action: Action) -> Suggested {
    Suggested {
        index: 0,
        check: CheckState::Empty,
        rule,
        level,
        action,
        bytes: 4096,
        items: 1,
        waits_for: 0,
        evidence: Evidence {
            app: None,
            days_still: Some(400),
            use_unchecked: false,
        },
        synced: false,
        open: false,
    }
}

#[test]
fn every_rule_says_why_and_what_happens_in_both_languages() {
    let thresholds = Thresholds::default();
    for rule in RULES {
        for level in [Level::Safe, Level::Review, Level::Info] {
            for app in [None, Some("Docker"), Some("Chrome")] {
                let mut suggested = suggested(rule, level, Action::Delete);
                suggested.evidence.app = app;
                let [it, en] = [Locale::It, Locale::En]
                    .map(|locale| suggestion_text(locale, &suggested, &thresholds));
                for text in [&it, &en] {
                    for part in [&text.title, &text.why, &text.then] {
                        assert!(!part.is_empty() && !part.contains(['{', '}']), "{part}");
                        assert!(!part.starts_with(char::is_lowercase), "{part}");
                    }
                }
                assert!(it.why != en.why && it.then != en.then, "{rule:?}");
            }
        }
    }

    let mut zip = suggested(RuleId::StillFolders, Level::Review, Action::Zip);
    zip.waits_for = 2;
    zip.synced = true;
    let text = suggestion_text(Locale::En, &zip, &thresholds);
    assert_eq!(
        text.why,
        "A folder of 100.0 MiB or more, unchanged for more than 365 days. A zip would shrink it \
         by at least 30%. Last changed 400 days ago."
    );
    assert!(text.then.starts_with("First remove the folders inside"));
    assert!(text.then.ends_with("from your other devices."));
}

#[test]
fn an_unchecked_use_is_said_and_never_called_safe() {
    let thresholds = Thresholds::default();
    let mut unchecked = suggested(RuleId::TempFiles, Level::Review, Action::Delete);
    unchecked.evidence.use_unchecked = true;
    let text = suggestion_text(Locale::En, &unchecked, &thresholds);
    assert_eq!(
        text.why,
        "Unchanged for at least 1 day. Could not check whether a program is using them."
    );
    let titles = [Level::Safe, Level::Review].map(|level| level_title(Locale::It, level));
    assert_eq!(titles, ["Sicuri", "Da valutare"]);
}

#[test]
fn the_page_of_suggestions_counts_one_and_many() {
    use gigasift_app::suggest::SeekStep;
    let say = |note| text(Locale::En, TextKey::Suggest(note));
    assert!(say(SuggestNote::Preselected(1)).starts_with("1 safe item is"));
    assert!(say(SuggestNote::Preselected(1200)).starts_with("1,200 safe items are"));
    assert_eq!(
        say(SuggestNote::Step(SeekStep::EstimatingZip {
            number: 2,
            of: 9
        })),
        "Estimating zip 2 of 9"
    );
}
