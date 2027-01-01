use std::cell::Cell;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use gigasift_actions::{
    Deletion, Ending, Entry, Failure, FinalPlan, Guard, Intent, Irrevocable, Kind, Ledger, NoBin,
    Outcome, Plan, Prepared, RecycleError, Size, State, Ticket,
};
use gigasift_app::removal::{LostCopies, NoArchive, Released, RemovalConsent, RemovalEngine};
use gigasift_archive::{Error, ErrorKind};
use gigasift_core::scan::Progress;
use gigasift_core::tree::{NodeId, Tree};

#[derive(Default)]
pub struct TestEngine<'a> {
    pub free: Cell<u64>,
    pub before_item: Option<&'a dyn Fn(usize)>,
    pub final_fails: Cell<bool>,
}

impl RemovalEngine for TestEngine<'_> {
    type Platform = Disk;
    type Receipt = u64;
    type Operated = Outcome<u64>;
    type Second<'t> = FinalPlan<'t>;

    fn unopenable(&self, _: &Tree, _: NodeId) -> Option<String> {
        None
    }

    fn disk_path(&self, tree: &Tree, node: NodeId) -> PathBuf {
        String::from_utf8_lossy(tree.name(node)).as_ref().into()
    }

    fn zip_name_key(&self, name: &[u8]) -> String {
        String::from_utf8_lossy(name).to_lowercase()
    }

    fn zip_exists(&self, _: &Path) -> bool {
        false
    }

    fn no_archive(&self, _: &Path) -> Option<NoArchive> {
        None
    }

    fn zip_volume(&self, folder: &Path) -> Option<(String, u64)> {
        let root = if folder == Path::new("separate") {
            "separate"
        } else {
            "volume"
        };
        Some((root.to_owned(), self.free.get()))
    }

    fn estimate(&self, folder: &Path, _: &Progress) -> Result<u64, Error> {
        if folder == Path::new("inner") {
            Err(ErrorKind::InUse(folder.to_owned()).into())
        } else {
            Ok(524_288)
        }
    }

    fn left_without_copy_by(
        &self,
        _: &Disk,
        plan: &Plan<'_>,
        groups: &[gigasift_dupes::Group],
    ) -> io::Result<Vec<usize>> {
        let tree = plan.tree();
        let goes = |&node: &NodeId| {
            std::iter::successors(Some(node), |&node| tree.parent(node))
                .any(|node| plan.items().iter().any(|item| item.node == node))
        };
        let lost = groups.iter().enumerate();
        let lost = lost.filter(|(_, group)| group.members.iter().all(goes));
        Ok(lost.map(|(at, _)| at).collect())
    }

    fn finds_again(&self, _: &Disk) -> bool {
        true
    }

    fn has_bin(&self, _: &Disk) -> bool {
        true
    }

    fn archive(&self, _: &Outcome<u64>, _: &[&[u8]]) -> Option<PathBuf> {
        None
    }

    fn operate(
        &self,
        disk: &Disk,
        plan: &Plan<'_>,
        groups: &[gigasift_dupes::Group],
        _: RemovalConsent,
        progress: &Progress,
    ) -> io::Result<Outcome<u64>> {
        assert!(groups.is_empty());
        let mut at = 0;
        Ok(gigasift_actions::run(
            plan,
            disk,
            &mut |_| {
                if let Some(before) = self.before_item {
                    before(at);
                }
                at += 1;
                Ok(Prepared::default())
            },
            &mut Paper,
            progress,
        ))
    }

    fn outcome<'o>(&self, operated: &'o Outcome<u64>) -> &'o Outcome<u64> {
        operated
    }

    fn free(
        &self,
        disk: &Disk,
        operated: Outcome<u64>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> Released<Outcome<u64>> {
        let freed = gigasift_actions::free_now(
            operated.bin,
            consent,
            disk,
            &mut |_| Ok(()),
            &mut Paper,
            progress,
        );
        let remaining = freed.bin.items().iter().map(|item| item.space()).sum();
        Released {
            results: freed.results,
            freed: freed.freed,
            stopped: freed.stopped,
            rescan: Vec::new(),
            lacking: Vec::new(),
            left: Outcome {
                bin: freed.bin,
                in_bin: remaining,
                ..operated
            },
        }
    }

    fn review_again<'t>(
        &self,
        operated: &Outcome<u64>,
        guard: &Guard<'t>,
        disk: &Disk,
        chosen: &[usize],
        _: &Progress,
    ) -> io::Result<FinalPlan<'t>> {
        let items: Vec<_> = chosen
            .iter()
            .map(|&at| operated.set_aside[at].clone())
            .collect();
        Ok(gigasift_actions::review_set_aside(guard, &items, disk))
    }

    fn plan<'s, 't>(&self, second: &'s Self::Second<'t>) -> &'s FinalPlan<'t> {
        second
    }

    fn left_without_copy(&self, _: &FinalPlan<'_>) -> Vec<LostCopies> {
        Vec::new()
    }

    fn delete_for_good(
        &self,
        disk: &Disk,
        second: FinalPlan<'_>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> io::Result<Outcome<u64>> {
        if self.final_fails.get() {
            return Err(io::Error::other("test error"));
        }
        Ok(gigasift_actions::delete_for_good(
            second,
            consent,
            disk,
            &mut |_| Ok(Prepared::default()),
            &mut Paper,
            progress,
        ))
    }
}

struct Paper;

impl Ledger for Paper {
    fn intend(&mut self, _: &Intent<'_>) -> io::Result<Ticket> {
        Ok(Ticket(0))
    }

    fn settle(&mut self, _: Ticket, _: &Ending) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub struct Disk {
    pub moves: Cell<usize>,
    pub deletes: Cell<usize>,
    /// Files that the Bin does not take, besides the folder.
    pub refused: Vec<u64>,
    /// What goes to the Bin and is not found there again.
    pub no_receipt: Vec<u64>,
    pub deleted: std::cell::RefCell<Vec<u64>>,
}

impl Disk {
    pub fn state(file_id: u64) -> State {
        let (kind, logical) = match file_id {
            2 => (Kind::File, 8192),
            3 => (Kind::Directory, 0),
            4 => (Kind::File, 4096),
            _ => unreachable!(),
        };
        State {
            file_id,
            kind,
            logical,
            modified: 0,
            cloud: false,
        }
    }
}

impl gigasift_actions::Platform for Disk {
    type Held = u64;
    type Receipt = u64;

    fn lasting_id(&self, _: u64) -> bool {
        true
    }

    fn open(&self, path: &[&[u8]]) -> Result<u64, Failure> {
        match path {
            [b"root", b"binned"] => Ok(2),
            [b"root", b"aside"] => Ok(3),
            [b"root", b"third"] => Ok(4),
            _ => Err(Failure::Missing),
        }
    }

    fn state(&self, &file_id: &u64) -> Result<State, Failure> {
        Ok(Self::state(file_id))
    }

    fn contents(
        &self,
        &file_id: &u64,
        visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        assert_eq!(file_id, 3);
        _ = visit(&Entry {
            folder: 0,
            name: b"child",
            state: Self::state(4),
        });
        Ok(())
    }

    fn bin_accepts(&self, &file_id: &u64, _: &Size) -> Result<(), NoBin> {
        if file_id == 3 || self.refused.contains(&file_id) {
            Err(NoBin::TooLarge)
        } else {
            Ok(())
        }
    }

    fn recycle(&self, file_id: u64) -> Result<Option<u64>, RecycleError> {
        self.moves.set(self.moves.get() + 1);
        Ok((!self.no_receipt.contains(&file_id)).then_some(file_id))
    }

    fn open_recycled(&self, &receipt: &u64) -> Result<u64, Failure> {
        Ok(receipt)
    }

    fn delete(
        &self,
        file_id: u64,
        _: &mut dyn FnMut(&Entry<'_>) -> bool,
    ) -> Result<Deletion, Failure> {
        self.deletes.set(self.deletes.get() + 1);
        self.deleted.borrow_mut().push(file_id);
        Ok(if file_id == 3 {
            Deletion::Partial { left: 1 }
        } else {
            Deletion::Whole
        })
    }
}
