//! The page of the duplicates.

use gigasift_app::{
    CheckState,
    duplicates::{CopyId, DuplicateRow, Duplicates, DuplicatesPage},
    settings::Amount,
    text::{DupeNote, TextKey, changed_on, format_size, text},
};
use gigasift_dupes::Kind;

use crate::{
    model::Model,
    side::{PageId, SideAction, SidePage, SideRow, SideText},
};

impl SidePage for DuplicatesPage {
    type Row = DuplicateRow;

    const START: u64 = 0;

    fn id(&self) -> PageId {
        PageId::Duplicates(self.id)
    }

    fn first(&self) -> u64 {
        self.first
    }

    fn total(&self) -> u64 {
        self.total
    }

    fn rows(&self) -> &[DuplicateRow] {
        &self.rows
    }

    fn above(&self) -> Option<&DuplicateRow> {
        self.above.as_ref()
    }

    fn group(row: &DuplicateRow) -> Option<u32> {
        match row {
            DuplicateRow::Group { index, .. } => Some(*index),
            DuplicateRow::Copy { .. } => None,
        }
    }
}

pub(crate) fn side_row(model: &Model, row: &DuplicateRow) -> SideRow {
    let locale = model.locale;
    let say = |note| text(locale, TextKey::Dupes(note));
    match row {
        DuplicateRow::Group {
            kind,
            name,
            copies,
            each,
            recoverable,
            open,
            check,
            blocked,
            ..
        } => SideRow {
            name: format!("{name}  ·  {}", say(DupeNote::Copies(*copies))),
            below: say(DupeNote::Same(*kind, *each)),
            size: format_size(locale, *recoverable),
            heading: false,
            level: 1,
            open: Some(*open),
            check: check.clone(),
            blocked: blocked.map(|why| say(DupeNote::Blocked(why))),
            icon: None,
            dates: None,
        },
        DuplicateRow::Copy {
            path,
            modified,
            bytes,
            keep,
            check,
            blocked,
            ..
        } => {
            let changed = changed_on(locale, modified);
            let stays = keep.map(|_| say(DupeNote::Stays));
            let below: Vec<_> = stays.into_iter().chain(changed).collect();
            SideRow {
                name: path.clone(),
                below: below.join("  ·  "),
                size: format_size(locale, *bytes),
                heading: false,
                level: 2,
                open: None,
                check: check.clone(),
                blocked: blocked.map(|why| say(DupeNote::Blocked(why))),
                icon: None,
                dates: None,
            }
        }
    }
}

/// The copy whose picture stands for the current row. That of a group is the one proposed to
/// stay, as all are the same.
pub(crate) fn current_copy(model: &Model) -> Option<CopyId> {
    let found = model.duplicates_page()?.id;
    let (group, copy) = match model.duplicates.detail.as_ref()? {
        DuplicateRow::Group {
            index,
            kind: Kind::Files,
            ..
        } => (*index, 0),
        DuplicateRow::Copy {
            group,
            copy,
            kind: Kind::Files,
            ..
        } => (*group, *copy),
        _ => return None,
    };
    Some(CopyId { found, group, copy })
}

/// Where a search can be started.
fn places(model: &Model) -> Vec<(SideAction, bool)> {
    let can = model.can_seek();
    let folder = model.folder.as_ref();
    let folder = folder.map(|(row, _)| (SideAction::Find(Some(*row)), can));
    let all = (SideAction::Find(None), can);
    [all].into_iter().chain(folder).collect()
}

fn state(model: &Model) -> (Option<DupeNote>, Vec<(SideAction, bool)>) {
    let smallest = model.view.settings.amount(Amount::DuplicateSize);
    let note = match &model.view.duplicates {
        Duplicates::Found(page) if model.asking && page.total > 0 => {
            let mut actions = places(model);
            actions.push((SideAction::ToResults, true));
            return (Some(DupeNote::Ask(smallest)), actions);
        }
        Duplicates::None => DupeNote::Ask(smallest),
        Duplicates::Seeking(step) => {
            return (Some(DupeNote::Step(*step)), vec![(SideAction::Stop, true)]);
        }
        Duplicates::Stopped { kept } => DupeNote::Stopped { kept: *kept },
        Duplicates::Failed(_) => DupeNote::Failed,
        Duplicates::Found(page) if page.total == 0 => {
            let notes = page.summary.notes;
            match (notes.nothing_searched, notes.ignored) {
                (true, true) => DupeNote::FolderIgnored,
                (true, false) => DupeNote::NothingSearched,
                (false, _) => DupeNote::Empty(smallest),
            }
        }
        Duplicates::Found(page) => {
            let others = others(model, page).into_iter();
            let again = (SideAction::NewSearch, model.can_seek());
            return (None, others.chain([again]).collect());
        }
    };
    (Some(note), places(model))
}

/// The button of the group that the current row is or belongs to.
fn others(model: &Model, page: &DuplicatesPage) -> Option<(SideAction, bool)> {
    let list = &model.duplicates;
    let group = match list.detail.as_ref()? {
        row @ DuplicateRow::Group { .. } => row,
        DuplicateRow::Copy { group, .. } => list.groups.get(group)?,
    };
    let DuplicateRow::Group {
        index,
        check,
        blocked,
        ..
    } = group
    else {
        return None;
    };
    let free = matches!(
        check,
        CheckState::Empty | CheckState::Mixed | CheckState::Checked
    );
    let action = SideAction::Others {
        id: page.id,
        group: *index,
        clear: *check == CheckState::Checked,
    };
    Some((action, free && blocked.is_none() && model.can_use_rows()))
}

/// What the page tells above its bottom line.
pub(crate) fn notes(page: &DuplicatesPage) -> impl Iterator<Item = TextKey> + use<> {
    let summary = page.summary;
    let some = summary.groups > 0;
    let total = DupeNote::Summary {
        groups: summary.groups,
        recoverable: summary.recoverable,
    };
    [
        some.then_some(total),
        (some && summary.at_most).then_some(DupeNote::AtMost),
        (some && summary.notes.data_of_programs).then_some(DupeNote::DataOfPrograms),
        summary
            .notes
            .internals_left_out
            .then_some(DupeNote::InternalsLeftOut),
        // A page with nothing says it by itself.
        (summary.notes.ignored && !summary.notes.nothing_searched)
            .then_some(DupeNote::IgnoredLeftOut),
        (summary.unread > 0).then_some(DupeNote::Unread(summary.unread)),
        summary.notes.not_kept.then_some(DupeNote::NotKept),
    ]
    .into_iter()
    .flatten()
    .map(TextKey::Dupes)
}

pub(crate) fn side_text(model: &Model) -> SideText {
    let locale = model.locale;
    let say = |note| text(locale, TextKey::Dupes(note));
    let (note, actions) = state(model);
    let mut words = SideText {
        note: note.map(say),
        actions,
        ..SideText::default()
    };
    let detail = model.duplicates.detail.as_ref();
    let Some(row) = detail.filter(|_| words.note.is_none()) else {
        return words;
    };
    let SideRow {
        name,
        below,
        size,
        blocked,
        ..
    } = side_row(model, row);
    let (kind, file) = match row {
        DuplicateRow::Group { kind, name, .. } => {
            words.title = format!("{name}  ·  {size}");
            words.paragraphs.push(below);
            (*kind, name.as_str())
        }
        DuplicateRow::Copy {
            kind,
            path,
            modified,
            keep,
            ..
        } => {
            let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
            words.title = format!("{file}  ·  {size}");
            words.paragraphs.push(name);
            words.paragraphs.extend(changed_on(locale, modified));
            let reason = keep.map(|reason| say(DupeNote::Keep(reason)));
            words.paragraphs.extend(reason);
            (*kind, file)
        }
    };
    words
        .paragraphs
        .push(blocked.unwrap_or_else(|| say(DupeNote::How)));
    words.kind = Some(match kind {
        Kind::Folders => say(DupeNote::Folder),
        Kind::Files => extension(file).unwrap_or_else(|| say(DupeNote::File)),
    });
    words
}

/// What tells the type of a file, if it is short enough to be that.
fn extension(name: &str) -> Option<String> {
    let (stem, extension) = name.rsplit_once('.')?;
    let fits = (1..=8).contains(&extension.chars().count());
    (!stem.is_empty() && fits && extension.chars().all(char::is_alphanumeric))
        .then(|| extension.to_uppercase())
}
