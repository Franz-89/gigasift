//! The log of an operation.

use super::*;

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
            &mut Failing(lines),
            &Progress::default(),
        )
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

fn refusal(disk: &Disk, plan: &Plan<'_>, journal: &Path) -> io::Error {
    let stand = disk.stand(&[], &[]);
    let source = DupeSource::new(&disk.win, &disk.tree);
    let parts = Parts {
        platform: &stand,
        source: &source,
        archive: &ArchivePlatform,
    };
    operate_with(plan, &parts, &[], journal, &Progress::default()).unwrap_err()
}

#[test]
fn nothing_is_done_without_a_journal() {
    let disk = folder();
    let plan = disk.plan(&["p/dir"], &[]);
    fs::create_dir_all(disk.journal()).unwrap();

    refusal(&disk, &plan, &disk.journal());

    untouched(&disk, false);
}

#[test]
fn a_journal_inside_what_the_plan_moves_is_refused() {
    let disk = folder();
    for inside in ["p/dir/log", "P/DIR/sub/new/Unhoard/log"] {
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

    assert_eq!(journal.parent(), scans.parent());
    assert_eq!(journal.file_name().unwrap(), "operations.log");
}
