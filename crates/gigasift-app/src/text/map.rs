//! What the page of the map says.

use super::{Locale, TextKey, grouped, localized, text};
use crate::map::{FileKind, TileKind};
use crate::rows::Row;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MapNote {
    Tab,
    Kind(TileKind),
    /// What the buttons of the path are, for those who cannot see it.
    Path,
    Empty,
    Details,
}

pub(super) fn map_note(locale: Locale, note: MapNote) -> String {
    let words = match note {
        MapNote::Tab => ("Mappa", "Map"),
        MapNote::Kind(TileKind::Folder) => ("Cartella", "Folder"),
        MapNote::Kind(TileKind::File(kind)) => kind_name(kind),
        MapNote::Kind(TileKind::Others(1)) => ("1 altro elemento", "1 more item"),
        MapNote::Kind(TileKind::Others(count)) => {
            let count = grouped(locale, count);
            return match locale {
                Locale::It => format!("Altri {count} elementi"),
                Locale::En => format!("{count} more items"),
            };
        }
        MapNote::Path => ("Cartella sulla mappa", "Folder on the map"),
        MapNote::Empty => (
            "Qui non c'è nulla che occupi spazio.",
            "Nothing here takes up space.",
        ),
        MapNote::Details => ("Elemento attuale", "Current item"),
    };
    localized(locale, words).to_owned()
}

fn kind_name(kind: FileKind) -> (&'static str, &'static str) {
    match kind {
        FileKind::Video => ("Video", "Video"),
        FileKind::Image => ("Immagini", "Images"),
        FileKind::Audio => ("Audio", "Audio"),
        FileKind::Document => ("Documenti", "Documents"),
        FileKind::Archive => ("Archivi", "Archives"),
        FileKind::Program => ("Programmi", "Programs"),
        FileKind::System => ("Windows", "Windows"),
        FileKind::Other => ("Altro", "Other"),
    }
}

/// What the button of a folder above the one on the map does, read aloud.
pub fn map_up(locale: Locale, folder: &str) -> String {
    match locale {
        Locale::It => format!("Torna a {folder}"),
        Locale::En => format!("Up to {folder}"),
    }
}

/// What is known of the current item, besides its name.
pub fn map_details(locale: Locale, row: &Row, kind: TileKind) -> String {
    let of = |key, value: &str| format!("{} {value}", text(locale, key));
    let mut parts = vec![
        row.cells.allocated.clone(),
        row.cells.share.clone(),
        map_note(locale, MapNote::Kind(kind)),
    ];
    if kind == TileKind::Folder {
        parts.push(of(TextKey::Files, &row.cells.files));
    }
    parts.push(of(TextKey::Modified, &row.cells.modified));
    parts.join("  ·  ")
}
