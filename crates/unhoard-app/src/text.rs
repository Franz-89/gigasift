//! Window labels and date formats.

use unhoard_core::scan::{FullScanReason, Method};

use crate::host::{LocalDateTime, VolumeSkipReason};
use crate::session::{Phase, Problem, SearchState, Warning};

const MISSING: &str = "—";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Locale {
    It,
    En,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextKey {
    Folders,
    Search,
    SearchStatus(SearchState),
    Name,
    Allocated,
    Share,
    Files,
    Modified,
    Phase(Phase),
    Method(Method),
    FullScan(FullScanReason),
    SkippedVolume(VolumeSkipReason),
    Fallback(Problem),
    Problem(Problem),
    NoScanToShow,
    Warning(Warning),
}

pub fn text(locale: Locale, key: TextKey) -> String {
    let (it, en) = match key {
        TextKey::Folders => ("Cartelle", "Folders"),
        TextKey::Search => ("Cerca", "Search"),
        TextKey::SearchStatus(state) => return search_status(locale, state),
        TextKey::Name => ("Nome", "Name"),
        TextKey::Allocated => ("Spazio su disco", "Size on disk"),
        TextKey::Share => ("%", "%"),
        TextKey::Files => ("File", "Files"),
        TextKey::Modified => ("Modificato", "Modified"),
        TextKey::Phase(Phase::Choose) => (
            "Scegli un volume o una cartella.",
            "Choose a drive or folder.",
        ),
        TextKey::Phase(Phase::Scanning) => ("Analisi in corso…", "Scanning…"),
        TextKey::Phase(Phase::Refreshing) => ("Aggiornamento in corso…", "Refreshing…"),
        TextKey::Phase(Phase::Ready) => ("Analisi pronta.", "Scan ready."),
        TextKey::Phase(Phase::Saving) => ("Salvataggio in corso…", "Saving…"),
        TextKey::Phase(Phase::Error) => ("L’operazione si è interrotta.", "The operation stopped."),
        TextKey::Method(Method::FileIndex) => ("Analisi rapida", "Quick scan"),
        TextKey::Method(Method::Walk) => ("Analisi cartella per cartella", "Folder-by-folder scan"),
        TextKey::FullScan(FullScanReason::NoSnapshot) => (
            "È la prima analisi di questo volume.",
            "This is the first scan of this drive.",
        ),
        TextKey::FullScan(FullScanReason::SnapshotUnusable) => (
            "La copia salvata non si apre. Rifacciamo l’analisi.",
            "The saved scan could not be opened. Scanning again.",
        ),
        TextKey::FullScan(FullScanReason::VolumeChanged) => (
            "Il volume è cambiato. Rifacciamo l’analisi.",
            "The drive changed. Scanning again.",
        ),
        TextKey::FullScan(FullScanReason::HistoryLost) => (
            "Manca l’elenco delle modifiche. Rifacciamo l’analisi.",
            "The list of changes is missing. Scanning again.",
        ),
        TextKey::FullScan(FullScanReason::TooManyChanges) => (
            "Ci sono molte modifiche. Rifacciamo l’analisi.",
            "Many files changed. Scanning again.",
        ),
        TextKey::FullScan(FullScanReason::Requested) => {
            ("Analisi completa richiesta.", "A full scan was requested.")
        }
        TextKey::FullScan(FullScanReason::NotSupported) => (
            "Questo volume richiede un’analisi completa.",
            "This drive needs a full scan.",
        ),
        TextKey::SkippedVolume(VolumeSkipReason::Locked) => (
            "Il volume è bloccato. Sbloccalo e riprova.",
            "The drive is locked. Unlock it and try again.",
        ),
        TextKey::SkippedVolume(VolumeSkipReason::NotResponding) => (
            "Il volume non risponde. Controlla che sia collegato e riprova.",
            "The drive is not responding. Check its connection and try again.",
        ),
        TextKey::SkippedVolume(VolumeSkipReason::Unreadable) => (
            "Impossibile leggere il volume. Controlla il collegamento e riprova.",
            "The drive could not be read. Check its connection and try again.",
        ),
        TextKey::Fallback(Problem::AccessDenied) => (
            "L’analisi rapida richiede più permessi. L’analisi continua per cartelle.",
            "The quick scan needs more permissions. The scan will continue folder by folder.",
        ),
        TextKey::Fallback(_) => (
            "L’analisi rapida non è riuscita. L’analisi continua per cartelle.",
            "The quick scan could not finish. The scan will continue folder by folder.",
        ),
        TextKey::Problem(Problem::NotFound) => (
            "Il volume o la cartella non è disponibile. Scegline un altro.",
            "The drive or folder is unavailable. Choose another one.",
        ),
        TextKey::Problem(Problem::VolumeChanged) => (
            "Il volume è cambiato. Selezionalo di nuovo.",
            "The drive changed. Select it again.",
        ),
        TextKey::Problem(Problem::InvalidPath) => (
            "Impossibile aprire questa cartella. Scegline un’altra.",
            "This folder could not be opened. Choose another one.",
        ),
        TextKey::Problem(Problem::AccessDenied) => (
            "Accesso negato. Controlla i permessi o scegli un’altra cartella.",
            "Access was denied. Check permissions or choose another folder.",
        ),
        TextKey::Problem(Problem::Unsupported) => (
            "Impossibile analizzare questa posizione. Scegli un altro volume o cartella.",
            "This location cannot be scanned. Choose another drive or folder.",
        ),
        TextKey::Problem(Problem::ReadFailed) => (
            "La lettura si è interrotta. Controlla il volume e riprova.",
            "Reading stopped. Check the drive and try again.",
        ),
        TextKey::Problem(Problem::RescanRequired) => (
            "L’analisi precedente non è più disponibile. Avviane una nuova.",
            "The previous scan is no longer available. Start a new scan.",
        ),
        TextKey::Problem(Problem::WorkerStopped) => (
            "L’app ha interrotto l’analisi. Chiudi e riapri la finestra.",
            "The app stopped the scan. Close and reopen the window.",
        ),
        TextKey::NoScanToShow => (
            "Non c’è nulla da mostrare. Puoi avviare una nuova analisi.",
            "There’s nothing to show. You can start a new scan.",
        ),
        TextKey::Warning(Warning::SaveFailed) => (
            "Impossibile salvare l’analisi. Il prossimo aggiornamento riproverà.",
            "The scan could not be saved. The next refresh will try again.",
        ),
    };
    match locale {
        Locale::It => it,
        Locale::En => en,
    }
    .to_owned()
}

fn search_status(locale: Locale, state: SearchState) -> String {
    let found = state.found;
    let mut message = match locale {
        Locale::It => format!("Trovati {found}"),
        Locale::En => format!("Found {found}"),
    };
    if state.running {
        message.push_str(match locale {
            Locale::It => " · Ricerca in corso…",
            Locale::En => " · Searching…",
        });
    }
    if state.limited {
        message.push_str(match locale {
            Locale::It => " · Primi 10.000 nell’ordine scelto",
            Locale::En => " · First 10,000 in the chosen order",
        });
    }
    message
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
