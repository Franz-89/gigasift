//! The log of an operation.

use std::io::BufRead;
use std::process::{Command, Stdio};

use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
};

use super::super::kept::open_journal;
use super::*;
use crate::act::hooks;
use crate::act::{Step, at, forget};
use crate::junction::turn_into_junction;
use crate::store::hold_private;

/// A ledger that stops writing after so many lines.
struct Failing(u32);

impl Failing {
    fn line(&mut self) -> io::Result<()> {
        self.0 = self.0.checked_sub(1).ok_or(io::ErrorKind::StorageFull)?;
        Ok(())
    }
}

impl Ledger for Failing {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        self.line().map(|()| Ticket(1))
    }

    fn settle(&mut self, _: Ticket, _: &Ending) -> io::Result<()> {
        self.line()
    }
}

#[test]
fn nothing_more_is_touched_once_the_journal_cannot_be_written() {
    for (lines, unrecorded) in [(1, true), (2, false)] {
        let disk = Disk::new(&[("p/dir/a", "aaaa"), ("q/dir/a", "aaaa")]);
        let plan = disk.plan(&[], &["p/dir", "q/dir"]);
        let stand = disk.stand(&[], &[]);
        let source = DupeSource::new(&disk.win, &disk.tree);
        let parts = Parts {
            platform: &stand,
            source: &source,
            archive: &ArchivePlatform,
        };
        let outcome = carry(
            &plan,
            &parts,
            &[],
            || Ok(()),
            &mut Failing(lines),
            &Progress::default(),
        )
        .unwrap()
        .outcome;

        assert!(matches!(outcome.results[0].status, Status::InBin));
        assert!(matches!(outcome.results[1].status, Status::NotReached));
        assert!(
            matches!(outcome.stopped, Some(Stop::Ledger { unrecorded: u, .. }) if u == unrecorded)
        );
        assert_eq!(disk.names("p"), ["dir.zip"]);
        assert_eq!(disk.names("q"), ["dir"]);
        assert!(outcome.written > 0);
        let left: Vec<String> = outcome.rescan.iter().map(|path| names_of(path)).collect();
        assert_eq!(left, ["p/dir.zip"]);
    }
}

/// Whether the log can be had by somebody else.
fn is_free(folder: &Path) -> bool {
    match open_journal(folder, |_| Ok(())) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
        Err(error) => panic!("{error}"),
    }
}

/// From before the first look at the disk until the last change nobody else can begin, so what
/// one operation has found holds for all that it does.
#[test]
fn each_operation_has_the_log_from_its_first_look_to_its_last_change() {
    let files = [
        ("p/dir/x", TEXT),
        ("p/dir/own", "own"),
        ("q/set/x", TEXT),
        ("q/set/own", "another"),
        ("r/x", TEXT),
    ];
    let mut disk = Disk::new(&files);
    let groups = disk.groups();
    let folder = disk.data();
    let looks = Cell::new(0);
    let looked = || assert!(looks.replace(0) > 0 && is_free(&folder));
    fn watch<'a>(stand: &mut Stand<'a>, folder: &'a Path, looks: &'a Cell<u32>) {
        let locked = move || assert!(!is_free(folder));
        stand.moving = RefCell::new(Some(Box::new(locked)));
        stand.deleting = RefCell::new(Some(Box::new(locked)));
        stand.then = RefCell::new(Some(Box::new(locked)));
        stand.opening = RefCell::new(Some(Box::new(move |_| {
            locked();
            looks.set(looks.get() + 1);
        })));
    }

    let mut stand = disk.stand(&["set"], &[]);
    watch(&mut stand, &folder, &looks);
    let first = super::forgood::carry_out(&disk, &groups, &["p/dir", "q/set"], &stand);
    assert!(stand.moving.borrow().is_none());
    looked();
    drop(stand);
    assert_eq!(in_bin(first.outcome()), 1);

    disk.tree.apply(&first.outcome().changes);
    let review = super::forgood::review(&disk, &first);
    let progress = Progress::default();
    let mut given = super::forgood::with(&disk, &progress);
    watch(&mut given.stand, &folder, &looks);
    let done = super::forgood::delete(&disk, review, given).unwrap();
    assert!(matches!(done.results[0].status, Status::Deleted));
    looked();

    let mut stand = disk.stand(&[], &[]);
    watch(&mut stand, &folder, &looks);
    assert_eq!(deleted(&disk.free_on(first, &stand)), 1);
    assert!(stand.then.borrow().is_none());
    looked();
}

/// Run by the test below, in a process of its own: has the log until its input ends.
#[test]
#[ignore = "only for the test that starts it"]
fn another_process_with_the_log() {
    let folder = std::env::var_os("GIGASIFT_TEST_LOG").expect("the folder of the log");
    let _log = open_journal(Path::new(&folder), |_| Ok(())).unwrap();
    println!("HELD");
    io::copy(&mut io::stdin(), &mut io::sink()).unwrap();
}

#[test]
fn nothing_is_done_while_another_process_has_the_log() {
    let files = [("p/a", "one"), ("p/set", "two"), ("p/b", "three")];
    let mut disk = Disk::new(&files);
    let first = super::forgood::set_aside(&mut disk, &[], &["p/a", "p/set"], &["set"]);
    let review = super::forgood::review(&disk, &first);
    let plan = disk.plan(&["p/b"], &[]);
    let progress = Progress::default();
    let given = super::forgood::with(&disk, &progress);
    let mut other = Command::new(std::env::current_exe().unwrap())
        .args(["another_process_with_the_log", "--ignored", "--nocapture"])
        .env("GIGASIFT_TEST_LOG", disk.data())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // Kept until the end: the process fails if nobody takes what it writes.
    let mut output = io::BufReader::new(other.stdout.take().unwrap()).lines();
    let held = output.any(|line| line.unwrap().contains("HELD"));

    let operated = refusal(&disk, &plan, &disk.data());
    let reviewed = super::forgood::delete(&disk, review, given).unwrap_err();
    let freed = disk.free(first);
    drop(other.stdin.take());
    assert!(other.wait().unwrap().success() && held);

    assert_eq!(operated.kind(), io::ErrorKind::WouldBlock, "{operated}");
    assert_eq!(reviewed.kind(), io::ErrorKind::WouldBlock, "{reviewed}");
    for error in [operated, reviewed] {
        assert!(matches!(NotBegun::of(&error), Some(NotBegun::Log(_))));
    }
    let Some(Stop::Ledger { error, .. }) = &freed.stopped else {
        panic!("{:?}", freed.stopped);
    };
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{error}");
    assert_eq!(disk.names("p"), ["b", "set"]);
    assert_eq!(deleted(&disk.free(freed.left)), 1);
}

fn refusal(disk: &Disk, plan: &Plan<'_>, folder: &Path) -> io::Error {
    let stand = disk.stand(&[], &[]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    operate_with(plan, &parts, &[], folder, &Progress::default()).unwrap_err()
}

#[test]
fn nothing_is_done_without_a_journal() {
    let disk = folder();
    let plan = disk.plan(&["p/dir"], &[]);
    fs::create_dir_all(disk.journal()).unwrap();

    refusal(&disk, &plan, &disk.data());

    untouched(&disk, false);
}

#[test]
fn a_journal_inside_what_the_plan_moves_is_refused() {
    let disk = folder();
    for inside in ["p/dir", "P/DIR/sub/new/Gigasift"] {
        let plan = disk.plan(&["p/dir"], &[]);

        let error = refusal(&disk, &plan, &disk.at(inside));

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert_eq!(disk.names("p/dir"), ["a", "sub"]);
        assert_eq!(disk.names("p/dir/sub"), ["b"]);
    }
}

#[test]
fn the_journal_is_kept_within_its_limit() {
    for (before, kept_at_least) in [(9 << 20, 0), (7 << 20, 7 << 20)] {
        let disk = folder();
        fs::create_dir_all(disk.journal().parent().unwrap()).unwrap();
        let earlier = Disk::new(&[("file", "f")]);
        let plan = earlier.plan(&["file"], &[]);
        earlier.operate(&plan, &[]);
        let lines = fs::read(earlier.journal()).unwrap();
        let text = String::from_utf8(lines).unwrap();
        let mut log = text.repeat(before / text.len() + 1);
        log.truncate(log[..before].rfind('\n').unwrap() + 1);
        let start = log.len() as u64;
        fs::write(disk.journal(), log).unwrap();

        let plan = disk.plan(&["p/dir"], &[]);
        disk.operate(&plan, &[]);

        let length = fs::metadata(disk.journal()).unwrap().len();
        assert!(length <= 8 << 20, "{length}");
        assert!(length >= kept_at_least.min(start), "{length}");
    }
}

#[test]
fn the_journal_of_the_user_is_beside_the_saved_scans() {
    let scans = crate::store::Store::for_user().unwrap().dir;

    let journal = journal_path().unwrap();

    let data = scans.parent().unwrap();
    assert_eq!(journal.parent(), Some(data.join("journal").as_path()));
    assert_eq!(journal.file_name().unwrap(), "operations.log");
}

/// Puts something in the place of the file beside the journal that has `suffix`, and says
/// which of the user's files it leads to.
fn in_place_of_the_log(disk: &Disk, suffix: &str, put: fn(&Path, &Path)) -> (PathBuf, PathBuf) {
    let own = disk.temp.path().join("own");
    fs::write(&own, "a file of the user\n").unwrap();
    let mut name = disk.journal().into_os_string();
    name.push(suffix);
    let path = PathBuf::from(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    put(&own, &path);
    (path, own)
}

fn second_name(own: &Path, path: &Path) {
    fs::hard_link(own, path).unwrap();
}

fn folder_there(_: &Path, path: &Path) {
    fs::create_dir(path).unwrap();
}

fn junction_there(own: &Path, path: &Path) {
    fs::create_dir(path).unwrap();
    turn_into_junction(path, own.parent().unwrap());
}

type Put = fn(&Path, &Path);

const NOT_A_LOG: [Put; 3] = [second_name, folder_there, junction_there];

#[test]
fn nothing_is_done_with_a_log_that_is_not_a_file_of_its_own() {
    for suffix in ["", ".lock"] {
        for put in NOT_A_LOG {
            let disk = folder();
            let plan = disk.plan(&["p/dir"], &[]);
            let (path, own) = in_place_of_the_log(&disk, suffix, put);

            let error = refusal(&disk, &plan, &disk.data());

            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(error.to_string().contains(name), "{suffix}: {error}");
            assert!(
                error.to_string().contains("of its own"),
                "{suffix}: {error}"
            );
            assert_eq!(fs::read_to_string(own).unwrap(), "a file of the user\n");
            untouched(&disk, false);
        }
    }
}

#[test]
fn nothing_is_freed_with_a_log_that_is_not_a_file_of_its_own() {
    for suffix in ["", ".lock"] {
        let Moved { disk, done, .. } = zipped();
        let mut name = disk.journal().into_os_string();
        name.push(suffix);
        fs::remove_file(&name).unwrap();
        let (_, own) = in_place_of_the_log(&disk, suffix, second_name);

        let freed = disk.free(done);

        assert_eq!(deleted(&freed), 0, "{:?}", freed.results);
        let told = format!("{:?}{:?}", freed.results, freed.stopped);
        assert!(told.contains("of its own"), "{suffix}: {told}");
        assert_eq!(fs::read_to_string(own).unwrap(), "a file of the user\n");
    }
}

#[test]
fn a_log_that_is_only_in_the_cloud_is_not_fetched_to_write_to_it() {
    let Moved { disk, done, .. } = zipped();
    for name in ["operations.log", "operations.log.lock"] {
        for away in [
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        ] {
            let _listed = hooks::list_as(name, away);
            let error = open_journal(&disk.data(), |_| Ok(()))
                .map(drop)
                .unwrap_err();
            assert!(
                error.to_string().contains("not all on this disk"),
                "{error}"
            );
        }
    }
    let _listed = hooks::list_as("operations.log", FILE_ATTRIBUTE_RECALL_ON_OPEN);
    let freed = disk.free(done);
    assert!(matches!(freed.stopped, Some(Stop::Ledger { .. })));
    assert_eq!(freed.left.outcome().bin.items().len(), 1);
}

#[test]
fn the_log_is_that_of_the_folder_that_was_held() {
    let disk = folder();
    let temp = disk.temp.path();
    let own = temp.join("own");
    fs::write(&own, "a file of the user\n").unwrap();
    for real in ["real1", "real2/data/Gigasift"] {
        fs::create_dir_all(temp.join(real)).unwrap();
    }
    let elsewhere = temp.join("real2/data/Gigasift");
    fs::hard_link(&own, elsewhere.join("operations.log")).unwrap();
    // As a profile moved to another disk is.
    let profile = temp.join("profile");
    fs::create_dir(&profile).unwrap();
    turn_into_junction(&profile, &temp.join("real1"));
    let (link, other) = (profile.clone(), temp.join("real2"));
    at(Step::LogFolderHeld, move || {
        fs::remove_dir(&link).unwrap();
        fs::create_dir(&link).unwrap();
        turn_into_junction(&link, &other);
    });
    let plan = disk.plan(&["p/dir"], &[]);
    let stand = disk.stand(&[], &[]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };

    let folder = profile.join("data/Gigasift");
    let done = operate_with(&plan, &parts, &[], &folder, &Progress::default()).unwrap();

    assert!(!forget(Step::LogFolderHeld));
    assert_eq!(in_bin(&done.outcome), 1, "{:?}", done.outcome.results);
    assert_eq!(fs::read_to_string(&own).unwrap(), "a file of the user\n");
    let written = temp.join("real1/data/Gigasift/operations.log");
    assert!(!fs::read(written).unwrap().is_empty());
}

#[test]
fn the_log_can_be_under_a_local_that_is_a_junction() {
    let disk = folder();
    let temp = disk.temp.path();
    // As a profile whose data were moved to another disk has it.
    let (real, local) = (temp.join("real"), temp.join("Local"));
    fs::create_dir(&real).unwrap();
    fs::create_dir(&local).unwrap();
    turn_into_junction(&local, &real);
    let plan = disk.plan(&["p/dir"], &[]);
    let stand = disk.stand(&[], &[]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };

    let log = log_folder_in(&local.join("Gigasift"));
    let done = operate_with(&plan, &parts, &[], &log, &Progress::default()).unwrap();

    assert_eq!(in_bin(&done.outcome), 1, "{:?}", done.outcome.results);
    assert!(real.join(r"Gigasift\journal\operations.log").is_file());
}

/// The two folders of the program's own: the data, and that of the log in them.
fn own_folders(data: &Path) -> [PathBuf; 2] {
    [data.to_owned(), log_folder_in(data)]
}

#[test]
fn a_folder_of_the_log_that_leads_into_what_is_moved_is_refused_as_a_link() {
    for at in 0..2 {
        let disk = folder();
        let data = disk.temp.path().join("Gigasift");
        let link = &own_folders(&data)[at];
        fs::create_dir_all(link).unwrap();
        turn_into_junction(link, &disk.at("p").join("dir"));
        let plan = disk.plan(&["p/dir"], &[]);

        let error = refusal(&disk, &plan, &log_folder_in(&data));

        assert!(error.to_string().ends_with("is a link"), "{error}");
        untouched(&disk, false);
    }
}

#[test]
fn a_folder_of_the_log_that_is_a_link_or_a_file_takes_and_frees_nothing() {
    for at in 0..2 {
        for file in [false, true] {
            let disk = folder();
            let data = disk.temp.path().join("Gigasift");
            let wrong = &own_folders(&data)[at];
            let elsewhere = disk.temp.path().join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            fs::create_dir_all(wrong.parent().unwrap()).unwrap();
            if file {
                fs::write(wrong, "a file").unwrap();
            } else {
                fs::create_dir(wrong).unwrap();
                turn_into_junction(wrong, &elsewhere);
            }
            let plan = disk.plan(&["p/dir"], &[]);
            let log = log_folder_in(&data);

            refusal(&disk, &plan, &log);
            untouched(&disk, false);

            let operated = disk.operated(&plan, &[]);
            let stand = disk.stand(&[], &[]);
            let consent = Irrevocable::confirmed_by_user();
            let released = free_with(operated, consent, &stand, Ok(log), &Progress::default());
            assert!(
                matches!(released.stopped, Some(Stop::Ledger { .. })),
                "{:?}",
                released.stopped
            );
            assert!(matches!(released.results[0].status, Status::NotReached));
            assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        }
    }
}

#[test]
fn the_log_is_reached_by_the_name_of_its_volume_not_by_the_letter() {
    let disk = folder();
    let data = disk.temp.path().join("Gigasift");
    fs::create_dir(&data).unwrap();

    let (_held, journal) = open_journal(&log_folder_in(&data), |_| Ok(())).unwrap();

    let (_folder, by_volume) = hold_private(&log_folder_in(&data)).unwrap();
    let text = by_volume.to_str().unwrap();
    assert!(text.starts_with(r"\\?\Volume{"), "{text}");
    // The journal tells the one path it goes by for all it does from now on.
    let kept = format!("path: {:?}", by_volume.join(LOG_NAME));
    let told = format!("{journal:?}");
    assert!(told.contains(&kept), "{told}");
}

#[test]
fn an_uninstall_is_logged_without_holding_the_log_meanwhile() {
    let folder = tempfile::tempdir().unwrap();
    let log = log_folder_in(&folder.path().join("Gigasift"));
    let first = log_uninstall_in(&log, "Paper/Kite", 5).unwrap();
    // Something else can be done while the uninstaller is open.
    let second = log_uninstall_in(&log, "Lantern", 0).unwrap();
    log_uninstalled_in(&log, first, &Ending::Deleted).unwrap();

    let history = read_journal(&log.join(LOG_NAME)).unwrap();
    assert_ne!(second.0, 0);
    assert_eq!(history.damaged, 0);
    let [kite, lantern] = &history.operations[..] else {
        panic!("{history:?}");
    };
    assert_eq!(kite.path, [b"Paper/Kite".to_vec()]);
    assert_eq!((kite.action, kite.size), (Action::Uninstall, 5));
    assert!(matches!(kite.ending, Some(Ending::Deleted)));
    assert!(lantern.ending.is_none());
}
