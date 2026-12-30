//! Window labels and date formats.

use crate::host::LocalDateTime;

const MISSING: &str = "—";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Locale {
    It,
    En,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextKey {
    Folders,
    Name,
    Allocated,
    Share,
    Files,
    Modified,
}

pub fn text(locale: Locale, key: TextKey) -> String {
    let (it, en) = match key {
        TextKey::Folders => ("Cartelle", "Folders"),
        TextKey::Name => ("Nome", "Name"),
        TextKey::Allocated => ("Spazio su disco", "Size on disk"),
        TextKey::Share => ("%", "%"),
        TextKey::Files => ("File", "Files"),
        TextKey::Modified => ("Modificato", "Modified"),
    };
    match locale {
        Locale::It => it,
        Locale::En => en,
    }
    .to_owned()
}

pub fn format_date(locale: Locale, local: Option<LocalDateTime>) -> String {
    let Some(LocalDateTime {
        year,
        month,
        day,
        hour,
        minute,
    }) = local
    else {
        return MISSING.to_owned();
    };
    match locale {
        Locale::It => format!("{day:02}/{month:02}/{year:04} {hour:02}:{minute:02}"),
        Locale::En => format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}"),
    }
}

pub(crate) fn format_share(locale: Locale, share: Option<u16>) -> String {
    let Some(share) = share else {
        return MISSING.to_owned();
    };
    let decimal = match locale {
        Locale::It => ',',
        Locale::En => '.',
    };
    format!("{}{decimal}{:02}%", share / 100, share % 100)
}
