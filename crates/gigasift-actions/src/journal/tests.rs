use std::cell::Cell;
use std::fs;

use tempfile::TempDir;

use super::*;
use crate::guard::Guard;
use crate::plan::Plan;
use crate::run::tests::{BIN, no_check, requests, small};
use crate::run::{Outcome, Status, Stop, run};
use crate::testing::Dice;
use gigasift_core::scan::Progress;

fn folder() -> (TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let log = folder.path().join("log");
    (folder, log)
}

fn open(log: &Path) -> Journal {
    Journal::open(log, u64::MAX).unwrap()
}

fn intend_as(journal: &mut Journal, name: &[u8], action: Action) -> io::Result<Ticket> {
    journal.intend(&Intent {
        path: &[b"root", name],
        action,
        size: 7,
    })
}

fn intend(journal: &mut Journal, name: &str) -> Ticket {
    intend_as(journal, name.as_bytes(), Action::Recycle).unwrap()
}

/// A whole entry.
fn entry(journal: &mut Journal, name: &str) {
    let ticket = intend(journal, name);
    journal.settle(ticket, &Ending::InBin).unwrap();
}

/// The last name of each entry, with `?` where the ending is not known.
fn names(history: &History) -> Vec<String> {
    let name = |logged: &Logged| {
        let name = String::from_utf8_lossy(logged.path.last().unwrap()).into_owned();
        match logged.ending {
            Some(_) => name,
            None => name + "?",
        }
    };
    history.operations.iter().map(name).collect()
}

fn check(log: &Path, expected: &[&str], damaged: u64) {
    let history = read_journal(log).unwrap();
    assert_eq!(names(&history), expected);
    assert_eq!(history.damaged, damaged);
}

fn from_bytes(bytes: &[u8]) -> History {
    history(bytes).unwrap()
}

/// Makes every further write of the journal fail, as a disk that went away.
fn break_writing(journal: &mut Journal) {
    journal.file = Some(File::open(&journal.path).unwrap());
}

#[test]
fn a_log_that_does_not_exist_holds_nothing() {
    let (folder, log) = folder();
    check(&log, &[], 0);
    check(&folder.path().join("no/log"), &[], 0);
}

#[test]
fn entries_come_back_in_order_with_their_times_action_and_size() {
    let (_folder, log) = folder();
    let before = seconds(SystemTime::now());
    let mut journal = open(&log);
    entry(&mut journal, "a");
    intend_as(&mut journal, b"b", Action::Zip { archive: 9 }).unwrap();
    drop(journal);

    let history = read_journal(&log).unwrap();
    assert_eq!(names(&history), ["a", "b?"]);
    let [a, b] = &history.operations[..] else {
        panic!("two entries");
    };
    assert!(a.started >= before && a.ended.unwrap() >= a.started);
    assert_eq!((a.action, a.size, b.ended), (Action::Recycle, 7, None));
    assert_eq!(b.action, Action::Zip { archive: 9 });
    assert_eq!(a.path, [b"root".to_vec(), b"a".to_vec()]);
}

#[test]
fn every_action_and_ending_comes_back() {
    let (_folder, log) = folder();
    let actions = [
        Action::Recycle,
        Action::Zip { archive: u64::MAX },
        Action::DeleteForGood,
        Action::DeleteFromBin,
        Action::Uninstall,
        Action::Compress,
        Action::Decompress,
    ];
    let text = "tab\there\nand % / :".to_owned();
    let failures = [
        Failure::Missing,
        Failure::InUse,
        Failure::Denied,
        Failure::Other(text.clone()),
    ];
    let why = [
        NoBin::Disabled,
        NoBin::TooLarge,
        NoBin::Full,
        NoBin::PathTooLong,
        NoBin::Unsupported,
        NoBin::CloudOnly,
        NoBin::Unknown,
    ];
    let mut endings = vec![
        Ending::InBin,
        Ending::Deleted,
        Ending::Partial { left: 3 },
        Ending::Resized {
            before: u64::MAX,
            after: 0,
        },
        Ending::Skipped(Skip::Missing),
        Ending::Skipped(Skip::Replaced),
        Ending::Skipped(Skip::Changed),
        Ending::Skipped(Skip::Unexpected),
        Ending::Skipped(Skip::ContentChanged),
        Ending::Skipped(Skip::Ambiguous),
        Ending::Skipped(Skip::NotCleared),
        Ending::Skipped(Skip::Refused(Arc::from(
            Box::<dyn Error + Send + Sync>::from(text),
        ))),
        Ending::Skipped(Skip::Cancelled),
        Ending::Skipped(Skip::NoReceipt),
    ];
    endings.extend(why.map(Ending::SetAside));
    endings.extend(why.map(|why| Ending::Skipped(Skip::NoBin(why))));
    endings.extend(failures.clone().map(Ending::Failed));
    endings.extend(failures.map(|why| Ending::Skipped(Skip::Unreadable(why))));

    let mut journal = open(&log);
    for (index, ending) in endings.iter().enumerate() {
        let ticket = intend_as(&mut journal, b"a", actions[index % actions.len()]).unwrap();
        journal.settle(ticket, ending).unwrap();
    }

    let history = read_journal(&log).unwrap();
    assert_eq!(history.damaged, 0);
    assert_eq!(history.operations.len(), endings.len());
    for (index, (logged, ending)) in history.operations.iter().zip(&endings).enumerate() {
        assert_eq!(logged.action, actions[index % actions.len()]);
        let read = logged.ending.as_ref().unwrap();
        assert_eq!(format!("{read:?}"), format!("{ending:?}"));
    }
}

#[test]
fn any_bytes_in_a_path_come_back_exactly_and_readable_names_stay_readable() {
    let (_folder, log) = folder();
    let every: Vec<u8> = (0..=255).collect();
    let path: &[&[u8]] = &[
        b"/a/root\\",
        &every,
        b"",
        b"tab\tline\r\nend 100% %41",
        b"\xed\xa0\x80 half of a pair",
        "break\u{2028}and\u{2029}next\u{85}".as_bytes(),
        "caff\u{e8} \u{1F600}.txt".as_bytes(),
        b"a/b",
        b"",
    ];
    let mut journal = open(&log);
    journal
        .intend(&Intent {
            path,
            action: Action::Recycle,
            size: 0,
        })
        .unwrap();

    let history = read_journal(&log).unwrap();
    assert_eq!(history.operations[0].path, path);
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("/caff\u{e8} \u{1F600}.txt/"), "{text}");
    assert_eq!(text.matches('\n').count(), 1);
    assert_eq!(text.matches('\t').count(), 7);
    assert!(!text.contains(['\r', '\u{2028}', '\u{2029}', '\u{85}', '\0']));
}

/// Three entries, as written.
fn three() -> Vec<u8> {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    entry(&mut journal, "a");
    entry(&mut journal, "b");
    let ticket = intend(&mut journal, "c");
    let failure = Failure::Other("x".to_owned());
    journal.settle(ticket, &Ending::Failed(failure)).unwrap();
    fs::read(&log).unwrap()
}

#[test]
fn a_log_cut_at_any_byte_keeps_all_the_whole_lines() {
    let bytes = three();
    let ends: Vec<usize> = (0..bytes.len()).filter(|&at| bytes[at] == b'\n').collect();
    for cut in 0..=bytes.len() {
        let history = from_bytes(&bytes[..cut]);
        // A line with all but its end is whole.
        let whole = ends.iter().filter(|&&end| end <= cut).count();
        let broken = cut > 0 && !ends.contains(&cut) && !ends.contains(&(cut - 1));
        assert_eq!(history.operations.len(), whole.div_ceil(2), "cut at {cut}");
        assert_eq!(history.damaged, u64::from(broken), "cut at {cut}");
        let ended = history.operations.iter().filter(|op| op.ending.is_some());
        assert_eq!(ended.count(), whole / 2, "cut at {cut}");
    }
}

#[test]
fn any_one_altered_byte_is_counted_and_hides_no_other_entry() {
    let bytes = three();
    let whole = from_bytes(&bytes);
    assert_eq!((whole.operations.len(), whole.damaged), (3, 0));
    for at in 0..bytes.len() {
        let line = bytes[..at].iter().filter(|&&b| b == b'\n').count();
        // Without its end a line runs into the next.
        let last = line + usize::from(bytes[at] == b'\n');
        // One in place of the last end leaves the line whole.
        let harmless = |value| value == b'\r' && at == bytes.len() - 1;
        let others = (0..=255).filter(|&value| value != bytes[at] && !harmless(value));
        for value in others {
            let mut altered = bytes.clone();
            altered[at] = value;
            let history = from_bytes(&altered);
            assert!(history.damaged >= 1, "byte {at} as {value}");
            for (index, logged) in whole.operations.iter().enumerate() {
                if (line / 2..=last / 2).contains(&index) {
                    continue;
                }
                let expected = format!("{logged:?}");
                let found = history.operations.iter();
                let found = found.filter(|other| format!("{other:?}") == expected);
                assert_eq!(found.count(), 1, "byte {at} as {value}");
            }
        }
    }
}

#[test]
fn random_bytes_are_only_damage() {
    let mut dice = Dice(11);
    for _ in 0..2000 {
        let bytes: Vec<u8> = (0..dice.below(300))
            .map(|_| match dice.below(8) {
                0 => b'\n',
                1 => b'\t',
                2 => b'1',
                _ => dice.below(256) as u8,
            })
            .collect();
        let history = from_bytes(&bytes);
        assert!(history.operations.is_empty());
        let lines = bytes.split(|&b| b == b'\n');
        let lines = lines.filter(|l| !l.is_empty() && *l != b"\r");
        assert_eq!(history.damaged, lines.count() as u64);
    }
}

#[test]
fn lines_with_a_good_checksum_that_make_no_sense_are_damaged() {
    let good = "1\tI\t1\t0\trecycle\t7\troot/a";
    let bad = [
        // A later version, an ending with no intent, a number used twice.
        "2\tI\t2\t0\trecycle\t7\troot/a",
        "1\tE\t2\t0\tbin\t",
        "1\tI\t1\t0\tdelete\t7\troot/b",
        // Missing and extra fields, unknown words, broken escapes and numbers.
        "1\tI\t3\t0\trecycle\t7",
        "1\tI\t3\t0\trecycle\t7\troot/a\tmore",
        "1\tI\t3\t0\tshred\t7\troot/a",
        "1\tI\t3\t0\trecycle\t-7\troot/a",
        "1\tI\t3\t0\trecycle\t7\troot/%4",
        "1\tI\t3\t0\trecycle\t7\troot/%GG",
        "1\tI\t18446744073709551615\t0\trecycle\t7\troot/a",
        "1\tE\t1\t0\tvanished\t",
        "1\tE\t1\t0\tbin:2\t",
        "1\tE\t1\t0\tskipped:refused\t%FF",
        "1\tX\t1\t0\tbin\t",
    ];
    let mut bytes = seal(good);
    for body in bad {
        bytes.extend(seal(body));
    }
    bytes.extend(b"\xff\xfe\n");
    bytes.extend(seal("1\tE\t1\t-5\tbin\t"));
    bytes.extend(seal("1\tE\t1\t0\tdeleted\t"));

    let history = from_bytes(&bytes);
    assert_eq!(history.damaged, bad.len() as u64 + 2);
    assert_eq!(names(&history), ["a"]);
    assert_eq!(history.operations[0].ended, Some(-5));
    assert!(matches!(history.operations[0].ending, Some(Ending::InBin)));
}

#[test]
fn a_line_too_long_is_damaged_and_the_next_is_read() {
    let mut bytes = vec![b'a'; MAX_LINE * 2];
    bytes.push(b'\n');
    bytes.extend(seal("1\tI\t1\t0\trecycle\t7\troot/a"));
    let history = from_bytes(&bytes);
    assert_eq!((history.damaged, names(&history)), (1, vec!["a?".into()]));
}

#[test]
fn a_path_too_long_to_be_read_back_is_refused() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    let long = vec![b'a'; MAX_LINE];
    let error = intend_as(&mut journal, &long, Action::Recycle).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    entry(&mut journal, "b");
    check(&log, &["b"], 0);
}

#[test]
fn an_interrupted_entry_stays_among_the_others_and_numbers_go_on() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    entry(&mut journal, "a");
    intend(&mut journal, "b");
    drop(journal);
    let mut journal = open(&log);
    let ticket = intend(&mut journal, "c");
    assert_eq!(ticket, Ticket(3));
    journal.settle(ticket, &Ending::InBin).unwrap();
    check(&log, &["a", "b?", "c"], 0);
}

#[test]
fn writing_after_a_cut_line_starts_a_new_one() {
    let (_folder, log) = folder();
    entry(&mut open(&log), "a");
    let mut bytes = fs::read(&log).unwrap();
    bytes.extend(b"1\tI\t2\t0\trecy");
    fs::write(&log, &bytes).unwrap();

    entry(&mut open(&log), "b");

    check(&log, &["a", "b"], 1);
}

/// Takes a few bytes and then fails.
struct Full(Vec<u8>, usize);

impl Write for Full {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let taken = bytes.len().min(self.1);
        if taken == 0 {
            return Err(io::Error::other("full"));
        }
        self.0.extend(&bytes[..taken]);
        self.1 -= taken;
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn after_a_write_that_fails_part_way_the_next_line_starts_anew() {
    let mut out = Full(Vec::new(), 3);
    let mut torn = false;
    assert!(put(&mut out, &mut torn, b"first\n").is_err());
    out.1 = 100;
    put(&mut out, &mut torn, b"second\n").unwrap();
    put(&mut out, &mut torn, b"third\n").unwrap();
    assert_eq!(out.0, b"fir\nsecond\nthird\n");
}

#[test]
fn a_failed_write_is_returned_and_leaves_the_entry_interrupted() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    let ticket = intend(&mut journal, "a");
    break_writing(&mut journal);
    assert!(journal.settle(ticket, &Ending::InBin).is_err());
    assert!(intend_as(&mut journal, b"b", Action::Recycle).is_err());
    check(&log, &["a?"], 0);
}

#[test]
fn deletions_and_zips_reach_the_disk_at_once_and_the_rest_every_250_ms() {
    let start = Instant::now();
    let soon = start + Duration::from_millis(249);
    assert!(due(None, start, false));
    assert!(!due(Some(start), soon, false));
    assert!(due(Some(start), soon, true));
    assert!(due(Some(start), start + PAUSE, false));

    let (_folder, log) = folder();
    let mut journal = open(&log);
    entry(&mut journal, "a");
    let zip = Action::Zip { archive: 1 };
    for action in [Action::DeleteForGood, Action::DeleteFromBin, zip] {
        intend_as(&mut journal, b"b", action).unwrap();
        assert!(!journal.unsynced);
    }
}

#[test]
fn a_clock_before_1970_gives_a_negative_time() {
    let time = UNIX_EPOCH - Duration::from_secs(10);
    assert_eq!(seconds(time), -10);
}

#[test]
fn only_one_journal_at_a_time_writes_to_a_log() {
    let (_folder, log) = folder();
    let mut first = open(&log);
    let error = Journal::open(&log, 100).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    entry(&mut first, "a");
    check(&log, &["a"], 0);
    drop(first);
    entry(&mut open(&log), "b");
    check(&log, &["a", "b"], 0);
}

#[test]
fn a_log_that_cannot_be_written_does_not_open() {
    let (folder, log) = folder();
    assert!(Journal::open(&folder.path().join("no/log"), 100).is_err());
    assert!(Journal::open(Path::new(".."), 100).is_err());

    fs::create_dir(&log).unwrap();
    assert!(Journal::open(&log, 100).is_err());
    assert!(Journal::open_exact(&log, 100).is_err());
    assert!(read_journal(&log).is_err());
    assert!(!log.with_file_name("log.lock").exists());

    let log = folder.path().join("fixed");
    fs::write(&log, b"").unwrap();
    let mut permissions = fs::metadata(&log).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&log, permissions.clone()).unwrap();
    assert!(Journal::open(&log, 100).is_err());
    // Or some systems would not remove the folder.
    #[expect(clippy::permissions_set_readonly_false, reason = "a file of the test")]
    permissions.set_readonly(false);
    fs::set_permissions(&log, permissions).unwrap();
}

#[cfg(unix)]
#[test]
fn a_log_does_not_open_in_a_folder_that_takes_no_file() {
    use std::os::unix::fs::PermissionsExt;

    let (folder, log) = folder();
    let set = |mode| fs::set_permissions(folder.path(), fs::Permissions::from_mode(mode)).unwrap();
    set(0o500);
    // As for root: nothing to check then.
    if File::create(folder.path().join("probe")).is_ok() {
        set(0o700);
        return;
    }
    let opened = Journal::open(&log, 100);
    set(0o700);
    assert!(opened.is_err());
}

/// Entries named with their number, two digits so that all are as long.
fn numbered(journal: &mut Journal, range: std::ops::Range<u32>) {
    for number in range {
        entry(journal, &format!("{number:02}"));
    }
}

/// The bytes of one entry of [`numbered`].
fn entry_bytes() -> u64 {
    let (_folder, log) = folder();
    numbered(&mut open(&log), 10..11);
    fs::metadata(&log).unwrap().len()
}

#[test]
fn past_the_limit_the_newest_whole_entries_stay_up_to_half_of_it() {
    let (_folder, log) = folder();
    let size = entry_bytes();
    let limit = size * 8 + 10;
    let mut journal = Journal::open(&log, limit).unwrap();
    // The times and numbers are as long for all of them.
    numbered(&mut journal, 10..18);
    assert_eq!(read_journal(&log).unwrap().operations.len(), 8);

    let ticket = intend(&mut journal, "18");

    // Half of the limit holds four others.
    check(&log, &["14", "15", "16", "17", "18?"], 0);
    journal.settle(ticket, &Ending::InBin).unwrap();
    numbered(&mut journal, 19..99);
    let history = read_journal(&log).unwrap();
    assert_eq!(history.damaged, 0);
    assert!(history.operations.iter().all(|op| op.ending.is_some()));
    assert_eq!(names(&history).last().unwrap(), "98");
    assert!(fs::metadata(&log).unwrap().len() <= limit);
}

#[test]
fn the_entry_in_progress_stays_whatever_its_size() {
    let (_folder, log) = folder();
    let mut journal = Journal::open(&log, 100).unwrap();
    entry(&mut journal, "a");
    let long = "b".repeat(1000);
    let ticket = intend(&mut journal, &long);
    check(&log, &[&format!("{long}?")], 0);
    journal.settle(ticket, &Ending::InBin).unwrap();
    check(&log, &[&long], 0);
    entry(&mut journal, "c");
    check(&log, &["c"], 0);
}

#[test]
fn a_shortening_during_an_operation_keeps_the_intent_with_its_ending() {
    let (_folder, log) = folder();
    let size = entry_bytes();
    let mut journal = Journal::open(&log, size * 5).unwrap();
    numbered(&mut journal, 10..13);
    // The intent fits under the limit, the ending does not.
    let ticket = intend(&mut journal, &"a".repeat(size as usize / 2));
    assert_eq!(read_journal(&log).unwrap().operations.len(), 4);
    let failure = Failure::Other("x".repeat(size as usize));
    journal.settle(ticket, &Ending::Failed(failure)).unwrap();
    let history = read_journal(&log).unwrap();
    assert_eq!(history.damaged, 0);
    assert!(history.operations.len() < 4);
    let last = history.operations.last().unwrap();
    assert!(matches!(last.ending, Some(Ending::Failed(_))));
}

#[test]
fn damaged_lines_go_with_a_shortening() {
    let (_folder, log) = folder();
    fs::write(&log, b"rubbish\nmore of it\n").unwrap();
    let mut journal = Journal::open(&log, 200).unwrap();
    numbered(&mut journal, 10..20);
    assert_eq!(read_journal(&log).unwrap().damaged, 0);
}

#[test]
fn a_log_far_over_the_limit_is_cut_from_its_end() {
    let (_folder, log) = folder();
    numbered(&mut open(&log), 10..90);
    let size = entry_bytes();
    let mut journal = Journal::open(&log, size * 4 + 10).unwrap();
    intend(&mut journal, "90");
    check(&log, &["88", "89", "90?"], 0);
}

#[test]
fn what_an_interrupted_shortening_left_behind_is_overwritten() {
    let (folder, log) = folder();
    let size = entry_bytes();
    let mut journal = Journal::open(&log, size * 4).unwrap();
    fs::write(folder.path().join("log.new"), "leftover".repeat(100)).unwrap();
    numbered(&mut journal, 10..15);
    let history = read_journal(&log).unwrap();
    assert_eq!(history.damaged, 0);
    assert_eq!(names(&history).last().unwrap(), "14");
    assert!(!folder.path().join("log.new").exists());
}

#[test]
fn a_shortening_writes_into_no_file_that_it_finds() {
    const DOCUMENT: &[u8] = b"the only copy of something\nof two lines\n";
    let (folder, log) = folder();
    let document = folder.path().join("document");
    fs::write(&document, DOCUMENT).unwrap();
    fs::hard_link(&document, folder.path().join("log.new")).unwrap();
    let mut journal = Journal::open(&log, entry_bytes() * 4).unwrap();

    numbered(&mut journal, 10..15);

    assert_eq!(fs::read(&document).unwrap(), DOCUMENT);
    assert!(!folder.path().join("log.new").exists());
    assert_eq!(names(&read_journal(&log).unwrap()).last().unwrap(), "14");
}

#[test]
fn a_log_that_cannot_be_shortened_still_takes_lines_and_is_tried_again_later() {
    let (folder, log) = folder();
    let new = folder.path().join("log.new");
    fs::create_dir(&new).unwrap();
    let mut journal = Journal::open(&log, 1000).unwrap();
    numbered(&mut journal, 10..30);
    check_count(&log, 20);
    assert!(journal.shorten_at >= RETRY);
    fs::remove_dir(&new).unwrap();
    numbered(&mut journal, 30..40);
    // Not at every line.
    check_count(&log, 30);
    numbered(&mut journal, 40..99);
    numbered(&mut journal, 10..50);
    assert!(read_journal(&log).unwrap().operations.len() < 20);
}

fn check_count(log: &Path, expected: usize) {
    let history = read_journal(log).unwrap();
    assert_eq!((history.operations.len(), history.damaged), (expected, 0));
}

fn operate(ledger: &mut dyn Ledger) -> (Outcome<u64>, usize) {
    let sim = small();
    let tree = sim.scan();
    let guard = Guard::new(&tree, &[]).unwrap();
    let chosen = [("work/old", BIN), ("work/note", BIN), ("keep", BIN)];
    let plan = Plan::new(&guard, &requests(&tree, &chosen));
    let outcome = run(&plan, &sim, &mut no_check, ledger, &Progress::default());
    let moved = sim.disk.borrow().bin.len();
    (outcome, moved)
}

#[test]
fn a_whole_operation_is_written_down() {
    let (_folder, log) = folder();
    let (outcome, moved) = operate(&mut open(&log));
    assert!(outcome.stopped.is_none());
    assert_eq!(moved, 3);
    check(&log, &["old", "note", "keep"], 0);
}

#[test]
fn a_journal_that_cannot_be_written_lets_nothing_be_touched() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    break_writing(&mut journal);
    let (outcome, moved) = operate(&mut journal);
    assert!(matches!(outcome.stopped, Some(Stop::Ledger { .. })));
    assert_eq!(moved, 0);
    check(&log, &[], 0);
}

/// Loses the journal, or its disk, at the ending of the second item.
struct Stopping {
    journal: Option<Journal>,
    drop: bool,
    endings: u32,
}

impl Ledger for Stopping {
    fn intend(&mut self, intent: &Intent<'_>) -> io::Result<Ticket> {
        self.journal.as_mut().unwrap().intend(intent)
    }

    fn settle(&mut self, ticket: Ticket, ending: &Ending) -> io::Result<()> {
        self.endings += 1;
        if self.endings == 2 {
            if self.drop {
                self.journal = None;
                return Err(io::Error::other("gone"));
            }
            break_writing(self.journal.as_mut().unwrap());
        }
        self.journal.as_mut().unwrap().settle(ticket, ending)
    }
}

#[test]
fn an_operation_stopped_half_way_shows_what_was_in_progress() {
    for drop in [false, true] {
        let (_folder, log) = folder();
        let mut ledger = Stopping {
            journal: Some(open(&log)),
            drop,
            endings: 0,
        };
        let (outcome, moved) = operate(&mut ledger);
        std::mem::drop(ledger);

        assert!(matches!(
            outcome.stopped,
            Some(Stop::Ledger {
                unrecorded: true,
                ..
            })
        ));
        assert_eq!(moved, 2);
        assert!(matches!(outcome.results[2].status, Status::NotReached));
        check(&log, &["old", "note?"], 0);
        entry(&mut open(&log), "later");
        check(&log, &["old", "note?", "later"], 0);
    }
}

#[test]
fn a_hundred_thousand_entries_are_written_shortened_and_read_in_seconds() {
    for limit in [u64::MAX, 1 << 20] {
        let (_folder, log) = folder();
        let mut journal = Journal::open(&log, limit).unwrap();
        for _ in 0..100_000 {
            entry(&mut journal, "a");
        }
        drop(journal);
        let history = read_journal(&log).unwrap();
        assert_eq!(history.damaged, 0);
        if limit == u64::MAX {
            assert_eq!(history.operations.len(), 100_000);
        } else {
            // Room for a shortening refused and tried again.
            assert!(fs::metadata(&log).unwrap().len() <= 2 * limit);
        }
        entry(&mut open(&log), "b");
    }
}

#[test]
fn a_log_taken_away_while_open_is_made_again_at_its_path() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    let ticket = intend(&mut journal, "a");
    fs::remove_file(&log).unwrap();

    journal.settle(ticket, &Ending::InBin).unwrap();
    check(&log, &[], 1);

    fs::remove_file(&log).unwrap();
    entry(&mut journal, "b");
    check(&log, &["b"], 0);

    // Another file of the same content in its place, the length unchanged, is
    // not noticed: one a little longer is.
    let mut longer = fs::read(&log).unwrap();
    longer.extend(b"\n");
    fs::remove_file(&log).unwrap();
    fs::write(&log, longer).unwrap();
    entry(&mut journal, "c");
    check(&log, &["b", "c"], 0);
}

/// Another log, with one entry of this number and a cut line.
fn another(number: u64) -> Vec<u8> {
    let mut log = seal(&format!("1\tI\t{number}\t0\trecycle\t7\troot/x"));
    log.extend(b"cut");
    log
}

#[test]
fn a_log_replaced_while_open_takes_the_next_entries() {
    // The number the journal would use next, and a higher one.
    for number in [2, 50] {
        let (_folder, log) = folder();
        let mut journal = open(&log);
        journal.force_folder = count_folder;
        entry(&mut journal, "a");
        let forced = FOLDER_FORCED.get();
        fs::write(&log, another(number)).unwrap();

        entry(&mut journal, "b");

        check(&log, &["x?", "b"], 1);
        // At once, as nothing of this file was.
        assert_eq!(FOLDER_FORCED.get(), forced + 1);
    }
}

#[cfg(unix)]
#[test]
fn a_replaced_log_that_cannot_be_read_at_first_is_looked_at_again() {
    use std::os::unix::fs::PermissionsExt;

    let (_folder, log) = folder();
    let mut journal = open(&log);
    entry(&mut journal, "a");
    fs::write(&log, another(2)).unwrap();
    let set = |mode| fs::set_permissions(&log, fs::Permissions::from_mode(mode)).unwrap();
    set(0o200);
    // As for root: nothing to check then.
    if File::open(&log).is_ok() {
        return;
    }
    assert!(intend_as(&mut journal, b"b", Action::DeleteForGood).is_err());
    set(0o600);

    entry(&mut journal, "c");

    check(&log, &["x?", "c"], 1);
}

#[test]
fn numbers_that_run_out_are_an_error() {
    let (_folder, log) = folder();
    let last = MAX_NUMBER - 1;
    fs::write(&log, seal(&format!("1\tI\t{last}\t0\trecycle\t7\troot/a"))).unwrap();
    assert!(Journal::open(&log, u64::MAX).is_err());

    fs::remove_file(&log).unwrap();
    let mut journal = open(&log);
    journal.next = last;
    entry(&mut journal, "a");
    assert!(intend_as(&mut journal, b"b", Action::Recycle).is_err());
    check(&log, &["a"], 0);
}

#[test]
fn line_ends_converted_by_an_editor_ruin_nothing() {
    let (_folder, log) = folder();
    entry(&mut open(&log), "a");
    let text = fs::read_to_string(&log).unwrap().replace('\n', "\r\n\r\n");
    fs::write(&log, text).unwrap();
    check(&log, &["a"], 0);
}

#[test]
fn invisible_and_direction_changing_characters_are_written_as_codes() {
    let (_folder, log) = folder();
    let marks = ('\u{200B}'..='\u{200F}')
        .chain('\u{202A}'..='\u{202E}')
        .chain('\u{2060}'..='\u{2069}')
        .chain(['\u{FEFF}']);
    let name: String = marks.clone().collect();
    let mut journal = open(&log);
    intend(&mut journal, &name);
    let text = fs::read_to_string(&log).unwrap();
    for mark in marks {
        assert!(!text.contains(mark), "{mark:?}");
    }
    let history = read_journal(&log).unwrap();
    assert_eq!(history.operations[0].path[1], name.as_bytes());
}

#[test]
fn an_empty_path_is_refused() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    let intent = Intent {
        path: &[],
        action: Action::Recycle,
        size: 0,
    };
    let error = journal.intend(&intent).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    check(&log, &[], 0);
}

#[cfg(unix)]
#[test]
fn a_log_reached_through_a_link_is_the_one_it_leads_to() {
    let (folder, log) = folder();
    let link = folder.path().join("link");
    std::os::unix::fs::symlink(&log, &link).unwrap();
    let size = entry_bytes();
    let mut journal = Journal::open(&link, size * 4).unwrap();
    let error = Journal::open(&log, 100).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);

    numbered(&mut journal, 10..20);

    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(names(&read_journal(&log).unwrap()).last().unwrap(), "19");
}

#[cfg(unix)]
#[test]
fn a_shortened_log_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let (_folder, log) = folder();
    let size = entry_bytes();
    let mut journal = Journal::open(&log, size * 4).unwrap();
    fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).unwrap();
    numbered(&mut journal, 10..20);
    let mode = fs::metadata(&log).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

thread_local! {
    static FOLDER_FORCED: Cell<u32> = const { Cell::new(0) };
}

fn count_folder(_: &Path) -> io::Result<()> {
    FOLDER_FORCED.set(FOLDER_FORCED.get() + 1);
    Ok(())
}

fn fail_to_force(_: &File) -> io::Result<()> {
    Err(io::Error::other("not on the disk"))
}

#[test]
fn an_intent_that_cannot_be_forced_to_the_disk_fails() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    journal.force_file = fail_to_force;
    assert!(intend_as(&mut journal, b"a", Action::Recycle).is_err());
}

#[test]
fn dropping_the_journal_forces_the_folder_too() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    journal.force_folder = count_folder;
    drop(journal);
    assert_eq!(FOLDER_FORCED.get(), 1);
}

#[test]
fn after_a_shortening_the_folder_is_forced_again() {
    let (_folder, log) = folder();
    let size = entry_bytes();
    let mut journal = Journal::open(&log, size * 3).unwrap();
    journal.force_folder = count_folder;
    numbered(&mut journal, 10..13);
    assert_eq!(FOLDER_FORCED.get(), 1);
    // Shortens, and forces at once.
    intend_as(&mut journal, b"a", Action::DeleteForGood).unwrap();
    assert_eq!(FOLDER_FORCED.get(), 2);
}

#[test]
fn after_a_failed_write_the_journal_takes_the_next_line_as_torn() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    entry(&mut journal, "a");
    break_writing(&mut journal);
    assert!(intend_as(&mut journal, b"b", Action::Recycle).is_err());
    assert!(journal.torn);
    journal.file = Some(appending(&log).unwrap());
    entry(&mut journal, "c");
    check(&log, &["a", "c"], 0);
}

#[test]
fn a_long_detail_is_cut_between_characters() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    let ticket = intend(&mut journal, "a");
    let kept = "x".repeat(MAX_DETAIL - 1);
    let failure = Failure::Other(format!("{kept}\u{e9} and more"));
    journal.settle(ticket, &Ending::Failed(failure)).unwrap();
    let history = read_journal(&log).unwrap();
    assert_eq!(history.damaged, 0);
    let Some(Ending::Failed(Failure::Other(text))) = &history.operations[0].ending else {
        panic!("not a failure");
    };
    assert_eq!(*text, kept);
}

#[test]
fn a_log_with_a_line_too_long_is_shortened_all_the_same() {
    let (_folder, log) = folder();
    let mut bytes = vec![b'a'; MAX_LINE + 100];
    bytes.push(b'\n');
    fs::write(&log, bytes).unwrap();
    let mut journal = Journal::open(&log, MAX_LINE as u64).unwrap();
    entry(&mut journal, "a");
    check(&log, &["a"], 0);
}

#[test]
fn an_entry_that_does_not_fit_ends_those_kept() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    entry(&mut journal, "old");
    entry(&mut journal, &"b".repeat(1000));
    entry(&mut journal, "new");
    drop(journal);

    let mut journal = Journal::open(&log, 700).unwrap();
    intend(&mut journal, "last");

    check(&log, &["new", "last?"], 0);
}

#[test]
fn a_second_ending_does_not_take_the_place_of_the_first_in_a_shortening() {
    let (_folder, log) = folder();
    let mut bytes = seal("1\tI\t1\t0\trecycle\t7\troot/a");
    bytes.extend(seal("1\tE\t1\t0\tbin\t"));
    bytes.extend(seal("1\tE\t1\t0\tdeleted\t"));
    // Long enough for a shortening with room for the entry.
    bytes.extend(b"rubbish\n".repeat(50));
    fs::write(&log, &bytes).unwrap();
    let mut journal = Journal::open(&log, bytes.len() as u64).unwrap();

    intend(&mut journal, "b");

    let text = fs::read_to_string(&log).unwrap();
    assert!(
        text.contains("\tbin\t") && !text.contains("\tdeleted\t"),
        "{text}"
    );
}

/// Makes `link` lead to the folder `target`: a junction on Windows, which needs
/// no right to be made, and a symbolic link elsewhere.
fn link_folder(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .args([link, target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

fn unlink_folder(link: &Path) {
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
}

#[test]
fn a_log_opened_at_the_exact_path_given_keeps_to_it_through_a_link() {
    let folder = tempfile::tempdir().unwrap();
    let [first, second, link] = ["first", "second", "link"].map(|name| folder.path().join(name));
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    link_folder(&link, &first);
    let log = link.join("log");
    let resolved = open(&log);
    assert_eq!(resolved.path, fs::canonicalize(first.join("log")).unwrap());
    drop(resolved);

    let size = entry_bytes();
    let mut journal = Journal::open_exact(&log, size * 4).unwrap();
    assert_eq!(journal.path, log);
    entry(&mut journal, "before");
    // The link now leads elsewhere, and so does the path.
    unlink_folder(&link);
    link_folder(&link, &second);
    for number in 0..20 {
        entry(&mut journal, &number.to_string());
    }

    check(&first.join("log"), &["before"], 0);
    let there = names(&read_journal(&second.join("log")).unwrap());
    assert_eq!(there.last().unwrap(), "19");
    // Shortened there, and nothing left of how it was done.
    assert!(there.len() < 20, "{there:?}");
    assert!(!second.join("log.new").exists() && !first.join("log.new").exists());
}

#[test]
fn a_log_opened_at_the_exact_path_given_is_locked_beside_it() {
    let (_folder, log) = folder();
    let _journal = Journal::open_exact(&log, u64::MAX).unwrap();

    let error = Journal::open_exact(&log, u64::MAX).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert!(log.with_file_name("log.lock").exists());
}

#[test]
fn a_relative_path_is_not_taken_as_an_exact_one() {
    let name = Path::new("a-log-that-must-not-be-made");

    let error = Journal::open_exact(name, u64::MAX).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(!name.exists());
}

/// The log is not even touched while another journal has the lock: a shortening could then not
/// rename over it on some systems.
#[test]
fn a_log_that_someone_else_writes_is_not_opened() {
    let (_folder, log) = folder();
    let _journal = open(&log);
    let writable = fs::metadata(&log).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    // Opening it to write would be refused for that first.
    fs::set_permissions(&log, read_only).unwrap();
    let error = Journal::open(&log, u64::MAX).unwrap_err();
    fs::set_permissions(&log, writable).unwrap();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{error}");

    fs::remove_file(&log).unwrap();

    let error = Journal::open_exact(&log, u64::MAX).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert!(!log.exists(), "it was opened, and so made");
}

/// An entry whose ending waits for the next line, however slow this is.
fn entry_that_waits(journal: &mut Journal, name: &str) {
    let ticket = intend(journal, name);
    journal.synced = Some(Instant::now() + Duration::from_secs(3600));
    journal.settle(ticket, &Ending::InBin).unwrap();
    assert!(journal.unsynced);
}

thread_local!(static FORCED: Cell<u32> = const { Cell::new(0) });

fn count_forced(_: &File) -> io::Result<()> {
    FORCED.set(FORCED.get() + 1);
    Ok(())
}

#[test]
fn a_log_finished_is_all_on_the_disk() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    entry_that_waits(&mut journal, "a");
    journal.force_file = count_forced;

    journal.finish().unwrap();

    assert_eq!(FORCED.get(), 1, "once, and not again when dropped");
    check(&log, &["a"], 0);
}

#[test]
fn a_log_that_does_not_reach_the_disk_at_the_end_is_told() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    entry_that_waits(&mut journal, "a");
    journal.force_file = |file| {
        count_forced(file)?;
        Err(io::Error::other("not on the disk"))
    };

    let error = journal.finish().unwrap_err();

    assert_eq!(error.to_string(), "not on the disk");
    assert_eq!(FORCED.get(), 1, "once, and not again when dropped");
    // Whoever comes next can still write.
    entry(&mut open(&log), "b");
    check(&log, &["a", "b"], 0);
}

#[test]
fn a_new_log_whose_folder_does_not_reach_the_disk_is_told_too() {
    let (_folder, log) = folder();
    let mut journal = open(&log);
    journal.force_file = count_forced;
    journal.force_folder = |_| Err(io::Error::other("the folder is not on the disk"));

    let error = journal.finish().unwrap_err();

    assert_eq!(error.to_string(), "the folder is not on the disk");
    assert_eq!(FORCED.get(), 1, "once, and not again when dropped");
}
