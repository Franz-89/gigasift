//! Window labels and date formats.

use crate::host::LocalDateTime;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Locale {
    It,
    En,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextKey {
    Folders,
}

pub fn text(locale: Locale, key: TextKey) -> String {
    let (it, en) = match key {
        TextKey::Folders => ("Cartelle", "Folders"),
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
        return "—".to_owned();
    };
    match locale {
        Locale::It => format!("{day:02}/{month:02}/{year:04} {hour:02}:{minute:02}"),
        Locale::En => format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}"),
    }
}
