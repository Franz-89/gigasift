//! Temporary files and caches.

mod common;

use common::{DAY, Fixture, NOW, Scene};
use gigasift_core::record::Flags;
use gigasift_rules::{Answer, Level, PlaceKind, Question, RuleId};

/// Files of 10 bytes, `age` days old, below the three places of a user.
fn scene(files: &[&str], age: i64) -> Scene {
    let mut fixture = Fixture::new();
    fixture
        .dir("Local")
        .dir("Roaming")
        .dir("Shared")
        .dir("Windows")
        .dir("Programs");
    for file in files {
        fixture.file(file, 10, age);
    }
    let mut scene = fixture.build();
    scene
        .place("Local", PlaceKind::LocalData)
        .place("Roaming", PlaceKind::RoamingData)
        .place("Shared", PlaceKind::SharedData)
        .place("Windows", PlaceKind::Windows)
        .place("Programs", PlaceKind::Programs);
    scene
}

#[test]
fn temporary_files_are_graded_by_age() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/old", 1, 8)
        .file("Temp/week", 2, 7)
        .file("Temp/day", 4, 1)
        .file("Temp/new", 8, 0)
        .file("Temp/mixed/old", 16, 30)
        .file("Temp/mixed/new", 32, 0);
    let mut scene = fixture.build();
    scene.place("Temp", PlaceKind::Temp);
    for path in [
        "Temp/old",
        "Temp/week",
        "Temp/day",
        "Temp/new",
        "Temp/mixed",
    ] {
        scene.unused(path);
    }
    let found: Vec<_> = scene
        .suggest()
        .suggestions
        .iter()
        .map(|s| (s.level, scene.paths(s), s.bytes, s.evidence.days_still))
        .collect();
    assert_eq!(
        found,
        [
            (Level::Safe, vec!["Temp/old".to_owned()], 1, Some(8)),
            (
                Level::Review,
                vec!["Temp/week".to_owned(), "Temp/day".to_owned()],
                6,
                Some(1)
            ),
        ]
    );
}

#[test]
fn temporary_files_need_to_be_known_unused() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/a", 10, 30)
        .file("Temp/new", 10, 0)
        .file("Temp/empty", 0, 30);
    let mut scene = fixture.build();
    scene.place("Temp", PlaceKind::Temp);
    let outcome = scene.suggest();
    assert!(outcome.suggestions.is_empty());
    assert_eq!(outcome.questions, [Question::InUse(scene.node("Temp/a"))]);
}

#[test]
fn temporary_files_whose_use_cannot_be_told_are_only_to_be_reviewed() {
    let mut fixture = Fixture::new();
    fixture
        .file("Temp/closed", 1, 30)
        .file("Temp/large", 2, 30)
        .file("Temp/week", 4, 3)
        .file("Temp/late", 8, 3);
    let mut scene = fixture.build();
    scene.place("Temp", PlaceKind::Temp);
    scene.unused("Temp/closed").unused("Temp/week");
    for path in ["Temp/large", "Temp/late"] {
        let node = scene.node(path);
        scene.answers.push(Answer::InUseUnknown(node));
    }
    let outcome = scene.suggest();

    assert!(outcome.questions.is_empty());
    let told: Vec<_> = outcome
        .suggestions
        .iter()
        .map(|s| (s.level, s.evidence.use_unchecked, s.nodes.clone(), s.bytes))
        .collect();
    let at = |path| scene.node(path);
    // Checked and unchecked are told apart, however old.
    assert_eq!(
        told,
        [
            (Level::Safe, false, vec![at("Temp/closed")], 1),
            (
                Level::Review,
                true,
                vec![at("Temp/large"), at("Temp/late")],
                10
            ),
            (Level::Review, false, vec![at("Temp/week")], 4),
        ]
    );
}

#[test]
fn what_is_in_use_stays_out_and_a_doubt_outweighs_an_unused() {
    let mut fixture = Fixture::new();
    fixture.file("Temp/a", 1, 30).file("Temp/b", 2, 30);
    let mut scene = fixture.build();
    scene.place("Temp", PlaceKind::Temp);
    scene.unused("Temp/a");
    let (a, b) = (scene.node("Temp/a"), scene.node("Temp/b"));
    scene.answers.extend([
        Answer::InUseUnknown(a),
        Answer::InUseUnknown(b),
        Answer::InUse(b, true),
    ]);
    let outcome = scene.suggest();

    assert_eq!(outcome.suggestions.len(), 1);
    assert_eq!(outcome.suggestions[0].level, Level::Review);
    assert_eq!(outcome.suggestions[0].nodes, [a]);
}

#[test]
fn system_elements_and_dates_that_prove_nothing_are_left_out() {
    let mut fixture = Fixture::new();
    fixture
        .entry("Temp/system", Flags::SYSTEM, 10, NOW - 30 * DAY)
        .entry("Temp/unknown", Flags::default(), 10, i64::MIN)
        .entry("Temp/future", Flags::default(), 10, NOW + DAY)
        .file("Temp/half/old", 10, 30)
        .entry("Temp/half/unknown", Flags::default(), 10, i64::MIN)
        .entry("Temp/hidden", Flags::HIDDEN, 10, NOW - 30 * DAY);
    let mut scene = fixture.build();
    scene.place("Temp", PlaceKind::Temp);
    let outcome = scene.suggest();
    assert_eq!(
        outcome.questions,
        [Question::InUse(scene.node("Temp/hidden"))]
    );
}

#[test]
fn browser_caches_only_and_only_when_closed() {
    let files = [
        "Local/Google/Chrome/User Data/Default/Cache/f",
        "Local/google/chrome/user data/Profile 2/Code Cache/f",
        "Local/Google/Chrome/User Data/Guest Profile/GPUCache/f",
        "Local/Google/Chrome/User Data/ShaderCache/f",
        "Local/Google/Chrome/User Data/GrShaderCache/f",
        "Local/Google/Chrome/User Data/Profile X/Cache/f",
        "Local/Google/Chrome/User Data/Profile /Cache/f",
        "Local/Google/Chrome/User Data/Snapshots/Cache/f",
        "Local/Google/Chrome/User Data/Default/Network/Cookies",
        "Local/Google/Chrome/User Data/Default/Login Data",
        "Local/Google/Chrome/User Data/Default/History",
        "Local/Google/Chrome/User Data/Default/Local Storage/f",
        "Local/Google/Chrome/User Data/Default/Service Worker/CacheStorage/f",
        "Local/Google/Chrome/User Data/Default/IndexedDB/f",
        "Local/Mozilla/Firefox/Profiles/x.default/cache2/f",
        "Local/Opera Software/Opera Stable/Cache/f",
        "Roaming/Opera Software/Opera Stable/Default/Code Cache/f",
    ];
    let mut scene = scene(&files, 0);
    assert_eq!(
        scene.proposed(RuleId::BrowserCache),
        [
            "Local/Google/Chrome/User Data/Default/Cache",
            "Local/Google/Chrome/User Data/GrShaderCache",
            "Local/Google/Chrome/User Data/Guest Profile/GPUCache",
            "Local/Google/Chrome/User Data/ShaderCache",
            "Local/Mozilla/Firefox/Profiles/x.default/cache2",
            "Local/Opera Software/Opera Stable/Cache",
            "Local/google/chrome/user data/Profile 2/Code Cache",
            "Roaming/Opera Software/Opera Stable/Default/Code Cache",
        ]
    );
    let outcome = scene.suggest();
    let apps: Vec<_> = outcome
        .suggestions
        .iter()
        .map(|s| (s.evidence.app, s.level, s.bytes))
        .collect();
    assert_eq!(
        apps,
        [
            (Some("Google Chrome"), Level::Safe, 50),
            (Some("Opera"), Level::Safe, 20),
            (Some("Firefox"), Level::Safe, 10),
        ]
    );

    scene.running = Some(vec!["CHROME.EXE", "opera.exe"]);
    assert_eq!(
        scene.proposed(RuleId::BrowserCache),
        ["Local/Mozilla/Firefox/Profiles/x.default/cache2"]
    );
    scene.running = None;
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn thumbnails_and_graphics_caches_at_any_age() {
    let files = [
        "Local/Microsoft/Windows/Explorer/thumbcache_256.db",
        "Local/Microsoft/Windows/Explorer/IconCache_32.DB",
        "Local/Microsoft/Windows/Explorer/ExplorerStartupLog.etl",
        "Local/Microsoft/Windows/Explorer/thumbcache_.dbx",
        "Local/D3DSCache/f",
        "Local/NVIDIA/DXCache/f",
        "Local/NVIDIA/GLCache/f",
        "Local/AMD/DxCache/f",
        "Local/AMD/DxcCache/f",
        "Local/AMD/VkCache/f",
    ];
    let mut scene = scene(&files, 0);
    scene.running = None;
    assert_eq!(
        scene.proposed(RuleId::Thumbnails),
        [
            "Local/Microsoft/Windows/Explorer/IconCache_32.DB",
            "Local/Microsoft/Windows/Explorer/thumbcache_256.db",
        ]
    );
    assert_eq!(scene.proposed(RuleId::GraphicsCache).len(), 6);
}

#[test]
fn crash_reports_only_after_thirty_days() {
    let wer = "Microsoft/Windows/WER";
    let reports = [
        "Local/CrashDumps/app.dmp".to_owned(),
        "Local/CrashDumps/app.MDMP".to_owned(),
        format!("Local/{wer}/ReportArchive/AppCrash_a/Report.wer"),
        format!("Local/{wer}/ReportQueue/AppHang_b/Report.wer"),
        format!("Shared/{wer}/ReportArchive/Critical_c/Report.wer"),
        format!("Shared/{wer}/ReportQueue/Kernel_d/Report.wer"),
        format!("Shared/{wer}/ReportQueue/NonCritical_e/Report.wer"),
        "Windows/Minidump/m.dmp".to_owned(),
        "Windows/MEMORY.DMP".to_owned(),
        "Windows/LiveKernelReports/top.dmp".to_owned(),
        "Windows/LiveKernelReports/WATCHDOG/w.dmp".to_owned(),
    ];
    let others = [
        "Local/CrashDumps/notes.txt".to_owned(),
        "Local/CrashDumps/folder.dmp/f".to_owned(),
        format!("Local/{wer}/ReportQueue/Other_x/Report.wer"),
        format!("Local/{wer}/ReportQueue/AppCrash_file"),
        "Windows/Minidump/readme.txt".to_owned(),
        "Windows/LiveKernelReports/WATCHDOG/log.txt".to_owned(),
    ];
    let files: Vec<&str> = reports.iter().chain(&others).map(String::as_str).collect();
    assert_eq!(
        scene(&files, 30).proposed(RuleId::CrashReports),
        Vec::<String>::new()
    );
    let scene = scene(&files, 31);
    let mut expected: Vec<String> = reports
        .iter()
        .map(|p| p.trim_end_matches("/Report.wer").to_owned())
        .collect();
    expected.sort();
    assert_eq!(scene.proposed(RuleId::CrashReports), expected);
    let outcome = scene.suggest();
    assert_eq!(outcome.suggestions.len(), 1);
    assert_eq!(outcome.suggestions[0].level, Level::Safe);
    assert_eq!(outcome.suggestions[0].evidence.days_still, Some(31));
}

#[test]
fn new_teams_profiles_and_its_web_view() {
    let web = "Local/Packages/MSTeams_8wekyb3d8bbwe/LocalCache/Microsoft/MSTeams/EBWebView";
    let files = [
        format!("{web}/Default/Cache/f"),
        format!("{web}/WV2Profile_tfw/Cache/f"),
        format!("{web}/Other/Cache/f"),
    ];
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let mut scene = scene(&files, 0);
    assert_eq!(scene.proposed(RuleId::AppCache).len(), 2);
    scene.running = Some(vec!["msedgewebview2.exe"]);
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn nvidia_cache_below_the_profile() {
    let mut fixture = Fixture::new();
    fixture.file(
        "me/AppData/LocalLow/NVIDIA/PerDriverVersion/DXCache/f",
        10,
        0,
    );
    let mut scene = fixture.build();
    scene.place("me", PlaceKind::Profile);
    assert_eq!(
        scene.proposed(RuleId::GraphicsCache),
        ["me/AppData/LocalLow/NVIDIA/PerDriverVersion/DXCache"]
    );
}

#[test]
fn other_app_caches_are_reviewed_when_closed() {
    let files = [
        "Roaming/discord/Cache/f",
        "Roaming/Slack/Code Cache/f",
        "Roaming/Microsoft/Teams/GPUCache/f",
        "Local/Packages/MSTeams_8wekyb3d8bbwe/LocalCache/Microsoft/MSTeams/EBWebView/Default/Cache/f",
        "Local/Spotify/Data/f",
        "Local/Spotify/Storage/f",
        "Local/Spotify/Browser/Cache/f",
        "Roaming/Adobe/Common/Media Cache Files/f",
        "Roaming/Adobe/Common/Media Cache/f",
        "Programs/Steam/steamapps/shadercache/f",
    ];
    let mut scene = scene(&files, 0);
    let found = scene.proposed(RuleId::AppCache);
    assert_eq!(found.len(), files.len() - 2);
    assert!(
        !found
            .iter()
            .any(|p| p.contains("Storage") || p.contains("Spotify/Data"))
    );
    assert!(
        scene
            .suggest()
            .suggestions
            .iter()
            .all(|s| s.level == Level::Review)
    );
    scene.running = Some(vec![
        "discord.exe",
        "slack.exe",
        "teams.exe",
        "ms-teams.exe",
        "spotify.exe",
        "adobe premiere pro.exe",
        "steam.exe",
    ]);
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn a_row_applies_only_below_its_own_place() {
    let mut scene = scene(&["Roaming/D3DSCache/f", "Local/discord/Cache/f"], 0);
    assert_eq!(scene.suggest(), Default::default());
    scene.places.clear();
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn a_folder_named_like_a_thumbnail_cache_is_not_one() {
    let mut scene = scene(&["Local/Microsoft/Windows/Explorer/thumbcache_1.db/f"], 0);
    scene.running = None;
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn a_file_named_like_a_cache_folder_is_not_one() {
    let scene = scene(
        &[
            "Local/Google/Chrome/User Data/Default/Cache",
            "Local/D3DSCache",
            "Roaming/discord/Cache",
            "Local/pip/Cache",
        ],
        0,
    );
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn a_cache_not_read_completely_is_not_proposed() {
    let mut scene = scene(
        &[
            "Local/D3DSCache/locked/f",
            "Local/NVIDIA/DXCache/f",
            "Roaming/discord/Cache/locked/f",
        ],
        0,
    );
    scene.unreadable = vec![
        scene.node("Local/D3DSCache/locked"),
        scene.node("Local/NVIDIA/DXCache"),
        scene.node("Roaming/discord/Cache/locked"),
    ];
    assert_eq!(scene.suggest(), Default::default());
}
