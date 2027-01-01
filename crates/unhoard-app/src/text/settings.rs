//! What the page of the settings says.

use super::{Locale, format_size, grouped, localized};
use crate::settings::{Amount, SettingsNotice, Theme};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsGroup {
    Start,
    Duplicates,
    Suggestions,
    Ignored,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsNote {
    /// The name of the page, and of the button that opens it.
    Open,
    Close,
    Reset,
    Group(SettingsGroup),
    Theme,
    ThemeHelp,
    ThemeName(Theme),
    Ask,
    AskHelp,
    Amount(Amount),
    AmountHelp(Amount),
    Value(Amount, u64),
    Less,
    More,
    StopIgnoring,
    NothingIgnored,
    NothingIgnoredHelp,
    /// What a row or a suggested item can be told.
    AlwaysIgnore,
    Notice(SettingsNotice),
}

pub(super) fn settings_note(locale: Locale, note: SettingsNote) -> String {
    let words = match note {
        SettingsNote::Value(amount, bytes) if amount.is_size() => {
            return format_size(locale, bytes);
        }
        SettingsNote::Amount(amount) => amount_name(amount),
        SettingsNote::AmountHelp(amount) => amount_help(amount),
        SettingsNote::Open => ("Impostazioni", "Settings"),
        SettingsNote::Close => ("Chiudi", "Close"),
        SettingsNote::Reset => ("Valori iniziali", "Initial values"),
        SettingsNote::Group(SettingsGroup::Start) => ("Aspetto e avvio", "Appearance and start"),
        SettingsNote::Group(SettingsGroup::Duplicates) => ("Duplicati", "Duplicates"),
        SettingsNote::Group(SettingsGroup::Suggestions) => ("Suggerimenti", "Suggestions"),
        SettingsNote::Group(SettingsGroup::Ignored) => ("Mai suggeriti", "Never suggested"),
        SettingsNote::Theme => ("Tema", "Theme"),
        SettingsNote::ThemeHelp => (
            "Il contrasto elevato di Windows ha sempre la precedenza.",
            "High contrast in Windows always comes first.",
        ),
        SettingsNote::ThemeName(Theme::System) => ("Come Windows", "As Windows"),
        SettingsNote::ThemeName(Theme::Light) => ("Chiaro", "Light"),
        SettingsNote::ThemeName(Theme::Dark) => ("Scuro", "Dark"),
        SettingsNote::Ask => (
            "Chiedi i diritti di amministratore all’avvio",
            "Ask for administrator rights at the start",
        ),
        SettingsNote::AskHelp => (
            "Con questi diritti, i dischi NTFS vengono analizzati in pochi secondi. Vale dal prossimo avvio.",
            "With them, NTFS drives are scanned in seconds. Applies from the next start.",
        ),
        SettingsNote::Value(_, 1) => ("1 giorno", "1 day"),
        SettingsNote::Value(..) => ("{count} giorni", "{count} days"),
        SettingsNote::Less => ("Meno", "Less"),
        SettingsNote::More => ("Più", "More"),
        SettingsNote::StopIgnoring => ("Suggerisci di nuovo", "Suggest again"),
        SettingsNote::NothingIgnored => ("Nessun elemento ignorato", "Nothing is ignored"),
        SettingsNote::NothingIgnoredHelp => (
            "Usa “Ignora sempre” nel menu di una riga o accanto a un suggerimento.",
            "Use “Always ignore” in the menu of a row or beside a suggestion.",
        ),
        SettingsNote::AlwaysIgnore => ("Ignora sempre", "Always ignore"),
        SettingsNote::Notice(SettingsNotice::StartedAnew) => (
            "Impossibile leggere le impostazioni salvate: sono in uso quelle iniziali. Il vecchio file sarà conservato a parte alla prima modifica.",
            "The saved settings could not be read, so the initial ones are in use. The old file will be kept aside at the first change.",
        ),
        SettingsNote::Notice(SettingsNotice::NotSaved) => (
            "Impossibile salvare le impostazioni: le modifiche dureranno fino alla chiusura della finestra.",
            "The settings could not be saved: the changes last until the window is closed.",
        ),
        SettingsNote::Notice(SettingsNotice::NotIgnored) => (
            "Impossibile ignorare questo elemento: il suo nome non può essere salvato oppure ci sono già troppi elementi ignorati.",
            "This item cannot be ignored: its name cannot be saved, or too many items already are.",
        ),
    };
    let text = localized(locale, words);
    match note {
        SettingsNote::Value(_, days) => text.replace("{count}", &grouped(locale, days)),
        SettingsNote::AmountHelp(amount) => {
            text.replace("{days}", &grouped(locale, amount.initial()))
        }
        _ => text.to_owned(),
    }
}

const fn amount_name(amount: Amount) -> (&'static str, &'static str) {
    match amount {
        Amount::DuplicateSize => ("Duplicati: dimensione minima", "Duplicates: smallest size"),
        Amount::LargeFileSize => ("File grandi: dimensione", "Large files: size"),
        Amount::LargeFileDays => ("File grandi: attesa", "Large files: wait"),
        Amount::OldDownloadSize => ("Download vecchi: dimensione", "Old downloads: size"),
        Amount::OldDownloadDays => ("Download vecchi: attesa", "Old downloads: wait"),
        Amount::InstallerDays => ("Installer scaricati: attesa", "Downloaded installers: wait"),
        Amount::ProjectDays => ("Progetti fermi: attesa", "Still projects: wait"),
        Amount::StillFolderSize => ("Cartelle da zippare: dimensione", "Folders to zip: size"),
        Amount::StillFolderDays => ("Cartelle da zippare: attesa", "Folders to zip: wait"),
    }
}

const fn amount_help(amount: Amount) -> (&'static str, &'static str) {
    match amount {
        Amount::DuplicateSize => (
            "I file e le cartelle più piccoli non vengono confrontati. Una dimensione minore allunga la ricerca.",
            "Smaller files and folders are not compared. A smaller size makes the search longer.",
        ),
        Amount::LargeFileSize => (
            "Da questa dimensione, un file che non cambia da tempo viene suggerito come da valutare.",
            "From this size on, a file that has not changed for long is suggested for review.",
        ),
        Amount::LargeFileDays => (
            "Da quanto tempo un file grande deve essere rimasto invariato.",
            "How long a large file must have stayed unchanged.",
        ),
        Amount::OldDownloadSize => (
            "I file più piccoli nella cartella Download non vengono suggeriti.",
            "Smaller files in the Downloads folder are not suggested.",
        ),
        Amount::OldDownloadDays => (
            "Da quanto tempo un file deve essere rimasto invariato in Download.",
            "How long a file must have stayed in Downloads unchanged.",
        ),
        Amount::InstallerDays => (
            "Quanto tempo deve passare dal download prima che un installer venga suggerito.",
            "How long after the download an installer is suggested.",
        ),
        Amount::ProjectDays => (
            "Dopo questo tempo, ciò che un progetto può scaricare o ricreare viene suggerito come sicuro. Mai meno di {days} giorni.",
            "After this time, what a project can download or build again is suggested as safe. Never less than {days} days.",
        ),
        Amount::StillFolderSize => (
            "Le cartelle più piccole non vengono suggerite per la compressione.",
            "Smaller folders are not suggested for a zip.",
        ),
        Amount::StillFolderDays => (
            "Da quanto tempo tutto nella cartella deve essere rimasto invariato.",
            "How long everything in the folder must have stayed unchanged.",
        ),
    }
}

/// Said once an item is ignored.
pub fn will_ignore(locale: Locale, name: &str) -> String {
    localized(locale, ("“{name}” non apparirà più tra i suggerimenti e i duplicati. Puoi cambiare questa scelta nelle impostazioni.", "“{name}” will no longer appear among suggestions and duplicates. You can change this in the settings.")).replace("{name}", name)
}
