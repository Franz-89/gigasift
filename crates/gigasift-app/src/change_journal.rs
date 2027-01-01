//! The change journals of the volumes, which tell what changed since the last scan.

use crate::host::VolumeKey;

/// What a journal can grow to. Few, as what matters is only how long it goes back.
const SIZES: [u64; 5] = [64 << 20, 128 << 20, 256 << 20, 512 << 20, 1 << 30];
/// The least part of the free space, as one in so many, that the growth has to fit in.
const SPARE: u64 = 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChangeJournal {
    /// A journal that was deleted and made again has another one.
    pub id: u64,
    /// The space it can take up before its oldest entries go.
    pub limit: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JournalError {
    /// Administrator rights are needed.
    Denied,
    /// The volume keeps no journal.
    Absent,
    /// The volume or its journal is not the one that was shown.
    Changed,
    NoSpace,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeJournal {
    pub volume: VolumeKey,
    /// The root as it is shown to the user.
    pub root: String,
    pub free: u64,
    pub journal: Result<ChangeJournal, JournalError>,
}

/// What the user confirmed: this journal, as it was shown, up to this size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Enlargement {
    volume: VolumeKey,
    from: ChangeJournal,
    to: u64,
}

impl VolumeJournal {
    /// What the journal can be enlarged to, the smallest first.
    pub fn sizes(&self) -> Vec<u64> {
        let Ok(journal) = self.journal else {
            return Vec::new();
        };
        SIZES
            .into_iter()
            .filter(|&size| size > journal.limit && fits(journal.limit, size, self.free))
            .collect()
    }

    /// `None` if it is not one of [`Self::sizes`].
    pub fn enlarge(&self, to: u64) -> Option<Enlargement> {
        let from = self.journal.ok()?;
        self.sizes().contains(&to).then_some(Enlargement {
            volume: self.volume,
            from,
            to,
        })
    }
}

impl Enlargement {
    pub fn volume(&self) -> VolumeKey {
        self.volume
    }

    pub fn to(&self) -> u64 {
        self.to
    }

    /// To be asked right before it is carried out, with what is there then.
    pub fn check(&self, journal: ChangeJournal, free: u64) -> Result<(), JournalError> {
        if journal != self.from || self.to <= journal.limit {
            Err(JournalError::Changed)
        } else if !fits(journal.limit, self.to, free) {
            Err(JournalError::NoSpace)
        } else {
            Ok(())
        }
    }
}

fn fits(from: u64, to: u64, free: u64) -> bool {
    to.saturating_sub(from) <= free / SPARE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(limit: u64, free: u64) -> VolumeJournal {
        VolumeJournal {
            volume: VolumeKey::new(7),
            root: "D:".into(),
            free,
            journal: Ok(ChangeJournal { id: 3, limit }),
        }
    }

    #[test]
    fn a_journal_only_grows_and_only_where_there_is_room() {
        let of = volume(128 << 20, 1 << 40);
        assert_eq!(of.sizes(), [256 << 20, 512 << 20, 1 << 30]);
        for refused in [64 << 20, 128 << 20, 300 << 20] {
            assert_eq!(of.enlarge(refused), None);
        }
        // Ten times the growth.
        assert_eq!(volume(32 << 20, 960 << 20).sizes(), [64 << 20, 128 << 20]);
        assert!(volume(1 << 30, 1 << 40).sizes().is_empty());
        let absent = VolumeJournal {
            journal: Err(JournalError::Absent),
            ..of
        };
        assert!(absent.sizes().is_empty());
    }

    #[test]
    fn what_was_confirmed_holds_only_for_what_was_shown() {
        let (limit, free) = (32 << 20, 1 << 40);
        let asked = volume(limit, free).enlarge(64 << 20).unwrap();
        let check = |id, limit, free| asked.check(ChangeJournal { id, limit }, free);
        assert_eq!(check(3, limit, free), Ok(()));
        assert_eq!(check(4, limit, free), Err(JournalError::Changed));
        assert_eq!(check(3, 128 << 20, free), Err(JournalError::Changed));
        assert_eq!(check(3, limit, 64 << 20), Err(JournalError::NoSpace));
    }
}
