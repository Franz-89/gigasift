//! What the page of the programs says.

use super::{Locale, format_date, format_size, grouped, localized};
use crate::host::LocalDateTime;

/// Those that hold `{name}`, `{why}` or `{date}` are for [`about_program`] and [`program_date`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgramNote {
    /// The name of the page.
    Tab,
    Reading,
    Measuring,
    Failed,
    Again,
    Empty,
    NoMatch,
    LittleUsed(u32),
    Others,
    LastUsed,
    Installed,
    Space,
    NotDetected,
    UsedOn,
    UseNotDetected,
    InstalledOn,
    Declared(u64),
    DeclaredWhy,
    UnknownSpace,
    NoTrace,
    /// For at least how many days it was not used.
    WorthALook(u32),
    StoreApp,
    ComponentWhy,
    Summary {
        count: u32,
        bytes: u64,
    },
    ShowComponents,
    HideComponents,
    OpenFolder,
    Uninstall,
    UninstallNow,
    OpenSettings,
    SettingsFailed,
    OnlySettings,
    AskTitle,
    AskOwn,
    AskSystem,
    WaitOwn,
    WaitSystem,
    StopWaiting,
    Gone,
    StillThere,
    RemovalFailed,
    RemovalUnknown,
    NotStarted,
    Missing,
    Changed,
    NoDesktop,
    Refused,
    NoLog,
    NotLogged,
    Freed(u64),
    LeftBehind,
    LeftNotFound,
    LeftUnknown,
    ShowInReview,
    /// The line among the suggestions, and why, from how many days on.
    LittleUsedLine,
    LittleUsedWhy(u32),
    ShowPrograms,
    ShowInPrograms,
    Close,
}

fn words(locale: Locale, note: ProgramNote) -> &'static str {
    localized(
        locale,
        match note {
            ProgramNote::Tab => ("Programmi", "Programs"),
            ProgramNote::Reading => (
                "Lettura dei programmi installati…",
                "Reading the installed programs…",
            ),
            ProgramNote::Measuring => (
                "Misurazione dello spazio occupato dai programmi…",
                "Measuring the space that programs take…",
            ),
            ProgramNote::Failed => (
                "Impossibile leggere i programmi installati.",
                "The installed programs could not be read.",
            ),
            ProgramNote::Again => ("Riprova", "Try again"),
            ProgramNote::Empty => (
                "Nessun programma installato trovato.",
                "No installed program was found.",
            ),
            ProgramNote::NoMatch => (
                "Nessun programma contiene questo testo nel nome o in quello dell'autore.",
                "No program has this in its name or in that of its publisher.",
            ),
            ProgramNote::LittleUsed(1) => ("Poco usati · 1 programma", "Little used · 1 program"),
            ProgramNote::LittleUsed(_) => {
                ("Poco usati · {n} programmi", "Little used · {n} programs")
            }
            ProgramNote::Others => ("Tutti gli altri", "All the others"),
            ProgramNote::LastUsed => ("Ultimo uso", "Last used"),
            ProgramNote::Installed => ("Installazione", "Installed"),
            ProgramNote::Space => ("Spazio", "Space"),
            ProgramNote::NotDetected => ("non rilevato", "not detected"),
            ProgramNote::UsedOn => ("ultimo uso il {date}", "last used on {date}"),
            ProgramNote::UseNotDetected => ("ultimo uso non rilevato", "last use not detected"),
            ProgramNote::InstalledOn => ("installazione il {date}", "installed on {date}"),
            ProgramNote::Declared(_) => ("{size} dichiarati", "declared {size}"),
            ProgramNote::DeclaredWhy => (
                "Lo spazio è quello dichiarato dal programma: non è stato possibile misurare la sua cartella.",
                "The space is the one that the program declares: its folder could not be measured.",
            ),
            ProgramNote::UnknownSpace => ("sconosciuto", "unknown"),
            ProgramNote::NoTrace => (
                "Windows non conserva tracce dell'uso di questo programma, ma ciò non significa che non sia mai stato usato.",
                "Windows keeps no trace of a use of this program, which does not mean that it was never used.",
            ),
            ProgramNote::WorthALook(_) => (
                "Occupa molto spazio e non viene usato da almeno {days} giorni.",
                "It takes much space and was not used for at least {days} days.",
            ),
            ProgramNote::StoreApp => ("App di Microsoft Store", "Microsoft Store app"),
            ProgramNote::ComponentWhy => (
                "Altri programmi potrebbero averne bisogno: rimuovilo solo se sai che non serve.",
                "Other programs may need it: remove it only if you know that it is not needed.",
            ),
            ProgramNote::Summary { count: 1, .. } => ("1 programma · {size}", "1 program · {size}"),
            ProgramNote::Summary { .. } => ("{n} programmi · {size}", "{n} programs · {size}"),
            ProgramNote::ShowComponents => ("Mostra componenti", "Show components"),
            ProgramNote::HideComponents => ("Nascondi componenti", "Hide components"),
            ProgramNote::OpenFolder => ("Apri cartella", "Open folder"),
            ProgramNote::Uninstall => ("Disinstalla…", "Uninstall…"),
            ProgramNote::UninstallNow => ("Disinstalla", "Uninstall"),
            ProgramNote::OpenSettings => ("Apri Impostazioni di Windows", "Open Windows Settings"),
            ProgramNote::SettingsFailed => (
                "Impossibile aprire le Impostazioni di Windows.",
                "Windows Settings could not be opened.",
            ),
            ProgramNote::OnlySettings => (
                "Non è chiaro come avviare il programma di disinstallazione, quindi la rimozione è possibile solo dalle Impostazioni di Windows.",
                "How to start its uninstaller is not clear, so it can only be removed from Windows Settings.",
            ),
            ProgramNote::AskTitle => ("Disinstallare {name}?", "Uninstall {name}?"),
            ProgramNote::AskOwn => (
                "Si apre il relativo programma di disinstallazione, che ti chiederà le informazioni necessarie. Prima salva il tuo lavoro: alcuni programmi di disinstallazione chiudono altri programmi o riavviano il PC.",
                "Its own uninstaller opens, and asks what it needs. Save your work first: some uninstallers close other programs or restart the PC.",
            ),
            ProgramNote::AskSystem => (
                "Windows rimuove l'app e i suoi dati solo per il tuo utente, senza chiedere altre conferme.",
                "Windows removes the app with its data, for your user only. It does not ask again.",
            ),
            ProgramNote::WaitOwn => (
                "In attesa del programma di disinstallazione di {name}. Puoi continuare a usare Gigasift, ma nel frattempo non puoi rimuovere altro.",
                "Waiting for the uninstaller of {name}. You can go on using Gigasift, but nothing else can be removed meanwhile.",
            ),
            ProgramNote::WaitSystem => (
                "Windows sta rimuovendo {name}.",
                "Windows is removing {name}.",
            ),
            ProgramNote::StopWaiting => ("Interrompi attesa", "Stop waiting"),
            ProgramNote::Gone => (
                "Disinstallazione di {name} completata.",
                "{name} was uninstalled.",
            ),
            ProgramNote::StillThere => (
                "{name} è ancora presente. Se il relativo programma di disinstallazione è ancora aperto, può proseguire da solo.",
                "{name} is still installed. If its uninstaller is still open, it can go on by itself.",
            ),
            ProgramNote::RemovalFailed => (
                "Impossibile rimuovere {name}: {why}",
                "{name} could not be removed: {why}",
            ),
            ProgramNote::RemovalUnknown => (
                "Impossibile verificare se {name} è ancora presente.",
                "Whether {name} is still installed could not be checked.",
            ),
            ProgramNote::NotStarted => (
                "Il programma di disinstallazione di {name} non è stato avviato: {why}",
                "The uninstaller of {name} was not started: {why}",
            ),
            ProgramNote::Missing => ("non è più presente.", "it is not installed any more."),
            ProgramNote::Changed => (
                "il programma è cambiato da quando è stato elencato. Riprova con l'elenco aggiornato.",
                "the program has changed since it was listed. Try again with the updated list.",
            ),
            ProgramNote::NoDesktop => (
                "il desktop di Windows non è in esecuzione.",
                "the Windows desktop is not running.",
            ),
            ProgramNote::Refused => (
                "Windows non consente la rimozione.",
                "Windows does not let it be removed.",
            ),
            ProgramNote::NoLog => (
                "Non è stato avviato nulla perché non è stato possibile scrivere nel registro delle operazioni: {why}",
                "Nothing was started, as the log of operations could not be written: {why}",
            ),
            ProgramNote::NotLogged => (
                "Impossibile scrivere l'esito nel registro delle operazioni: {why}",
                "How it ended could not be written in the log of operations: {why}",
            ),
            ProgramNote::Freed(_) => ("Ha liberato {size}.", "It freed {size}."),
            ProgramNote::LeftNotFound => (
                "Nessuna di queste cartelle è stata trovata nell'ultima scansione.",
                "None of these folders was found in the latest scan.",
            ),
            ProgramNote::LeftBehind => (
                "Sono rimaste queste cartelle, che nessun altro programma usa:",
                "It left these folders, which no other program uses:",
            ),
            ProgramNote::LeftUnknown => (
                "Impossibile verificare se sono rimaste delle cartelle.",
                "Whether it left folders behind could not be checked.",
            ),
            ProgramNote::LittleUsedLine => ("Programmi poco usati", "Little-used programs"),
            ProgramNote::LittleUsedWhy(_) => (
                "Programmi di grandi dimensioni non usati da almeno {days} giorni. Vengono rimossi con i propri programmi di disinstallazione, quindi non sono inclusi nei totali qui.",
                "Large programs that were not used for at least {days} days. They are removed with their own uninstallers, so they are not in the totals here.",
            ),
            ProgramNote::ShowPrograms => ("Mostra programmi", "Show programs"),
            ProgramNote::ShowInPrograms => ("Mostra in Programmi", "Show in Programs"),
            ProgramNote::ShowInReview => ("Esamina i residui", "Review what it left"),
            ProgramNote::Close => ("Chiudi", "Close"),
        },
    )
}

pub(super) fn program_note(locale: Locale, note: ProgramNote) -> String {
    let words = words(locale, note);
    match note {
        ProgramNote::LittleUsed(count) => words.replace("{n}", &grouped(locale, count.into())),
        ProgramNote::Summary { count, bytes } => words
            .replace("{n}", &grouped(locale, count.into()))
            .replace("{size}", &format_size(locale, bytes)),
        ProgramNote::WorthALook(days) | ProgramNote::LittleUsedWhy(days) => {
            words.replace("{days}", &days.to_string())
        }
        ProgramNote::Declared(bytes) | ProgramNote::Freed(bytes) => {
            words.replace("{size}", &format_size(locale, bytes))
        }
        _ => words.to_owned(),
    }
}

/// What is said of one program, and why if the text tells it.
pub fn about_program(locale: Locale, note: ProgramNote, name: &str, why: &str) -> String {
    let words = words(locale, note);
    // The name comes last, as it can hold anything.
    words.replace("{why}", why).replace("{name}", name)
}

/// A day alone, or in the words of `note`.
pub fn program_date(locale: Locale, note: Option<ProgramNote>, day: LocalDateTime) -> String {
    let date = format_date(locale, Some(day));
    // Of these dates the time of the day is often not known.
    let day = date.split(' ').next().unwrap_or_default();
    note.map_or_else(
        || day.to_owned(),
        |note| words(locale, note).replace("{date}", day),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_names_and_dates_are_filled_in() {
        let it = |note| program_note(Locale::It, note);
        assert_eq!(it(ProgramNote::LittleUsed(1)), "Poco usati · 1 programma");
        assert_eq!(
            it(ProgramNote::Summary {
                count: 1200,
                bytes: 3 << 29
            }),
            "1.200 programmi · 1,5 GiB"
        );
        let asked = about_program(Locale::En, ProgramNote::AskTitle, "Kite {why}", "");
        assert_eq!(asked, "Uninstall Kite {why}?");
        let day = LocalDateTime {
            year: 2026,
            month: 3,
            day: 2,
            hour: 23,
            minute: 5,
        };
        assert_eq!(program_date(Locale::It, None, day), "02/03/2026");
        let used = program_date(Locale::It, Some(ProgramNote::UsedOn), day);
        assert_eq!(used, "ultimo uso il 02/03/2026");
    }
}
