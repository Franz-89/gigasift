//! What the page of the duplicates says.

use gigasift_dupes::{KeepReason, Kind};

use super::{Locale, format_size, grouped, localized};
use crate::duplicates::{Blocked, FindStep};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DupeNote {
    /// The name of the page.
    Tab,
    /// From how many bytes on.
    Ask(u64),
    FindAll,
    Step(FindStep),
    Stopped {
        kept: bool,
    },
    Failed,
    Empty(u64),
    NothingSearched,
    FolderIgnored,
    IgnoredLeftOut,
    Summary {
        groups: u64,
        recoverable: u64,
    },
    DataOfPrograms,
    InternalsLeftOut,
    NotKept,
    Unread(u64),
    AtMost,
    Copies(u64),
    Same(Kind, u64),
    Stays,
    SelectOthers,
    ClearCopies,
    NewSearch,
    ToResults,
    Blocked(Blocked),
    How,
    Keep(KeepReason),
    Preview,
    Folder,
    File,
}

pub(super) fn dupe_note(locale: Locale, note: DupeNote) -> String {
    let words = match note {
        DupeNote::Tab => ("Duplicati", "Duplicates"),
        DupeNote::Ask(_) => (
            "Cerca file e cartelle con lo stesso contenuto, di almeno {size}, leggendoli: potrebbero volerci alcuni minuti. I file di Windows e dei programmi installati non vengono toccati. Nulla viene selezionato automaticamente.",
            "Finds files and folders with the same content, of {size} or more, by reading them: it can take some minutes. Files of Windows and of installed programs are left alone. Nothing is selected by itself.",
        ),
        DupeNote::FindAll => ("Cerca duplicati", "Find duplicates"),
        DupeNote::Step(FindStep { of: 0, .. }) => (
            "Confronto di dimensioni e cartelle…",
            "Comparing sizes and folders…",
        ),
        DupeNote::Step(_) => (
            "Lettura del contenuto dei file: {done} su un massimo di {of}.",
            "Reading the content of the files: {done} of {of} at most.",
        ),
        DupeNote::Stopped { kept: false } => {
            ("La ricerca è stata interrotta.", "The search was stopped.")
        }
        DupeNote::Stopped { kept: true } => (
            "La ricerca è stata interrotta. I dati letti sono stati conservati, così la prossima ricerca sarà più veloce.",
            "The search was stopped. What it read is kept, so the next one will be faster.",
        ),
        DupeNote::Failed => (
            "La ricerca dei duplicati non è riuscita.",
            "The search for duplicates failed.",
        ),
        DupeNote::Empty(_) => (
            "Nessun duplicato di almeno {size}.",
            "No duplicates of {size} or more.",
        ),
        DupeNote::NothingSearched => (
            "Questa cartella contiene solo file di Windows o dei programmi installati, che non vengono toccati.",
            "This folder holds only files of Windows or of installed programs, and those are left alone.",
        ),
        DupeNote::FolderIgnored => (
            "Hai scelto di ignorare questa cartella, quindi non è stata cercata al suo interno.",
            "You chose to ignore this folder, so nothing was searched here.",
        ),
        DupeNote::IgnoredLeftOut => (
            "Ciò che hai scelto di ignorare è stato escluso.",
            "What you chose to ignore was left out.",
        ),
        DupeNote::Summary { groups: 1, .. } => (
            "1 gruppo di duplicati: puoi liberare fino a {size}.",
            "1 group of duplicates: up to {size} can be freed.",
        ),
        DupeNote::Summary { .. } => (
            "{count} gruppi di duplicati: puoi liberare fino a {size}.",
            "{count} groups of duplicates: up to {size} can be freed.",
        ),
        DupeNote::DataOfPrograms => (
            "I programmi conservano i loro dati in questa cartella: una copia qui potrebbe essere necessaria.",
            "Programs keep their data in this folder: a copy here may be needed.",
        ),
        DupeNote::InternalsLeftOut => (
            "Le copie che gli strumenti di sviluppo conservano all’interno dei progetti sono state escluse.",
            "Copies that development tools keep inside projects were left out.",
        ),
        DupeNote::NotKept => (
            "Non è stato possibile salvare i dati letti: la prossima ricerca li leggerà di nuovo.",
            "What was read could not be saved: the next search will read it again.",
        ),
        DupeNote::Unread(1) => ("Impossibile leggere 1 file.", "1 file could not be read."),
        DupeNote::Unread(_) => (
            "Impossibile leggere {count} file.",
            "{count} files could not be read.",
        ),
        DupeNote::AtMost => (
            "Alcuni file potrebbero avere altri nomi che la scansione non ha rilevato: lo spazio liberato potrebbe essere inferiore.",
            "Some files may have other names that the scan did not see: less space may be freed.",
        ),
        DupeNote::Copies(_) => ("{count} copie", "{count} copies"),
        DupeNote::Same(Kind::Files, _) => (
            "File identici di {size} ciascuno",
            "Identical files of {size} each",
        ),
        DupeNote::Same(Kind::Folders, _) => (
            "Cartelle identiche di {size} ciascuna",
            "Identical folders of {size} each",
        ),
        DupeNote::Stays => ("Proposta da conservare", "Proposed to keep"),
        DupeNote::SelectOthers => ("Seleziona le altre copie", "Select the other copies"),
        DupeNote::ClearCopies => ("Deseleziona le copie", "Deselect the copies"),
        DupeNote::NewSearch => ("Nuova ricerca", "New search"),
        DupeNote::ToResults => ("Torna ai risultati", "Back to the results"),
        DupeNote::Blocked(Blocked::LastCopy) => (
            "Questa è l’ultima copia rimasta: deselezionane un’altra per selezionare questa.",
            "This is the last copy left: deselect another one to select this.",
        ),
        DupeNote::Blocked(Blocked::OtherGroup) => (
            "Si sovrappone a copie selezionate in un altro gruppo. Elimina prima quelle copie, poi ripeti la ricerca.",
            "It overlaps with copies selected in another group. Delete those first, then search again.",
        ),
        DupeNote::How => (
            "Seleziona le copie che non ti servono: verranno spostate nel Cestino. Prima di essere spostata, ogni copia viene confrontata di nuovo con una copia da conservare. Almeno una copia viene sempre conservata.",
            "Select the copies you do not need: they go to the Recycle Bin. Before each one is moved it is compared again with a copy that stays, and one copy always stays.",
        ),
        DupeNote::Keep(KeepReason::InsideKept) => (
            "Proposta da conservare perché si trova in una cartella già destinata alla conservazione.",
            "Proposed to keep because it is inside a folder that is already being kept.",
        ),
        DupeNote::Keep(KeepReason::SeveralNames) => (
            "Proposta da conservare perché ha altri nomi, quindi eliminarla non libererebbe spazio.",
            "Proposed to keep because it has other names, so deleting it would free nothing.",
        ),
        DupeNote::Keep(KeepReason::OutsideTransient) => (
            "Proposta da conservare perché non si trova in una cartella di passaggio, come Download.",
            "Proposed to keep because it is not in a folder for passing files, such as Downloads.",
        ),
        DupeNote::Keep(KeepReason::Oldest) => (
            "Proposta da conservare perché è quella che non viene modificata da più tempo.",
            "Proposed to keep because it has gone unchanged the longest.",
        ),
        DupeNote::Keep(KeepReason::ShortestPath) => (
            "Proposta da conservare perché ha il percorso più semplice.",
            "Proposed to keep because its path is the simplest.",
        ),
        DupeNote::Preview => ("Anteprima", "Preview"),
        DupeNote::Folder => ("Cartella", "Folder"),
        DupeNote::File => ("File", "File"),
    };
    let text = localized(locale, words);
    let size = |bytes| format_size(locale, bytes);
    match note {
        DupeNote::Step(step) => text
            .replace("{done}", &size(step.bytes))
            .replace("{of}", &size(step.of)),
        DupeNote::Summary {
            groups,
            recoverable,
        } => text
            .replace("{count}", &grouped(locale, groups))
            .replace("{size}", &size(recoverable)),
        DupeNote::Unread(count) | DupeNote::Copies(count) => {
            text.replace("{count}", &grouped(locale, count))
        }
        DupeNote::Ask(bytes) | DupeNote::Empty(bytes) | DupeNote::Same(_, bytes) => {
            text.replace("{size}", &size(bytes))
        }
        _ => text.to_owned(),
    }
}

/// The button that looks for duplicates in one folder alone.
pub fn find_in(locale: Locale, name: &str) -> String {
    localized(locale, ("Solo in “{name}”", "Only in “{name}”")).replace("{name}", name)
}

/// When a copy was last changed, if that is known.
pub fn changed_on(locale: Locale, date: &str) -> Option<String> {
    let words = ("Ultima modifica: {date}", "Last changed: {date}");
    (!date.is_empty()).then(|| localized(locale, words).replace("{date}", date))
}
