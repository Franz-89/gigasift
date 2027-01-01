//! The journal of operations, as the window shows it.

use gigasift_actions::{Ending, History, Logged, Status};

use crate::Viewport;
use crate::host::{HostError, LocalDateTime};
use crate::removal::ReviewId;
use crate::text::{Locale, ReviewRowText, journal_row};

/// Some of the operations, the newest first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JournalPage {
    /// Of this reading of the journal.
    pub id: ReviewId,
    pub first: u64,
    pub total: u64,
    /// Lines that could not be used.
    pub damaged: u64,
    /// The journal could not be read.
    pub failed: bool,
    pub rows: Vec<ReviewRowText>,
}

impl JournalPage {
    pub fn new(
        locale: Locale,
        id: ReviewId,
        history: &Result<History, HostError>,
        viewport: Viewport,
        date: impl Fn(i64) -> Option<LocalDateTime>,
    ) -> Self {
        let empty = History::default();
        let shown = history.as_ref().unwrap_or(&empty);
        let total = shown.operations.len() as u64;
        let count = Viewport {
            first: 0,
            ..viewport
        }
        .count(total);
        let first = viewport.first.min(total - count as u64);
        let newest = shown.operations.iter().rev();
        Self {
            id,
            first,
            total,
            damaged: shown.damaged,
            failed: history.is_err(),
            rows: newest
                .skip(first as usize)
                .take(count)
                .map(|entry| journal_row(locale, entry, date(entry.started)))
                .collect(),
        }
    }
}

/// The status that ended so. `None` if it is not known, and for what has sizes instead.
pub(crate) fn ended(entry: &Logged) -> Option<Status> {
    Some(match entry.ending.clone()? {
        Ending::InBin => Status::InBin,
        Ending::Deleted => Status::Deleted,
        Ending::Partial { left } => Status::Partial { left },
        Ending::SetAside(reason) => Status::SetAside(reason),
        Ending::Skipped(reason) => Status::Skipped(reason),
        Ending::Failed(failure) => Status::Failed(failure),
        Ending::Resized { .. } => return None,
    })
}

#[cfg(test)]
mod tests {
    use gigasift_actions::Action;

    use super::*;

    #[test]
    fn what_was_compressed_is_told_with_its_sizes() {
        let entry = |action| Logged {
            path: vec![b"D:".to_vec(), b"app".to_vec()],
            action,
            size: 4096,
            started: 0,
            ended: Some(1),
            ending: Some(Ending::Resized {
                before: 3 << 20,
                after: 1 << 20,
            }),
        };
        let row = journal_row(Locale::En, &entry(Action::Compress), None);
        assert_eq!(row.action, "Compress in place · Done");
        assert_eq!(row.detail, "— · From 3.0 MiB to 1.0 MiB");
        let row = journal_row(Locale::It, &entry(Action::Decompress), None);
        assert_eq!(row.action, "Decompressione · Completata");
    }
}
