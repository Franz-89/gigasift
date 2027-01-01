mod common;

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use common::{Answer, Fake, PLAIN};
use gigasift_archive::{Error, ErrorKind, Facts, Reason, Refusals, Survey, survey};
use gigasift_core::scan::Progress;
use tempfile::TempDir;

/// A temporary folder holding the chosen folder `data`.
fn folder() -> (TempDir, PathBuf) {
    let temp = TempDir::new().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    (temp, data)
}

fn run(folder: &Path, platform: &Fake) -> Result<Survey, Error> {
    survey(folder, platform, &Progress::default())
}

fn refusals(result: Result<Survey, Error>) -> Refusals {
    match result.expect_err("the folder must be refused").kind {
        ErrorKind::Refused(refusals) => refusals,
        other => panic!("not refused: {other:?}"),
    }
}

fn reasons(refusals: &Refusals) -> Vec<Reason> {
    refusals.listed().iter().map(|r| r.reason).collect()
}

fn names(survey: &Survey) -> Vec<&str> {
    survey.entries().iter().map(|e| e.archive_name()).collect()
}

#[test]
fn lists_files_and_folders_in_name_order_with_parents_first() {
    let (_temp, data) = folder();
    fs::create_dir_all(data.join("b/empty")).unwrap();
    fs::write(data.join("b/two"), "22").unwrap();
    fs::write(data.join("a"), "1").unwrap();
    fs::write(data.join("b-side"), "").unwrap();
    let progress = Progress::default();

    let survey = survey(&data, &Fake::default(), &progress).unwrap();

    assert_eq!(
        names(&survey),
        [
            "data/",
            "data/a",
            "data/b-side",
            "data/b/",
            "data/b/empty/",
            "data/b/two"
        ]
    );
    assert_eq!(
        (survey.files(), survey.directories(), survey.bytes()),
        (3, 3, 3)
    );
    assert_eq!(progress.items(), 6);
    assert_eq!(survey.folder(), data);
    let two = &survey.entries()[5];
    assert_eq!(two.relative_path(), "b/two");
    assert_eq!(survey.path(two), data.join("b").join("two"));
    assert_eq!((two.size(), two.is_dir(), two.changed()), (2, false, 7));
    let root = &survey.entries()[0];
    assert_eq!(
        (root.relative_path(), root.is_dir(), root.size()),
        ("", true, 0)
    );
    assert_eq!(survey.path(root), data);
}

#[test]
fn an_empty_folder_is_one_entry() {
    let (_temp, data) = folder();
    let survey = run(&data, &Fake::default()).unwrap();
    assert_eq!(names(&survey), ["data/"]);
}

#[test]
fn keeps_modified_times_before_1970() {
    let (_temp, data) = folder();
    let old = UNIX_EPOCH - Duration::from_secs(86_400);
    let file = File::create(data.join("old")).unwrap();
    file.set_modified(old).unwrap();
    drop(file);

    let survey = run(&data, &Fake::default()).unwrap();

    assert_eq!(survey.entries()[1].modified(), old);
}

#[test]
fn every_fact_of_the_platform_refuses_the_entry() {
    let cases = [
        (
            Facts {
                link: true,
                ..PLAIN
            },
            Reason::Link,
        ),
        (Facts { names: 2, ..PLAIN }, Reason::SeveralNames),
        (
            Facts {
                encrypted: true,
                ..PLAIN
            },
            Reason::Encrypted,
        ),
        (
            Facts {
                cloud: true,
                ..PLAIN
            },
            Reason::Cloud,
        ),
        (
            Facts {
                extra_streams: true,
                ..PLAIN
            },
            Reason::ExtraStreams,
        ),
    ];
    for (facts, reason) in cases {
        let (_temp, data) = folder();
        fs::write(data.join("odd"), "x").unwrap();

        let found = refusals(run(&data, &Fake::new("odd", Answer::Facts(facts))));

        assert_eq!(reasons(&found), [reason]);
        assert_eq!(found.listed()[0].path, data.join("odd"));
        assert_eq!(found.total(), 1);
    }
}

#[test]
fn several_names_do_not_refuse_a_folder() {
    let (_temp, data) = folder();
    fs::create_dir(data.join("sub")).unwrap();
    let platform = Fake::new("sub", Answer::Facts(Facts { names: 3, ..PLAIN }));
    assert!(run(&data, &platform).is_ok());
}

#[test]
fn a_refused_folder_is_not_entered() {
    let (_temp, data) = folder();
    fs::create_dir(data.join("junction")).unwrap();
    fs::write(data.join("junction/inside"), "x").unwrap();
    let mut platform = Fake::new(
        "junction",
        Answer::Facts(Facts {
            link: true,
            ..PLAIN
        }),
    );
    platform
        .answers
        .insert("inside".into(), Answer::Fail(io::ErrorKind::Other));

    let found = refusals(run(&data, &platform));

    assert_eq!(reasons(&found), [Reason::Link]);
}

#[test]
fn the_chosen_folder_is_examined_too() {
    let (_temp, data) = folder();
    let platform = Fake::new(
        "data",
        Answer::Facts(Facts {
            cloud: true,
            ..PLAIN
        }),
    );
    let found = refusals(run(&data, &platform));
    assert_eq!(reasons(&found), [Reason::Cloud]);
    assert_eq!(found.listed()[0].path, data);
}

#[test]
fn lists_the_first_hundred_refusals_and_counts_them_all() {
    let (_temp, data) = folder();
    for number in 0..130 {
        fs::create_dir_all(data.join(format!("{number:03}"))).unwrap();
        fs::write(data.join(format!("{number:03}/locked")), "x").unwrap();
    }
    let platform = Fake::new(
        "locked",
        Answer::Facts(Facts {
            encrypted: true,
            ..PLAIN
        }),
    );

    let found = refusals(run(&data, &platform));

    assert_eq!(found.total(), 130);
    assert_eq!(found.listed().len(), 100);
}

#[test]
fn a_platform_error_stops_the_survey_and_names_the_path() {
    let (_temp, data) = folder();
    fs::write(data.join("bad"), "x").unwrap();
    let platform = Fake::new("bad", Answer::Fail(io::ErrorKind::PermissionDenied));

    let error = run(&data, &platform).unwrap_err();

    assert!(error.leftover.is_none());
    match error.kind {
        ErrorKind::Io { path, source } => {
            assert_eq!(path, data.join("bad"));
            assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_entry_that_vanishes_is_a_change() {
    for directory in [false, true] {
        let (_temp, data) = folder();
        fs::write(data.join("a"), "x").unwrap();
        let gone = data.join("b");
        if directory {
            fs::create_dir(&gone).unwrap();
        } else {
            fs::write(&gone, "x").unwrap();
        }

        let error = run(&data, &Fake::new("a", Answer::Remove(gone.clone(), PLAIN))).unwrap_err();

        assert!(matches!(error.kind, ErrorKind::Changed(path) if path == gone));
    }
}

#[test]
fn stops_when_cancelled() {
    let (_temp, data) = folder();
    fs::write(data.join("a"), "x").unwrap();
    fs::write(data.join("b"), "x").unwrap();
    let progress = Progress::default();
    let platform = Fake::new("a", Answer::Cancel(&progress));

    let error = survey(&data, &platform, &progress).unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Cancelled));
    assert!(progress.items() < 3);
}

#[test]
fn cancellation_comes_before_any_lookup() {
    let (temp, _) = folder();
    let progress = Progress::default();
    progress.cancel();

    let error = survey(&temp.path().join("missing"), &Fake::default(), &progress).unwrap_err();

    assert!(matches!(error.kind, ErrorKind::Cancelled));
}

#[test]
fn a_placeholder_or_link_is_not_looked_up_by_path() {
    let cases = [
        (
            Facts {
                cloud: true,
                ..PLAIN
            },
            Reason::Cloud,
        ),
        (
            Facts {
                link: true,
                ..PLAIN
            },
            Reason::Link,
        ),
    ];
    for (facts, reason) in cases {
        let (_temp, data) = folder();
        let odd = data.join("odd");
        fs::write(&odd, "x").unwrap();
        // A later lookup of the removed file would report a change instead.
        let platform = Fake::new("odd", Answer::Remove(odd, facts));

        assert_eq!(reasons(&refusals(run(&data, &platform))), [reason]);
    }
}

#[test]
fn walks_a_very_deep_folder() {
    let (_temp, data) = folder();
    let mut deepest = data.clone();
    for _ in 0..220 {
        deepest.push("d");
    }
    fs::create_dir_all(&deepest).unwrap();
    fs::write(deepest.join("leaf"), "x").unwrap();
    assert!(deepest.as_os_str().len() > 260);

    let survey = run(&data, &Fake::default()).unwrap();

    assert_eq!((survey.directories(), survey.files()), (221, 1));
}

#[test]
fn rejects_what_is_not_a_named_folder() {
    let (temp, data) = folder();
    let file = temp.path().join("file");
    fs::write(&file, "x").unwrap();
    let root = data.ancestors().last().unwrap();
    let cases = [
        (Path::new("data"), io::ErrorKind::InvalidInput),
        (root, io::ErrorKind::InvalidInput),
        (file.as_path(), io::ErrorKind::NotADirectory),
        (&temp.path().join("missing"), io::ErrorKind::NotFound),
    ];
    for (folder, expected) in cases {
        match run(folder, &Fake::default()).unwrap_err().kind {
            ErrorKind::Io { source, .. } => assert_eq!(source.kind(), expected, "{folder:?}"),
            other => panic!("{folder:?}: {other:?}"),
        }
    }
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_is_refused_and_not_followed() {
    use std::os::unix::fs::symlink;

    let (temp, data) = folder();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept"), "x").unwrap();
    symlink(&outside, data.join("to-folder")).unwrap();
    symlink("nowhere", data.join("dangling")).unwrap();

    let found = refusals(run(&data, &Fake::default()));

    assert_eq!(reasons(&found), [Reason::Link, Reason::Link]);
    let chosen = temp.path().join("chosen");
    symlink(&outside, &chosen).unwrap();
    for path in [chosen.clone(), chosen.join("")] {
        assert_eq!(
            reasons(&refusals(run(&path, &Fake::default()))),
            [Reason::Link]
        );
    }
}

#[cfg(unix)]
#[test]
fn names_that_extract_differently_are_refused() {
    let (temp, data) = folder();
    for name in ["a\\b", "dot.", "what?", "nul.txt"] {
        fs::write(data.join(name), "x").unwrap();
    }
    // A refused name must not be used in any lookup, the platform's included.
    let platform = Fake::new("dot.", Answer::Fail(io::ErrorKind::NotFound));
    let found = refusals(run(&data, &platform));
    assert_eq!(reasons(&found), [Reason::AmbiguousName; 4]);

    let chosen = temp.path().join("trailing ");
    fs::create_dir(&chosen).unwrap();
    let found = refusals(run(&chosen, &Fake::default()));
    assert_eq!(reasons(&found), [Reason::AmbiguousName]);
}

#[cfg(unix)]
#[test]
fn a_socket_is_neither_file_nor_folder() {
    // Socket addresses are short, and the default temporary path may not be.
    let temp = TempDir::new_in("/tmp").unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(data.join("s")).unwrap();
    let found = refusals(run(&data, &Fake::default()));
    assert_eq!(reasons(&found), [Reason::Special]);
}

#[cfg(windows)]
#[test]
fn a_name_that_is_not_unicode_is_refused() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let (_temp, data) = folder();
    let name = OsString::from_wide(&[u16::from(b'a'), 0xD800]);
    fs::write(data.join(name), "x").unwrap();
    let found = refusals(run(&data, &Fake::default()));
    assert_eq!(reasons(&found), [Reason::NotUnicode]);
}
