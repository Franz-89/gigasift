//! The page of the suggestions.

use gigasift_app::{
    CheckState,
    suggest::{SHRINKS, ShrinkSums, SuggestionPage, SuggestionRow, Suggestions},
    text::{
        DupeNote, ProgramNote, ShrinkNote, SuggestNote, TextKey, format_size, level_title,
        suggestion_text, text,
    },
};
use gigasift_rules::Action;

use crate::{
    model::Model,
    side::{PageId, SideAction, SidePage, SideRow, SideText},
};

impl SidePage for SuggestionPage {
    type Row = SuggestionRow;

    // Past the heading, on the first suggestion.
    const START: u64 = 1;

    fn id(&self) -> PageId {
        PageId::Suggestions(self.id)
    }

    fn first(&self) -> u64 {
        self.first
    }

    fn total(&self) -> u64 {
        self.total
    }

    fn rows(&self) -> &[SuggestionRow] {
        &self.rows
    }

    fn group(row: &SuggestionRow) -> Option<u32> {
        match row {
            SuggestionRow::Suggestion(suggested) => Some(suggested.index),
            SuggestionRow::Shrinks(_) => Some(SHRINKS),
            _ => None,
        }
    }

    fn is_same(one: &SuggestionRow, other: &SuggestionRow) -> bool {
        use SuggestionRow::{Item, Level, Programs, Shrink, Shrinks, Suggestion};
        match (one, other) {
            (Level { level: one, .. }, Level { level: other, .. }) => one == other,
            (Suggestion(one), Suggestion(other)) => one.index == other.index,
            (Shrink(one), Shrink(other)) => one.number == other.number,
            (Item { path: one, .. }, Item { path: other, .. }) => one == other,
            (Programs { .. }, Programs { .. }) | (Shrinks(_), Shrinks(_)) => true,
            _ => false,
        }
    }
}

pub(crate) fn side_row(model: &Model, row: &SuggestionRow) -> SideRow {
    let locale = model.locale;
    match row {
        SuggestionRow::Level { level, bytes, .. } => SideRow {
            name: level_title(locale, *level).to_owned(),
            below: text(locale, TextKey::Suggest(SuggestNote::Level(*level))),
            size: format_size(locale, *bytes),
            heading: true,
            level: 1,
            open: None,
            check: CheckState::Unavailable,
            blocked: None,
            icon: None,
            dates: None,
        },
        SuggestionRow::Suggestion(suggested) => {
            let words = suggestion_text(locale, suggested, &model.view.settings.thresholds());
            let items = text(locale, TextKey::Items(suggested.items));
            SideRow {
                name: format!("{}  ·  {items}", words.title),
                below: words.why,
                size: format_size(locale, suggested.bytes),
                heading: false,
                level: 2,
                open: Some(suggested.open),
                check: suggested.check.clone(),
                blocked: None,
                icon: None,
                dates: None,
            }
        }
        SuggestionRow::Programs { count, bytes } => SideRow {
            name: {
                let title = text(locale, TextKey::Programs(ProgramNote::LittleUsedLine));
                let items = text(locale, TextKey::Items(u64::from(*count)));
                format!("{title}  ·  {items}")
            },
            below: {
                let days = model.little_use().days;
                text(locale, TextKey::Programs(ProgramNote::LittleUsedWhy(days)))
            },
            size: format_size(locale, *bytes),
            heading: false,
            level: 2,
            open: None,
            check: CheckState::Unavailable,
            blocked: None,
            icon: None,
            dates: None,
        },
        SuggestionRow::Shrinks(sums) => SideRow {
            name: {
                let title = text(locale, TextKey::Shrink(ShrinkNote::Advised));
                let items = text(locale, TextKey::Items(sums.folders));
                format!("{title}  ·  {items}")
            },
            below: shrinks_note(model, *sums),
            size: format_size(locale, sums.saving),
            heading: false,
            level: 2,
            open: Some(sums.open),
            check: CheckState::Unavailable,
            blocked: None,
            icon: None,
            dates: None,
        },
        SuggestionRow::Shrink(folder) => SideRow {
            name: if folder.little_used {
                let tag = text(locale, TextKey::Shrink(ShrinkNote::LittleUsed));
                format!("{}  ·  {tag}", folder.name)
            } else {
                folder.name.clone()
            },
            below: folder.path.clone(),
            size: format_size(locale, folder.before.saturating_sub(folder.expected)),
            heading: false,
            level: 3,
            open: None,
            check: CheckState::Unavailable,
            blocked: None,
            icon: None,
            dates: None,
        },
        SuggestionRow::Item {
            name,
            path,
            bytes,
            check,
            ..
        } => SideRow {
            name: name.clone(),
            below: path.clone(),
            size: format_size(locale, *bytes),
            heading: false,
            level: 3,
            open: None,
            check: check.clone(),
            blocked: None,
            icon: None,
            dates: None,
        },
    }
}

/// How the estimates go, or else what the row is about.
fn shrinks_note(model: &Model, sums: ShrinkSums) -> String {
    let note = match sums.estimating {
        Some((number, of)) => ShrinkNote::Estimating { number, of },
        None => ShrinkNote::AdvisedWhy,
    };
    text(model.locale, TextKey::Shrink(note))
}

fn actions(model: &Model) -> Vec<(SideAction, bool)> {
    let action = match &model.view.suggestions {
        Suggestions::None => return Vec::new(),
        Suggestions::Seeking(_) => (SideAction::Stop, true),
        Suggestions::Stopped | Suggestions::Failed(_) => (SideAction::Suggest, model.can_seek()),
        Suggestions::Found(page) => {
            let suggested = match &model.suggestions.detail {
                Some(SuggestionRow::Suggestion(suggested)) => suggested,
                Some(SuggestionRow::Item {
                    suggestion, item, ..
                }) => {
                    let ignore = SideAction::Ignore {
                        id: page.id,
                        index: *suggestion,
                        item: *item,
                    };
                    return vec![(ignore, model.can_use_rows())];
                }
                Some(SuggestionRow::Programs { .. }) => {
                    return vec![(SideAction::ShowPrograms, true)];
                }
                Some(SuggestionRow::Shrinks(sums)) => {
                    let all = SideAction::ShrinkAdvised(page.id, None);
                    let can = sums.folders > 0 && model.can_shrink();
                    let stop = sums.estimating.map(|_| (SideAction::Stop, true));
                    return stop.into_iter().chain([(all, can)]).collect();
                }
                Some(SuggestionRow::Shrink(folder)) => {
                    let ignore = SideAction::Ignore {
                        id: page.id,
                        index: SHRINKS,
                        item: folder.number,
                    };
                    let one = SideAction::ShrinkAdvised(page.id, Some(folder.number));
                    return vec![(ignore, model.can_use_rows()), (one, model.can_shrink())];
                }
                _ => return Vec::new(),
            };
            match suggested.action {
                Action::Zip => (
                    SideAction::Zip(page.id, suggested.index),
                    suggested.waits_for == 0 && model.usable_generation().is_some(),
                ),
                Action::EmptyRecycleBin => (SideAction::RecycleBin, true),
                Action::Delete | Action::Choose | Action::Explain => return Vec::new(),
            }
        }
    };
    vec![action]
}

/// What stands in place of the list.
fn state_note(model: &Model) -> Option<SuggestNote> {
    match &model.view.suggestions {
        Suggestions::None => Some(SuggestNote::Waiting),
        Suggestions::Seeking(step) => Some(SuggestNote::Step(*step)),
        Suggestions::Stopped => Some(SuggestNote::Stopped),
        Suggestions::Failed(_) => Some(SuggestNote::Failed),
        Suggestions::Found(page) if page.summary.cloud_drive => Some(SuggestNote::CloudDrive),
        Suggestions::Found(page) if page.total == 0 => Some(SuggestNote::Empty),
        Suggestions::Found(_) => None,
    }
}

/// What the page tells above its bottom line.
pub(crate) fn notes(page: &SuggestionPage) -> impl Iterator<Item = TextKey> + use<> {
    let summary = page.summary;
    let missed = (summary.not_estimated > 0).then_some(summary.not_estimated);
    let missed = missed.map(SuggestNote::NotEstimated);
    let folder = (!summary.whole_volume && !summary.cloud_drive).then_some(SuggestNote::OnlyFolder);
    let ignored = (summary.ignored && !summary.cloud_drive).then_some(DupeNote::IgnoredLeftOut);
    let notes = missed.into_iter().chain(folder).map(TextKey::Suggest);
    notes.chain(ignored.map(TextKey::Dupes))
}

pub(crate) fn side_text(model: &Model) -> SideText {
    let locale = model.locale;
    let mut words = SideText {
        note: state_note(model).map(|note| text(locale, TextKey::Suggest(note))),
        actions: actions(model),
        ..SideText::default()
    };
    let list = &model.suggestions;
    if let Some(row) = list.detail.as_ref().filter(|_| words.note.is_none()) {
        let SideRow {
            name, below, size, ..
        } = side_row(model, row);
        words.title = format!("{name}  ·  {size}");
        words.paragraphs.push(below);
        let group = match row {
            SuggestionRow::Level { .. }
            | SuggestionRow::Programs { .. }
            | SuggestionRow::Shrinks(_)
            | SuggestionRow::Shrink(_) => None,
            SuggestionRow::Suggestion(_) => Some(row),
            SuggestionRow::Item { suggestion, .. } => list.groups.get(suggestion),
        };
        if let Some(SuggestionRow::Suggestion(group)) = group {
            let follows = suggestion_text(locale, group, &model.view.settings.thresholds()).then;
            words.paragraphs.push(follows);
        }
        let notes = match row {
            SuggestionRow::Shrinks(sums) if sums.not_estimated > 0 => {
                vec![ShrinkNote::NotEstimated(sums.not_estimated)]
            }
            SuggestionRow::Shrink(folder) => {
                let would = ShrinkNote::Would {
                    before: folder.before,
                    expected: folder.expected,
                };
                let little = folder.little_used.then_some(ShrinkNote::LittleUsedWhy);
                [would].into_iter().chain(little).collect()
            }
            _ => Vec::new(),
        };
        let notes = notes
            .into_iter()
            .map(|note| text(locale, TextKey::Shrink(note)));
        words.paragraphs.extend(notes);
    }
    words
}
