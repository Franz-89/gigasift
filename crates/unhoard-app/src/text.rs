//! Window labels and date formats.

use unhoard_core::scan::Method;

use crate::display::{self, unattributed};
use crate::host::{LocalDateTime, VolumeSkipReason};
use crate::selection::SelectionSummary;
use crate::session::{Phase, Problem, SearchState, Warning};

const MISSING: &str = "—";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Locale {
    It,
    En,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextKey {
    AppName,
    StartupFailed,
    Volumes,
    ChooseVolume,
    ChooseFolder,
    RestartAsAdmin,
    RestartAsAdminHelp,
    DiskFolderRequired,
    OpenInExplorer,
    CopyPath,
    OpenInExplorerFailed,
    CopyPathFailed,
    UnattributedHelp,
    UnreadableHelp,
    ListingVolumes,
    NoVolumes,
    Refresh,
    Cancel,
    ScanAgain,
    FreeSpace(u64),
    Items(u64),
    Unreadable(u64),
    LastScan(Option<LocalDateTime>),
    PreviousRows,
    LoadingRows,
    NoRows,
    Searching,
    Folders,
    Search,
    SearchStatus(SearchState),
    SearchLimited,
    Name,
    Allocated,
    Share,
    Files,
    Modified,
    Phase(Phase),
    Method(Method),
    SkippedVolume(VolumeSkipReason),
    Fallback(Problem),
    Problem(Problem),
    NoScanToShow,
    NoScanHeading,
    Warning(Warning),
    AccessDescending(bool),
    AccessRefreshReady,
    ClearSelection,
    SelectionCleared,
    SelectedItems(u64),
}

pub fn text(locale: Locale, key: TextKey) -> String {
    let (it, en) = match key {
        TextKey::AccessDescending(true) => ("ordine decrescente", "descending order"),
        TextKey::AccessDescending(false) => ("ordine crescente", "ascending order"),
        TextKey::AccessRefreshReady => ("Aggiornamento completato.", "Refresh complete."),
        TextKey::ClearSelection => ("Azzera selezione", "Clear selection"),
        TextKey::SelectionCleared => ("Selezione azzerata.", "Selection cleared."),
        TextKey::SelectedItems(count) => {
            let count_text = grouped(locale, count);
            return match (locale, count) {
                (Locale::It, 1) => "1 elemento selezionato".into(),
                (Locale::En, 1) => "1 item selected".into(),
                (Locale::It, _) => format!("{count_text} elementi selezionati"),
                (Locale::En, _) => format!("{count_text} items selected"),
            };
        }
        TextKey::AppName => ("Unhoard", "Unhoard"),
        TextKey::StartupFailed => (
            "La finestra si è interrotta. Riapri Unhoard.",
            "The window stopped. Reopen Unhoard.",
        ),
        TextKey::Volumes => ("Dischi", "Drives"),
        TextKey::ChooseVolume => ("Scegli un disco.", "Choose a drive."),
        TextKey::ChooseFolder => ("Scegli cartella…", "Choose folder…"),
        TextKey::RestartAsAdmin => ("Riavvia come amministratore", "Restart as administrator"),
        TextKey::RestartAsAdminHelp => (
            "Rende l’analisi molto più rapida.",
            "Makes scans much faster.",
        ),
        TextKey::DiskFolderRequired => (
            "Scegli una cartella su un disco.",
            "Choose a folder on a drive.",
        ),
        TextKey::OpenInExplorer => ("Apri in Esplora file", "Open in File Explorer"),
        TextKey::CopyPath => ("Copia percorso", "Copy path"),
        TextKey::OpenInExplorerFailed => (
            "Esplora file non ha potuto mostrare questo elemento.",
            "File Explorer could not show this item.",
        ),
        TextKey::CopyPathFailed => (
            "Non è stato possibile copiare il percorso.",
            "Could not copy the path.",
        ),
        TextKey::UnattributedHelp => (
            "È la differenza tra lo spazio usato sul disco e lo spazio attribuito ai file dall’analisi.",
            "This is the difference between the space used on the drive and the space the scan attributed to files.",
        ),
        TextKey::UnreadableHelp => (
            "Sono gli elementi che Unhoard non ha potuto leggere durante l’analisi.",
            "These are the items Unhoard could not read during the scan.",
        ),
        TextKey::ListingVolumes => ("Ricerca dei dischi…", "Looking for drives…"),
        TextKey::NoVolumes => (
            "Nessun disco trovato. Collega un disco e premi Aggiorna.",
            "No drives found. Connect a drive and press Refresh.",
        ),
        TextKey::Refresh => ("Aggiorna", "Refresh"),
        TextKey::Cancel => ("Annulla", "Cancel"),
        TextKey::ScanAgain => ("Avvia analisi", "Start scan"),
        TextKey::FreeSpace(free) => {
            let free = format_size(locale, free);
            return match locale {
                Locale::It => format!("Liberi: {free}"),
                Locale::En => format!("Free: {free}"),
            };
        }
        TextKey::Items(count) => {
            let count = grouped(locale, count);
            return match locale {
                Locale::It => format!("Elementi: {count}"),
                Locale::En => format!("Items: {count}"),
            };
        }
        TextKey::Unreadable(count) => {
            let count = grouped(locale, count);
            return match locale {
                Locale::It => format!("Non leggibili: {count}"),
                Locale::En => format!("Unreadable: {count}"),
            };
        }
        TextKey::LastScan(date) => {
            let date = format_date(locale, date);
            return match locale {
                Locale::It => format!("Ultima analisi: {date}"),
                Locale::En => format!("Last scan: {date}"),
            };
        }
        TextKey::PreviousRows => (
            "Righe dell’analisi precedente",
            "Rows from the previous scan",
        ),
        TextKey::LoadingRows => ("Caricamento delle righe…", "Loading rows…"),
        TextKey::NoRows => ("Nessun elemento.", "No items."),
        TextKey::Searching => ("Ricerca in corso…", "Searching…"),
        TextKey::Folders => ("Cartelle", "Folders"),
        TextKey::Search => ("Cerca", "Search"),
        TextKey::SearchStatus(state) => return search_status(locale, state),
        TextKey::SearchLimited => (
            "Primi 10.000 nell’ordine scelto",
            "First 10,000 in the chosen order",
        ),
        TextKey::Name => ("Nome", "Name"),
        TextKey::Allocated => ("Spazio su disco", "Size on disk"),
        TextKey::Share => ("% del totale", "% of total"),
        TextKey::Files => ("File", "Files"),
        TextKey::Modified => ("Modificato", "Modified"),
        TextKey::Phase(Phase::Choose) => (
            "Scegli un disco o una cartella.",
            "Choose a drive or folder.",
        ),
        TextKey::Phase(Phase::Scanning) => ("Analisi in corso…", "Scanning…"),
        TextKey::Phase(Phase::Refreshing) => ("Aggiornamento in corso…", "Refreshing…"),
        TextKey::Phase(Phase::Ready) => ("Analisi pronta.", "Scan ready."),
        TextKey::Phase(Phase::Saving) => ("Salvataggio in corso…", "Saving…"),
        TextKey::Phase(Phase::Error) => ("L’operazione si è interrotta.", "The operation stopped."),
        TextKey::Method(Method::FileIndex) => ("Analisi rapida", "Quick scan"),
        TextKey::Method(Method::Walk) => ("Analisi cartella per cartella", "Folder-by-folder scan"),
        TextKey::SkippedVolume(VolumeSkipReason::Locked) => (
            "Il disco è bloccato. Sbloccalo e riprova.",
            "The drive is locked. Unlock it and try again.",
        ),
        TextKey::SkippedVolume(VolumeSkipReason::NotResponding) => (
            "Il disco non risponde. Controlla che sia collegato e riprova.",
            "The drive is not responding. Check its connection and try again.",
        ),
        TextKey::SkippedVolume(VolumeSkipReason::Unreadable) => (
            "Impossibile leggere il disco. Controlla il collegamento e riprova.",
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
            "Il disco o la cartella non è disponibile. Scegli un’altra posizione.",
            "The drive or folder is unavailable. Choose another one.",
        ),
        TextKey::Problem(Problem::VolumeChanged) => (
            "Il disco è cambiato. Selezionalo di nuovo.",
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
            "Impossibile analizzare questa posizione. Scegli un altro disco o cartella.",
            "This location cannot be scanned. Choose another drive or folder.",
        ),
        TextKey::Problem(Problem::ReadFailed) => (
            "La lettura si è interrotta. Controlla il disco e riprova.",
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
            "Non c’è nessuna analisi da mostrare.",
            "There is no scan to show.",
        ),
        TextKey::NoScanHeading => ("Nessuna analisi da mostrare", "No scan to show"),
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

pub(crate) fn grouped(locale: Locale, value: u64) -> String {
    let digits = value.to_string();
    let separator = match locale {
        Locale::It => '.',
        Locale::En => ',',
    };
    let mut formatted = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(separator);
        }
        formatted.push(digit);
    }
    formatted
}

pub fn format_size(locale: Locale, bytes: u64) -> String {
    let mut formatted = display::size(bytes);
    if locale == Locale::It
        && let Some(decimal) = formatted.find('.')
    {
        formatted.replace_range(decimal..decimal + 1, ",");
    }
    formatted
}

pub fn selection_status(locale: Locale, selection: SelectionSummary, total: u64) -> String {
    let count = text(locale, TextKey::SelectedItems(selection.count));
    let selected = format_size(locale, selection.allocated);
    let total = format_size(locale, total);
    let mut label = match locale {
        Locale::It => format!("{count} · {selected} su {total} analizzati"),
        Locale::En => format!("{count} · {selected} of {total} scanned"),
    };
    if let Some(share) = selection.share {
        label.push_str(&format!(
            " ({})",
            format_share(locale, Some(share), selection.allocated)
        ));
    }
    label
}

pub(crate) fn covered_selection(locale: Locale, folder: &str) -> String {
    match locale {
        Locale::It => format!(
            "Incluso in {folder}. Togli la spunta a {folder} per scegliere le singole voci."
        ),
        Locale::En => format!("Included in {folder}. Uncheck {folder} to select individual items."),
    }
}

fn used_space(locale: Locale, used: u64) -> String {
    let used = format_size(locale, used);
    match locale {
        Locale::It => format!("Usati: {used}"),
        Locale::En => format!("Used: {used}"),
    }
}

pub fn volume_sizes(locale: Locale, total: u64, free: u64) -> [String; 2] {
    [
        format_size(locale, total),
        used_space(locale, total.saturating_sub(free)),
    ]
}

pub fn volume_fill(total: u64, free: u64) -> Option<u16> {
    crate::share_of(total.saturating_sub(free), total)
}

pub fn space_status(locale: Locale, used: u64, allocated: u64) -> [String; 2] {
    let gap = unattributed(used, allocated);
    let sign = if gap < 0 { '−' } else { '+' };
    let gap = format_size(locale, gap.unsigned_abs() as u64);
    [
        used_space(locale, used),
        match locale {
            Locale::It => format!("Spazio non attribuito: {sign}{gap}"),
            Locale::En => format!("Unattributed space: {sign}{gap}"),
        },
    ]
}

fn search_status(locale: Locale, state: SearchState) -> String {
    let found = grouped(locale, state.found);
    let mut message = match locale {
        Locale::It => format!("Trovati: {found}"),
        Locale::En => format!("Found: {found}"),
    };
    if state.running {
        message.push_str(" · ");
        message.push_str(&text(locale, TextKey::Searching));
    }
    if state.limited {
        message.push_str(" · ");
        message.push_str(&text(locale, TextKey::SearchLimited));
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

pub(crate) fn format_share(locale: Locale, share: Option<u16>, allocated: u64) -> String {
    let Some(share) = share else {
        return MISSING.to_owned();
    };
    let decimal = match locale {
        Locale::It => ',',
        Locale::En => '.',
    };
    if share == 0 && allocated > 0 {
        return format!("<0{decimal}01%");
    }
    format!("{}{decimal}{:02}%", share / 100, share % 100)
}
