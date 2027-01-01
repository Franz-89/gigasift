//! Files a developer's tools make again, and package caches.

mod common;

use common::{DAY, Fixture, NOW, Scene};
use gigasift_core::record::Flags;
use gigasift_rules::{
    Action, Answer, Level, PlaceKind, Question, RuleId, Suggestion, project_internals,
};

/// Files of 10 bytes, still for `age` days.
fn scene(files: &[&str], age: i64) -> Scene {
    let mut fixture = Fixture::new();
    for file in files {
        fixture.file(file, 10, age);
    }
    fixture.build()
}

fn regenerable(scene: &Scene) -> Vec<Suggestion> {
    let mut suggestions = scene.suggest().suggestions;
    suggestions.retain(|s| s.rule == RuleId::Regenerable);
    suggestions
}

/// Level and kind of each proposed folder, sorted by path.
fn graded(scene: &Scene) -> Vec<(String, Level, &'static str)> {
    let mut found: Vec<_> = regenerable(scene)
        .iter()
        .flat_map(|s| {
            let app = s.evidence.app.unwrap();
            scene.paths(s).into_iter().map(move |p| (p, s.level, app))
        })
        .collect();
    found.sort();
    found
}

fn levels(scene: &Scene) -> Vec<(String, Level)> {
    graded(scene).into_iter().map(|(p, l, _)| (p, l)).collect()
}

fn owned(expected: &[(&str, Level)]) -> Vec<(String, Level)> {
    expected.iter().map(|&(p, l)| (p.to_owned(), l)).collect()
}

fn internals(scene: &Scene) -> Vec<String> {
    let mut paths: Vec<String> = project_internals(&scene.tree)
        .into_iter()
        .map(|n| {
            let parts = scene.tree.path(n);
            String::from_utf8_lossy(&parts[1..].join(&b'/')).into_owned()
        })
        .collect();
    paths.sort();
    paths
}

const EVERY_KIND: &[&str] = &[
    "rs/Cargo.toml",
    "rs/Cargo.lock",
    "rs/target/CACHEDIR.TAG",
    "rs2/Cargo.toml",
    "rs2/target/.rustc_info.json",
    "js/package.json",
    "js/yarn.lock",
    "js/node_modules/a/index.js",
    "js/.next/f",
    "js/.nuxt/f",
    "js/.svelte-kit/f",
    "js/.turbo/f",
    "js/.parcel-cache/f",
    "cs/app.csproj",
    "cs/packages.lock.json",
    "cs/obj/project.assets.json",
    "cs/bin/Debug/net8.0/app.dll",
    "cs/bin/x64/Release/app.dll",
    "fs/app.fsproj",
    "fs/obj/app.fsproj.nuget.g.props",
    "mvn/pom.xml",
    "mvn/target/classes/A.class",
    "gr/build.gradle.kts",
    "gr/gradle.lockfile",
    "gr/build/libs/a.jar",
    "gr/.gradle/f",
    "py/pyproject.toml",
    "py/uv.lock",
    "py/.venv/pyvenv.cfg",
    "py/src/pkg/__pycache__/a.cpython-312.pyc",
    "py/.pytest_cache/f",
    "py/.mypy_cache/f",
    "py/.ruff_cache/f",
    "py/.tox/f",
    "py2/requirements-dev.txt",
    "py2/env/pyvenv.cfg",
    "py3/setup.py",
    "py3/venv/pyvenv.cfg",
    "py4/Pipfile",
    "py4/venv/pyvenv.cfg",
];

#[test]
fn each_kind_is_recognised_and_graded() {
    use Level::{Review, Safe};
    let scene = scene(EVERY_KIND, 31);
    let expected = [
        ("cs/bin", Review, ".NET"),
        ("cs/obj", Safe, ".NET"),
        ("fs/obj", Review, ".NET"),
        ("gr/.gradle", Safe, "Java"),
        ("gr/build", Safe, "Java"),
        ("js/.next", Safe, "Node"),
        ("js/.nuxt", Safe, "Node"),
        ("js/.parcel-cache", Safe, "Node"),
        ("js/.svelte-kit", Safe, "Node"),
        ("js/.turbo", Safe, "Node"),
        ("js/node_modules", Safe, "Node"),
        ("mvn/target", Review, "Java"),
        ("py/.mypy_cache", Safe, "Python"),
        ("py/.pytest_cache", Safe, "Python"),
        ("py/.ruff_cache", Safe, "Python"),
        ("py/.tox", Review, "Python"),
        ("py/.venv", Safe, "Python"),
        ("py/src/pkg/__pycache__", Safe, "Python"),
        ("py2/env", Review, "Python"),
        ("py3/venv", Review, "Python"),
        ("py4/venv", Review, "Python"),
        ("rs/target", Safe, "Rust"),
        ("rs2/target", Review, "Rust"),
    ];
    assert_eq!(
        graded(&scene),
        expected.map(|(p, l, k)| (p.to_owned(), l, k))
    );
    let paths: Vec<_> = expected.iter().map(|e| e.0).collect();
    assert_eq!(internals(&scene), paths);
    for suggestion in regenerable(&scene) {
        assert_eq!(suggestion.action, Action::Delete);
        assert_eq!(suggestion.evidence.days_still, Some(31));
    }
    // One suggestion for each level and kind.
    assert_eq!(regenerable(&scene).len(), 9);
}

#[test]
fn near_misses_are_not_recognised() {
    let files = [
        // No project file beside.
        "a/target/CACHEDIR.TAG",
        "a/node_modules/x",
        "a/build/classes/x",
        "a/env/pyvenv.cfg",
        "a/obj/project.assets.json",
        "a/__pycache__/x.pyc",
        "a/.pytest_cache/x",
        // A project file, but the folder holds the user's own things.
        "rs/Cargo.toml",
        "rs/target/photo.jpg",
        "mvn/pom.xml",
        "mvn/target/photo.jpg",
        "gr/build.gradle",
        "gr/build/photo.jpg",
        "cs/app.csproj",
        "cs/obj/photo.jpg",
        "cs/bin/Debug/photo.jpg",
        "cs2/app.vbproj",
        "cs2/obj/project.assets.json",
        "cs2/bin/photo.jpg",
        "cs2/bin/Debug/x.dll",
        "cs3/app.csproj",
        "cs3/obj/project.assets.json",
        "cs3/bin/holiday/photo.jpg",
        "py/setup.py",
        "py/env/photo.jpg",
        "py/__pycache__/x.pyc",
        "py/__pycache__/notes.txt",
        "js/package.json",
        "js/dist/x",
        "js/build/x",
        "js/out/x",
    ];
    let scene = scene(&files, 31);
    assert_eq!(internals(&scene), ["cs2/obj", "cs3/obj"]);
}

#[test]
fn safe_needs_a_project_still_and_proven_so() {
    use Level::{Review, Safe};
    let mut fixture = Fixture::new();
    for (project, age) in [("still", 31), ("active", 30)] {
        fixture
            .file(&format!("{project}/package.json"), 10, 400)
            .file(&format!("{project}/yarn.lock"), 10, 400)
            .file(&format!("{project}/src/a.js"), 10, age)
            // Neither counts: they are not the project's own files.
            .file(&format!("{project}/node_modules/x"), 10, 0)
            .file(&format!("{project}/.git/index"), 10, 0);
    }
    for project in ["undated", "unread", "partial"] {
        fixture
            .file(&format!("{project}/package.json"), 10, 400)
            .file(&format!("{project}/yarn.lock"), 10, 400)
            .file(&format!("{project}/node_modules/sub/x"), 10, 400)
            .dir(&format!("{project}/src"));
    }
    fixture.entry("undated/src/a", Flags::default(), 10, i64::MIN);
    let mut scene = fixture.build();
    scene.unreadable = vec![
        scene.node("unread/src"),
        scene.node("partial/node_modules/sub"),
    ];
    for project in ["still", "active"] {
        let node = scene.node(&format!("{project}/node_modules"));
        scene.answers.push(Answer::Versioned(node, false));
    }
    assert_eq!(
        levels(&scene),
        owned(&[
            ("active/node_modules", Review),
            ("partial/node_modules", Review),
            ("still/node_modules", Safe),
            ("undated/node_modules", Review),
            ("unread/node_modules", Review),
        ])
    );
}

#[test]
fn under_git_the_answer_decides() {
    let files = [
        "repo/.git/HEAD",
        "repo/app/Cargo.toml",
        "repo/app/Cargo.lock",
        "repo/app/target/CACHEDIR.TAG",
        // The `.git` of a submodule or worktree is a file.
        "work/.git",
        "work/package.json",
        "work/node_modules/x",
    ];
    let mut scene = scene(&files, 31);
    let target = scene.node("repo/app/target");
    let modules = scene.node("work/node_modules");
    let outcome = scene.suggest();
    assert!(outcome.suggestions.is_empty());
    assert_eq!(outcome.questions.len(), 2);
    assert!(outcome.questions.contains(&Question::Versioned(target)));
    assert!(outcome.questions.contains(&Question::Versioned(modules)));

    scene.answers = vec![
        Answer::Versioned(target, false),
        Answer::Versioned(modules, false),
        Answer::Versioned(modules, true),
    ];
    assert_eq!(levels(&scene), owned(&[("repo/app/target", Level::Safe)]));
    assert!(scene.suggest().questions.is_empty());
}

#[test]
fn part_of_a_volume_cannot_tell_what_is_above_it() {
    let files = ["p/package.json", "p/node_modules/x"];
    let mut scene = scene(&files, 31);
    scene.whole_volume = false;
    let modules = scene.node("p/node_modules");
    assert_eq!(scene.suggest().questions, [Question::Versioned(modules)]);
    scene.answers = vec![Answer::Versioned(modules, false)];
    assert_eq!(regenerable(&scene).len(), 1);
}

/// Nothing proves a folder is a member of the workspace above it.
#[test]
fn a_lock_counts_only_beside_the_project_file() {
    use Level::{Review, Safe};
    let mut fixture = Fixture::new();
    for file in [
        "rs/Cargo.toml",
        "rs/Cargo.lock",
        "rs/target/CACHEDIR.TAG",
        "rs/a/Cargo.toml",
        "rs/a/target/CACHEDIR.TAG",
        "js/package.json",
        "js/pnpm-lock.yaml",
        "js/a/package.json",
        "js/a/node_modules/x",
        "js/b/package.json",
        "js/b/package-lock.json",
        "js/b/node_modules/x",
    ] {
        fixture.file(file, 10, 31);
    }
    // Recent work above a member says nothing about it.
    fixture.file("rs/lib.rs", 10, 1);
    assert_eq!(
        levels(&fixture.build()),
        owned(&[
            ("js/a/node_modules", Review),
            ("js/b/node_modules", Safe),
            ("rs/a/target", Review),
            ("rs/target", Review),
        ])
    );
}

#[test]
fn a_repository_inside_keeps_the_folder() {
    let files = [
        "a/package.json",
        "a/node_modules/fork/.git/HEAD",
        "b/package.json",
        "b/node_modules/deep/er/.git",
        "c/package.json",
        "c/.next/.git/HEAD",
    ];
    let mut scene = scene(&files, 31);
    scene.whole_volume = false;
    assert_eq!(scene.suggest(), Default::default());
}

#[test]
fn large_files_of_project_internals_are_left_alone() {
    let mut fixture = Fixture::new();
    for file in [
        "p/package.json",
        "p/node_modules/big.bin",
        "p/.git/pack",
        "loose/.git/pack",
        "q/package.json",
        "q/node_modules/big.bin",
        "free.bin",
    ] {
        fixture.file(file, 2 << 30, 900);
    }
    let mut scene = fixture.build();
    // Versioned or not yet answered makes no difference.
    let p = scene.node("p/node_modules");
    scene.answers.push(Answer::Versioned(p, true));
    // The rest of `q` waits for the estimate of its zip.
    assert_eq!(
        scene.proposed(RuleId::LargeFiles),
        ["free.bin", "p/package.json"]
    );
}

#[test]
fn only_the_outermost_folder_is_proposed() {
    let files = [
        "p/package.json",
        "p/node_modules/dep/package.json",
        "p/node_modules/dep/node_modules/x",
    ];
    let scene = scene(&files, 31);
    assert_eq!(internals(&scene), ["p/node_modules"]);
    assert_eq!(levels(&scene), owned(&[("p/node_modules", Level::Review)]));
}

#[test]
fn only_in_the_users_own_area() {
    let project = |at: &str| [format!("{at}/package.json"), format!("{at}/node_modules/x")];
    let mut files = Vec::new();
    for at in [
        "Downloads/p",
        "Desktop/p",
        "Docs/p",
        "me/p",
        "me/.vscode/extensions/e",
        "me/AppData/LocalLow/p",
        "Programs/p",
        "Windows/p",
        "other/p",
        "Local/p",
        "Roaming/p",
        "Shared/p",
        "Temp/p",
        "App/resources/app",
        "system/p",
        "hidden/p",
    ] {
        files.extend(project(at));
    }
    files.push("App/app.exe".to_owned());
    for output in [".next", ".nuxt", ".svelte-kit"] {
        files.push(format!("App/resources/app/{output}/x"));
    }
    let mut fixture = Fixture::new();
    fixture
        .entry(
            "system",
            Flags::DIRECTORY | Flags::SYSTEM,
            0,
            NOW - 900 * DAY,
        )
        .entry(
            "hidden",
            Flags::DIRECTORY | Flags::HIDDEN,
            0,
            NOW - 900 * DAY,
        );
    for file in &files {
        fixture.file(file, 10, 31);
    }
    // A program inside `App` keeps its folders even one level further down.
    let mut scene = fixture.build();
    scene
        .place("Downloads", PlaceKind::Downloads)
        .place("Desktop", PlaceKind::Desktop)
        .place("Docs", PlaceKind::Personal)
        .place("me", PlaceKind::Profile)
        .place("Programs", PlaceKind::Programs)
        .place("Windows", PlaceKind::Windows)
        .place("other", PlaceKind::OtherProfile)
        .place("Local", PlaceKind::LocalData)
        .place("Roaming", PlaceKind::RoamingData)
        .place("Shared", PlaceKind::SharedData)
        .place("Temp", PlaceKind::Temp);
    let found: Vec<_> = levels(&scene).into_iter().map(|(p, _)| p).collect();
    assert_eq!(
        found,
        [
            "Desktop/p/node_modules",
            "Docs/p/node_modules",
            "Downloads/p/node_modules",
            "hidden/p/node_modules",
            "me/p/node_modules",
        ]
    );
}

#[test]
fn a_build_with_programs_is_still_the_projects_own() {
    let files = [
        "cs/app.csproj",
        "cs/obj/project.assets.json",
        "cs/bin/x64/app.exe",
        "rs/Cargo.toml",
        "rs/target/CACHEDIR.TAG",
        "rs/target/debug/app.exe",
    ];
    let found: Vec<_> = levels(&scene(&files, 31))
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    assert_eq!(found, ["cs/bin", "cs/obj", "rs/target"]);
}

#[test]
fn ignored_folders_are_left_out() {
    let files = [
        "a/package.json",
        "a/node_modules/x",
        "a/node_modules/keep/y",
        "b/package.json",
        "b/node_modules/x",
    ];
    let mut scene = scene(&files, 31);
    scene.ignored = vec![scene.node("a/node_modules/keep")];
    assert_eq!(levels(&scene), owned(&[("b/node_modules", Level::Review)]));
}

#[test]
fn an_old_download_is_proposed_whole_and_a_fresh_one_in_parts() {
    let mut fixture = Fixture::new();
    for (name, age) in [("old", 200), ("new", 31)] {
        fixture
            .file(&format!("Downloads/{name}/package.json"), 10, age)
            .file(&format!("Downloads/{name}/node_modules/x"), 60 << 20, age);
    }
    let mut scene = fixture.build();
    scene.place("Downloads", PlaceKind::Downloads);
    // The folders made on the way date from long ago, so only `new` is recent.
    assert_eq!(scene.proposed(RuleId::OldDownloads), ["Downloads/old"]);
    assert_eq!(
        scene.proposed(RuleId::Regenerable),
        ["Downloads/new/node_modules"]
    );
}

#[test]
fn package_caches_are_reviewed_at_any_age() {
    let caches = [
        "Local/npm-cache/_cacache",
        "Local/Yarn/Cache",
        "Local/pip/Cache",
        "Local/NuGet/v3-cache",
        "Local/Composer/files",
        "Local/Composer/repo",
        "me/.cargo/registry/cache",
        "me/.cargo/registry/src",
        "me/.nuget/packages",
        "me/.gradle/caches/modules-2/files-2.1",
        "me/go/pkg/mod/cache/download",
    ];
    let others = [
        "me/.cargo/git/checkouts/f",
        "me/.cargo/bin/f",
        "me/.m2/repository/f",
        "Local/pnpm/store/f",
        "Local/npm-cache/_npx/f",
        "Local/uv/cache/f",
        "Local/Composer/vcs/f",
        "me/.gradle/caches/8.5/f",
        "me/.gradle/caches/modules-2/metadata-2/f",
    ];
    let mut fixture = Fixture::new();
    for cache in caches {
        fixture.file(&format!("{cache}/f"), 10, 0);
    }
    for other in others {
        fixture.file(other, 10, 900);
    }
    let mut scene = fixture.build();
    scene
        .place("Local", PlaceKind::LocalData)
        .place("me", PlaceKind::Profile);
    scene.running = None;
    let mut expected = caches.map(str::to_owned);
    expected.sort();
    assert_eq!(scene.proposed(RuleId::PackageCache), expected);
    assert!(
        scene
            .suggest()
            .suggestions
            .iter()
            .all(|s| s.level == Level::Review && s.action == Action::Delete)
    );
}
