//! What the page of the settings says.

use super::{Locale, format_size, grouped, localized};
use crate::change_journal::{ChangeJournal, JournalError, VolumeJournal};
use crate::settings::{Amount, SettingsNotice, Theme, Unit};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsGroup {
    Start,
    Duplicates,
    Suggestions,
    Journal,
    Ignored,
    About,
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
    JournalRights,
    JournalSize,
    JournalWaiting,
    JournalAbsent,
    JournalUnread,
    NoJournals,
    Enlarge,
    NewSize,
    NewSizeHelp,
    CancelEnlarge,
    EnlargeNow,
    /// Why a change journal was not enlarged.
    NotEnlarged(JournalError),
    /// The name of the program with its version.
    Version,
    License,
    Project,
    ProjectAddress,
    Libraries,
    LibrariesHelp,
}

pub(super) fn settings_note(locale: Locale, note: SettingsNote) -> String {
    let words = match note {
        SettingsNote::Amount(amount) => amount_name(amount),
        SettingsNote::AmountHelp(amount) => amount_help(amount),
        SettingsNote::Open => ("Impostazioni", "Settings"),
        SettingsNote::Close => ("Chiudi", "Close"),
        SettingsNote::Reset => ("Valori iniziali", "Initial values"),
        SettingsNote::Group(SettingsGroup::Start) => ("Aspetto e avvio", "Appearance and start"),
        SettingsNote::Group(SettingsGroup::Duplicates) => ("Duplicati", "Duplicates"),
        SettingsNote::Group(SettingsGroup::Suggestions) => ("Suggerimenti", "Suggestions"),
        SettingsNote::Group(SettingsGroup::Journal) => {
            ("Registro modifiche di Windows", "Change journal of Windows")
        }
        SettingsNote::Group(SettingsGroup::Ignored) => ("Mai suggeriti", "Never suggested"),
        SettingsNote::Group(SettingsGroup::About) => ("Informazioni", "About"),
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
        SettingsNote::Value(amount, value) => match (amount.unit(), value) {
            (Unit::Bytes, bytes) => return format_size(locale, bytes),
            (Unit::Percent, _) => ("{count}%", "{count}%"),
            (Unit::Days, 1) => ("1 giorno", "1 day"),
            (Unit::Days, _) => ("{count} giorni", "{count} days"),
        },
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
        SettingsNote::JournalRights => (
            "Servono i diritti di amministratore per leggerlo e ingrandirlo.",
            "Administrator rights are needed to read and enlarge it.",
        ),
        SettingsNote::JournalSize => (
            "Dimensione del registro modifiche",
            "Size of the change journal",
        ),
        SettingsNote::JournalWaiting => (
            "Sarà mostrata appena termina l’analisi in corso.",
            "Shown as soon as the scan in progress ends.",
        ),
        SettingsNote::JournalAbsent => (
            "Questo disco non ha un registro modifiche: ogni analisi lo legge per intero.",
            "This drive keeps no change journal: each scan reads it all.",
        ),
        SettingsNote::JournalUnread => (
            "Impossibile leggere la dimensione.",
            "Its size could not be read.",
        ),
        SettingsNote::NoJournals => ("Nessun disco NTFS", "No NTFS drives"),
        SettingsNote::Enlarge => ("Ingrandisci…", "Enlarge…"),
        SettingsNote::NewSize => ("Nuova dimensione", "New size"),
        SettingsNote::NewSizeHelp => (
            "Solo dimensioni che lasciano abbastanza spazio libero.",
            "Only sizes that leave enough free space.",
        ),
        SettingsNote::CancelEnlarge => ("Annulla", "Cancel"),
        SettingsNote::EnlargeNow => ("Ingrandisci", "Enlarge"),
        SettingsNote::NotEnlarged(JournalError::Denied) => (
            "Il registro modifiche non è stato ingrandito: servono i diritti di amministratore.",
            "The change journal was not enlarged: administrator rights are needed.",
        ),
        SettingsNote::NotEnlarged(JournalError::Absent | JournalError::Changed) => (
            "Il registro modifiche non è stato ingrandito: nel frattempo il disco o il suo registro sono cambiati.",
            "The change journal was not enlarged: the drive or its journal changed in the meantime.",
        ),
        SettingsNote::NotEnlarged(JournalError::NoSpace) => (
            "Il registro modifiche non è stato ingrandito: lo spazio libero non è sufficiente.",
            "The change journal was not enlarged: there is not enough free space.",
        ),
        SettingsNote::NotEnlarged(JournalError::Failed) => (
            "Il registro modifiche non è stato ingrandito: Windows ha rifiutato la richiesta.",
            "The change journal was not enlarged: Windows refused.",
        ),
        SettingsNote::Version => return concat!("Gigasift ", env!("CARGO_PKG_VERSION")).to_owned(),
        SettingsNote::License => (
            "Gratuito e open source, con licenza MIT o Apache 2.0.",
            "Free and open source, under the MIT or the Apache 2.0 license.",
        ),
        SettingsNote::Project => ("Pagina del progetto", "Project page"),
        SettingsNote::ProjectAddress => {
            let address = env!("CARGO_PKG_REPOSITORY");
            return address.trim_start_matches("https://").to_owned();
        }
        SettingsNote::Libraries => ("Licenze delle librerie", "Library licenses"),
        SettingsNote::LibrariesHelp => (
            "In THIRD-PARTY-NOTICES.txt, accanto al programma.",
            "In THIRD-PARTY-NOTICES.txt, next to the program.",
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
        Amount::ProgramSize => (
            "Programmi poco usati: dimensione",
            "Little-used programs: size",
        ),
        Amount::ProgramDays => ("Programmi poco usati: attesa", "Little-used programs: wait"),
        Amount::ShrinkSize => (
            "Programmi da comprimere: dimensione",
            "Programs to compress: size",
        ),
        Amount::ShrinkPercent => (
            "Programmi da comprimere: risparmio",
            "Programs to compress: saving",
        ),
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
        Amount::ProgramSize => (
            "I programmi più piccoli non vengono segnalati come poco usati.",
            "Smaller programs are not pointed out as little used.",
        ),
        Amount::ProgramDays => (
            "Da quanto tempo un programma deve essere rimasto inutilizzato.",
            "How long a program must have gone unused.",
        ),
        Amount::ShrinkSize => (
            "Le cartelle dei programmi più piccole di questo valore sono escluse dai suggerimenti per la compressione sul posto.",
            "Folders of programs smaller than this are not suggested for compressing in place.",
        ),
        Amount::ShrinkPercent => (
            "Di quanto si prevede che la cartella si riduca, come minimo.",
            "How much smaller the folder is expected to get, at least.",
        ),
    }
}

/// Said once an item is ignored.
pub fn will_ignore(locale: Locale, name: &str) -> String {
    localized(locale, ("“{name}” non apparirà più tra i suggerimenti e i duplicati. Puoi cambiare questa scelta nelle impostazioni.", "“{name}” will no longer appear among suggestions and duplicates. You can change this in the settings.")).replace("{name}", name)
}

/// Whose change journal it is.
pub fn journal_name(locale: Locale, root: &str) -> String {
    localized(
        locale,
        ("Registro modifiche di {root}", "Change journal of {root}"),
    )
    .replace("{root}", root)
}

pub fn journal_help(locale: Locale, journal: ChangeJournal) -> String {
    let size = format_size(locale, journal.limit);
    localized(locale, ("Ora fino a {size}. Se è più grande, il disco si riapre rapidamente anche dopo molte attività.", "Up to {size} now. A larger one keeps this drive quick to open again after much activity.")).replace("{size}", &size)
}

pub fn enlarge_title(locale: Locale, root: &str) -> String {
    localized(
        locale,
        (
            "Ingrandisci il registro modifiche di {root}",
            "Enlarge the change journal of {root}",
        ),
    )
    .replace("{root}", root)
}

/// What the user is asked before the journal of `of` is enlarged to this size.
pub fn enlarge_question(locale: Locale, of: &VolumeJournal, to: u64) -> String {
    let from = of.journal.map_or(0, |journal| journal.limit);
    localized(locale, ("Il registro modifiche di {root} passa da {from} a {to}. Occupa questo spazio poco alla volta, man mano che si riempie; ora sono disponibili {free}. Gigasift non può ridurlo di nuovo.", "The change journal of {root} goes from {from} to {to}. It takes up that space little by little, as it fills; {free} are free now. Gigasift cannot make it smaller again."))
        .replace("{from}", &format_size(locale, from))
        .replace("{to}", &format_size(locale, to))
        .replace("{free}", &format_size(locale, of.free))
        .replace("{root}", &of.root)
}

pub fn enlarged(locale: Locale, root: &str, size: u64) -> String {
    localized(
        locale,
        (
            "Il registro modifiche di {root} può ora crescere fino a {size}.",
            "The change journal of {root} can now grow up to {size}.",
        ),
    )
    .replace("{size}", &format_size(locale, size))
    .replace("{root}", root)
}
