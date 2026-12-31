//! Window labels and date formats.

use unhoard_actions::{
    Action, ItemWarning, NoZip, PlaceKind, Reason, Refusal, Warning as GuardWarning,
};
use unhoard_archive::Reason as ZipReason;
use unhoard_core::scan::Method;

use crate::display::{self, unattributed};
use crate::host::{LocalDateTime, VolumeSkipReason};
use crate::removal::{
    ArchiveProblem, NoArchive, RemovalError, RemovalMode, ReviewRefusal, ReviewRow, ReviewSummary,
    zip_space_needed,
};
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
    Review,
    ReviewBack,
    ReviewMode(RemovalMode),
    ReviewModeChoice,
    ReviewList,
    ReviewPreparing,
    RemovalStage(RemovalMode),
    RemovalCount(u64, u64),
    RemovalStopping,
    RemovalClosing,
    RemovalKeepsChanges,
    ReviewEmpty,
    ReviewError(RemovalError),
    ReviewConfirm(RemovalMode, u64),
    ReviewConfirmPending(RemovalMode),
    ReviewDetails,
    DeleteMenu,
    ZipMenu,
}

pub fn text(locale: Locale, key: TextKey) -> String {
    let (it, en) = match key {
        TextKey::AccessDescending(true) => ("ordine decrescente", "descending order"),
        TextKey::AccessDescending(false) => ("ordine crescente", "ascending order"),
        TextKey::AccessRefreshReady => ("Aggiornamento completato.", "Refresh complete."),
        TextKey::ClearSelection => ("Azzera selezione", "Clear selection"),
        TextKey::Review => ("Rivedi e libera", "Review and free"),
        TextKey::ReviewBack => ("Indietro", "Back"),
        TextKey::ReviewMode(RemovalMode::Recycle) => ("Cestino", "Recycle Bin"),
        TextKey::ReviewMode(RemovalMode::Zip) => ("Zip", "Zip"),
        TextKey::ReviewModeChoice => ("Azione", "Action"),
        TextKey::ReviewList => ("Elementi da rivedere", "Items to review"),
        TextKey::ReviewPreparing => ("Preparazione della lista…", "Preparing the list…"),
        TextKey::ReviewEmpty => (
            "Niente da liberare in questo modo.",
            "Nothing to free this way.",
        ),
        TextKey::RemovalStage(RemovalMode::Recycle) => {
            ("Spostamento nel Cestino", "Moving to the Recycle Bin")
        }
        TextKey::RemovalStage(RemovalMode::Zip) => (
            "Creazione e verifica dello zip",
            "Creating and verifying the zip",
        ),
        TextKey::RemovalCount(done, total) => {
            return match locale {
                Locale::It => format!("{done} di {total} elementi esaminati"),
                Locale::En => format!("{done} of {total} items processed"),
            };
        }
        TextKey::RemovalStopping => ("Interruzione in corso…", "Stopping…"),
        TextKey::RemovalClosing => (
            "Chiusura al termine dell’interruzione…",
            "Closing when the operation stops…",
        ),
        TextKey::RemovalKeepsChanges => (
            "Le modifiche già effettuate restano.",
            "Changes already made will stay in place.",
        ),
        TextKey::ReviewError(RemovalError::SourceChanged) => (
            "Il disco è cambiato dopo l’analisi. Premi Aggiorna.",
            "The drive changed after the scan. Press Refresh.",
        ),
        TextKey::ReviewError(RemovalError::Failed) => (
            "L’azione si è interrotta per un errore. Le modifiche già effettuate restano.",
            "An error stopped the action. Changes already made will stay in place.",
        ),
        TextKey::ReviewError(RemovalError::Unavailable) => (
            "Non è stato possibile preparare l’operazione. Nessun file è stato toccato.",
            "The operation could not be prepared. No file was touched.",
        ),
        TextKey::ReviewError(RemovalError::Cancelled) => (
            "L’operazione è stata annullata.",
            "The operation was cancelled.",
        ),
        TextKey::ReviewConfirm(mode, count) => return review_confirm(locale, mode, count),
        TextKey::ReviewConfirmPending(RemovalMode::Recycle) => {
            ("Sposta nel Cestino", "Move to the Recycle Bin")
        }
        TextKey::ReviewConfirmPending(RemovalMode::Zip) => (
            "Crea zip e sposta gli originali nel Cestino",
            "Create zips and move originals to the Recycle Bin",
        ),
        TextKey::ReviewDetails => ("Barra spaziatrice per i dettagli", "Space bar for details"),
        TextKey::DeleteMenu => ("Elimina…", "Delete…"),
        TextKey::ZipMenu => ("Crea zip…", "Create zip…"),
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

fn localized(locale: Locale, words: (&'static str, &'static str)) -> &'static str {
    match locale {
        Locale::It => words.0,
        Locale::En => words.1,
    }
}

fn review_confirm(locale: Locale, mode: RemovalMode, count: u64) -> String {
    if count == 0 {
        return text(locale, TextKey::ReviewConfirmPending(mode));
    }
    let number = grouped(locale, count);
    match (locale, mode, count) {
        (Locale::It, RemovalMode::Recycle, 1) => "Sposta 1 elemento nel Cestino".into(),
        (Locale::En, RemovalMode::Recycle, 1) => "Move 1 item to the Recycle Bin".into(),
        (Locale::It, RemovalMode::Recycle, _) => format!("Sposta {number} elementi nel Cestino"),
        (Locale::En, RemovalMode::Recycle, _) => format!("Move {number} items to the Recycle Bin"),
        (Locale::It, RemovalMode::Zip, 1) => "Crea 1 zip e sposta l’originale nel Cestino".into(),
        (Locale::En, RemovalMode::Zip, 1) => {
            "Create 1 zip and move the original to the Recycle Bin".into()
        }
        (Locale::It, RemovalMode::Zip, _) => {
            format!("Crea {number} zip e sposta gli originali nel Cestino")
        }
        (Locale::En, RemovalMode::Zip, _) => {
            format!("Create {number} zips and move originals to the Recycle Bin")
        }
    }
}

const ZIP_PERMISSIONS: (&str, &str) = (
    "Lo zip perde proprietari, permessi e attributi di sola lettura o nascosti.",
    "Zip omits ownership, permissions, read-only and hidden attributes.",
);

pub fn review_summary(locale: Locale, mode: RemovalMode, summary: &ReviewSummary) -> Vec<String> {
    let net = format_size(locale, summary.net_space);
    let mut notes = vec![
        match (locale, mode) {
            (Locale::It, RemovalMode::Recycle) => {
                format!("Svuotando il Cestino si liberano circa {net}.")
            }
            (Locale::En, RemovalMode::Recycle) => {
                format!("Emptying the Recycle Bin frees about {net}.")
            }
            (Locale::It, RemovalMode::Zip) => {
                format!("Svuotando il Cestino si liberano circa {net}, tolti gli zip.")
            }
            (Locale::En, RemovalMode::Zip) => {
                format!("Emptying the Recycle Bin frees about {net}, net of the zips.")
            }
        },
        localized(
            locale,
            (
                "Spostare nel Cestino non libera spazio finché non lo svuoti.",
                "Moving items to the Recycle Bin frees no space until you empty it.",
            ),
        )
        .into(),
    ];
    if !summary.all_names {
        notes.push(
            localized(
                locale,
                (
                    "Può essere meno, se i file hanno altri nomi fuori dall’analisi.",
                    "It may be less if files have other names outside the scan.",
                ),
            )
            .into(),
        );
    }
    if summary.shared_groups > 0 {
        notes.push(localized(locale, (
            "Lo spazio dei file con più nomi si libera solo dopo la rimozione di tutti i loro nomi.",
            "Space used by files with several names is freed only after all their names are removed.",
        )).into());
    }
    if mode == RemovalMode::Zip {
        notes.push(localized(locale, ZIP_PERMISSIONS).into());
        for warning in &summary.zip_space_warnings {
            let root = display::printable(&warning.root);
            let needed = format_size(locale, warning.needed);
            let free = format_size(locale, warning.free);
            notes.push(match locale {
                Locale::It => format!("{root} · Spazio insufficiente per gli zip. Servono circa {needed}, liberi {free}."),
                Locale::En => format!("{root} · Not enough space for zips. About {needed} needed, {free} free."),
            });
        }
    }
    notes
}

#[derive(Clone)]
pub struct ReviewRowText {
    pub name: String,
    pub path: String,
    pub action: String,
    pub space: String,
    pub detail: String,
}

impl ReviewRowText {
    pub fn description(&self) -> String {
        [&self.action, &self.space, &self.detail]
            .into_iter()
            .filter(|part| !part.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn review_path(parts: &[Vec<u8>]) -> (String, String) {
    let mut path = String::new();
    let mut name = String::new();
    for part in parts {
        if !path.is_empty() && !path.ends_with(['\\', '/']) {
            path.push(std::path::MAIN_SEPARATOR);
        }
        name = display::display_name(part);
        path.push_str(&name);
    }
    (name, path)
}

pub fn review_row(locale: Locale, row: &ReviewRow) -> ReviewRowText {
    match row {
        ReviewRow::Item { item, zip_estimate } => {
            let (name, path) = review_path(&item.path);
            let mut details: Vec<_> = item
                .warnings
                .iter()
                .map(|&warning| item_warning(locale, warning).to_owned())
                .collect();
            if item.is_directory {
                details.push(
                    localized(
                        locale,
                        (
                            "Cartella intera, contenuto incluso",
                            "Entire folder, including its contents",
                        ),
                    )
                    .into(),
                );
            }
            let space = format_size(locale, item.space);
            let space = match locale {
                Locale::It => format!("Spazio recuperabile stimato {space}"),
                Locale::En => format!("Estimated recoverable space {space}"),
            };
            let action = match item.action {
                Action::Recycle => {
                    localized(locale, ("Sposta nel Cestino", "Move to the Recycle Bin")).into()
                }
                Action::Zip { .. } => {
                    if let Some(Ok(expected)) = zip_estimate {
                        let needed = format_size(locale, zip_space_needed(*expected));
                        let expected = format_size(locale, *expected);
                        details.push(match locale {
                            Locale::It => format!(
                                "Zip stimato {expected}, spazio libero necessario circa {needed}"
                            ),
                            Locale::En => format!(
                                "Estimated zip size {expected}, about {needed} free space needed"
                            ),
                        });
                    } else {
                        details.push(
                            localized(
                                locale,
                                (
                                    "Dimensione dello zip e spazio necessario non stimati",
                                    "Zip size and required space are unknown",
                                ),
                            )
                            .into(),
                        );
                        if let Some(Err(problem)) = zip_estimate {
                            details.push(archive_problem(locale, problem));
                        }
                    }
                    details.push(localized(locale, ZIP_PERMISSIONS).into());
                    details.push(match locale {
                        Locale::It => format!("Destinazione {path}.zip"),
                        Locale::En => format!("Destination {path}.zip"),
                    });
                    details.push(localized(locale, (
                        "Se il Cestino rifiuta gli originali, restano dove sono.",
                        "If the Recycle Bin refuses the originals, they stay where they are.",
                    )).into());
                    localized(
                        locale,
                        (
                            "Crea e verifica lo zip, poi sposta gli originali nel Cestino",
                            "Create and verify the zip, then move originals to the Recycle Bin",
                        ),
                    )
                    .into()
                }
                Action::DeleteForGood => {
                    localized(locale, ("Elimina definitivamente", "Delete permanently")).into()
                }
                Action::DeleteFromBin => localized(
                    locale,
                    ("Elimina dal Cestino", "Delete from the Recycle Bin"),
                )
                .into(),
            };
            ReviewRowText {
                name,
                path,
                action,
                space,
                detail: details.join(" · "),
            }
        }
        ReviewRow::Included { path, in_item } => {
            let (name, path) = review_path(path);
            let (_, parent) = review_path(in_item);
            ReviewRowText {
                name,
                path,
                action: localized(
                    locale,
                    (
                        "Incluso nella voce superiore",
                        "Included in the parent item",
                    ),
                )
                .into(),
                space: localized(
                    locale,
                    (
                        "Spazio conteggiato nella voce superiore",
                        "Space counted in the parent item",
                    ),
                )
                .into(),
                detail: parent,
            }
        }
        ReviewRow::Refused { path, reason } => {
            let (name, path) = path.as_deref().map_or_else(
                || {
                    (
                        localized(locale, ("Elemento senza percorso", "Item without a path"))
                            .into(),
                        String::new(),
                    )
                },
                review_path,
            );
            ReviewRowText {
                name,
                path,
                action: localized(locale, ("Resta dov’è", "Stays where it is")).into(),
                space: localized(
                    locale,
                    ("Nessuno spazio recuperabile", "No space recovered"),
                )
                .into(),
                detail: review_refusal(locale, reason),
            }
        }
    }
}

fn item_warning(locale: Locale, warning: ItemWarning) -> &'static str {
    localized(
        locale,
        match warning {
            ItemWarning::Guard(GuardWarning::InSynced(_)) => (
                "È sincronizzato: lo spostamento lo rimuove anche dal cloud.",
                "It is synced, so moving it away removes it from the cloud too.",
            ),
            ItemWarning::Guard(GuardWarning::HoldsSynced(_)) => (
                "Contiene una cartella sincronizzata. Spostarla la rimuove anche dal cloud.",
                "It contains a synced folder. Moving it away removes it from the cloud too.",
            ),
            ItemWarning::CloudPlaceholder => (
                "Parte del contenuto potrebbe essere solo nel cloud.",
                "Some of its content may be only in the cloud.",
            ),
        },
    )
}

fn place(locale: Locale, kind: PlaceKind) -> &'static str {
    localized(
        locale,
        match kind {
            PlaceKind::Locked => (
                "un file o una cartella di sistema protetta",
                "a protected system file or folder",
            ),
            PlaceKind::RootOnly | PlaceKind::FreeInside => (
                "una cartella che deve restare, anche se il contenuto può essere rimosso",
                "a folder that must stay, though its contents may be removed",
            ),
            PlaceKind::Program => (
                "un programma installato da rimuovere con il suo programma di disinstallazione",
                "an installed program to remove with its uninstaller",
            ),
            PlaceKind::OtherProfile => ("la cartella di un altro utente", "another user’s folder"),
            PlaceKind::OwnData => ("Unhoard o i suoi dati", "Unhoard or its data"),
            PlaceKind::Synced => ("una cartella sincronizzata", "a synced folder"),
            PlaceKind::Free => ("un elemento rimovibile", "an item that may be removed"),
        },
    )
}

fn reason_text(locale: Locale, reason: Reason) -> String {
    let reason = match reason {
        Reason::Guard(Refusal::NotInTree) => (
            "L’elemento non è nell’analisi.",
            "The item is not in the scan.",
        ),
        Reason::Guard(Refusal::Root) => (
            "È l’intera cartella analizzata. Analizza la cartella superiore.",
            "It is the whole scanned folder. Scan the folder above it.",
        ),
        Reason::Guard(Refusal::Unplaced) => (
            "L’analisi non sa dove si trova sul disco.",
            "The scan does not know where it is on disk.",
        ),
        Reason::Guard(Refusal::Protected(found)) => {
            let kind = place(locale, found.kind);
            return match (locale, found.kind) {
                (Locale::It, PlaceKind::RootOnly | PlaceKind::FreeInside) => {
                    format!("L’elemento è {kind}.")
                }
                (Locale::En, PlaceKind::RootOnly | PlaceKind::FreeInside) => {
                    format!("The item is {kind}.")
                }
                (Locale::It, _) => format!("L’elemento è o si trova in {kind}."),
                (Locale::En, _) => format!("The item is, or is inside, {kind}."),
            };
        }
        Reason::Guard(Refusal::Holds(found)) => {
            let kind = place(locale, found.kind);
            return match locale {
                Locale::It => format!("L’elemento contiene {kind}."),
                Locale::En => format!("The item contains {kind}."),
            };
        }
        Reason::Guard(Refusal::ListedTwice) => (
            "Una cartella si è spostata durante l’analisi. Ripeti l’analisi.",
            "A folder moved during the scan. Scan again.",
        ),
        Reason::Conflict => (
            "Sono stati richiesti sia lo spostamento nel Cestino sia lo zip. Scegli un’azione.",
            "Both moving to the Recycle Bin and zipping were requested. Choose one.",
        ),
        Reason::CannotZip(NoZip::NotAFolder) => (
            "Si può creare uno zip solo da una cartella.",
            "You can zip only a folder.",
        ),
        Reason::CannotZip(NoZip::Link) => (
            "È o contiene un collegamento che lo zip non conserverebbe.",
            "It is or contains a link, which a zip would not keep.",
        ),
        Reason::CannotZip(NoZip::SeveralNames) => (
            "Contiene un file con più nomi che lo zip non conserverebbe.",
            "It contains a file with several names, which a zip would not keep.",
        ),
        Reason::CannotZip(NoZip::Cloud) => (
            "Parte del contenuto potrebbe essere solo nel cloud. Scaricalo prima.",
            "Some of its content may be only in the cloud. Download it first.",
        ),
    };
    localized(locale, reason).into()
}

fn review_refusal(locale: Locale, refusal: &ReviewRefusal) -> String {
    let reason = match refusal {
        ReviewRefusal::Plan(reason) => return reason_text(locale, *reason),
        ReviewRefusal::Unopenable => (
            "Il percorso non si può aprire.",
            "The path cannot be opened.",
        ),
        ReviewRefusal::ZipVolume(NoArchive::Network) => (
            "Sul disco di rete non è possibile escludere modifiche durante la creazione dello zip.",
            "On a network drive, changes during zip creation cannot be ruled out.",
        ),
        ReviewRefusal::ZipVolume(NoArchive::NoChangeTime) => (
            "Il disco non registra l’ora dell’ultima modifica dei file. Non è possibile escludere modifiche.",
            "This drive does not record when a file last changed, so changes cannot be ruled out.",
        ),
        ReviewRefusal::ZipExists => (
            "Esiste già un file con il nome dello zip. Spostalo prima.",
            "A file already has the zip’s name. Move it first.",
        ),
        ReviewRefusal::ZipCannotKeep(problem) => return archive_problem(locale, problem),
    };
    localized(locale, reason).into()
}

fn archive_problem(locale: Locale, problem: &ArchiveProblem) -> String {
    let disk = |path: &std::path::Path| display::display_name(path.as_os_str().as_encoded_bytes());
    let (message, path) = match problem {
        ArchiveProblem::Refused(refusals) => {
            let count = grouped(locale, refusals.total());
            let mut message = match (locale, refusals.total()) {
                (Locale::It, 1) => "Lo zip non può conservare 1 elemento.".into(),
                (Locale::En, 1) => "The zip cannot keep 1 item.".into(),
                (Locale::It, _) => format!("Lo zip non può conservare {count} elementi."),
                (Locale::En, _) => format!("The zip cannot keep {count} items."),
            };
            if let Some(first) = refusals.listed().first() {
                let path = disk(&first.path);
                let reason = zip_reason(locale, first.reason);
                message.push_str(&format!(" {path} ({reason})"));
            }
            return message;
        }
        ArchiveProblem::Cancelled => (("Annullato.", "Cancelled."), None),
        ArchiveProblem::InUse(path) => (
            (
                "Un altro programma sta usando un file. Chiudilo e riprova.",
                "Another program is using a file. Close it and try again.",
            ),
            Some(path),
        ),
        ArchiveProblem::Changed(path) => (
            (
                "Un elemento è cambiato durante la preparazione dello zip.",
                "Something changed during zip preparation.",
            ),
            Some(path),
        ),
        ArchiveProblem::NoSpace { needed, free } => {
            let needed = format_size(locale, *needed);
            let free = format_size(locale, *free);
            return match locale {
                Locale::It => format!(
                    "Spazio insufficiente per lo zip. Servono {needed}, disponibili {free}."
                ),
                Locale::En => {
                    format!("Not enough space for the zip. {needed} needed, {free} free.")
                }
            };
        }
        ArchiveProblem::DiskFull => (
            (
                "Il disco è pieno. Libera spazio e riprova.",
                "The disk is full. Free some space and try again.",
            ),
            None,
        ),
        ArchiveProblem::Exists(path) => (
            (
                "Esiste già un file con il nome dello zip. Spostalo prima.",
                "A file already has the zip’s name. Move it first.",
            ),
            Some(path),
        ),
        ArchiveProblem::Corrupt(path) => (
            (
                "Lo zip non ha superato la verifica.",
                "The zip failed verification.",
            ),
            Some(path),
        ),
        ArchiveProblem::Io { path, code, .. } => {
            let path = disk(path);
            let mut message = match locale {
                Locale::It => format!("Impossibile leggere o scrivere {path}."),
                Locale::En => format!("Could not read or write {path}."),
            };
            if let Some(code) = code {
                match locale {
                    Locale::It => message.push_str(&format!(" (Codice {code})")),
                    Locale::En => message.push_str(&format!(" (Code {code})")),
                }
            }
            return message;
        }
    };
    let mut message = localized(locale, message).to_owned();
    if let Some(path) = path {
        message.push(' ');
        message.push_str(&disk(path));
    }
    message
}

fn zip_reason(locale: Locale, reason: ZipReason) -> &'static str {
    localized(
        locale,
        match reason {
            ZipReason::Link => ("un collegamento", "a link"),
            ZipReason::SeveralNames => ("un file con più nomi", "a file with several names"),
            ZipReason::Encrypted => ("elemento cifrato", "encrypted"),
            ZipReason::Cloud => ("solo nel cloud", "only in the cloud"),
            ZipReason::ExtraStreams => (
                "contiene dati nascosti che lo zip perderebbe",
                "holds hidden extra data that a zip would drop",
            ),
            ZipReason::NotUnicode => (
                "il nome non è un testo valido",
                "its name is not valid text",
            ),
            ZipReason::AmbiguousName => (
                "il nome cambierebbe estraendo lo zip",
                "its name would not come out of a zip as it is",
            ),
            ZipReason::Special => (
                "non è un file né una cartella",
                "neither a file nor a folder",
            ),
            ZipReason::NameTooLong => (
                "il percorso è troppo lungo per uno zip",
                "its path is too long for a zip",
            ),
        },
    )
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

pub fn removal_notice(locale: Locale, result: &crate::removal::RemovalResult) -> String {
    let (done, undone) = (result.completed, result.undone);
    let mut notice = match locale {
        Locale::It => format!("Elementi completati: {done}. Elementi non completati: {undone}."),
        Locale::En => format!("Items completed: {done}. Items not completed: {undone}."),
    };
    if result.cancelled {
        notice.push_str(match locale {
            Locale::It => " Operazione annullata. Le modifiche già effettuate restano.",
            Locale::En => " Operation cancelled. Changes already made will stay in place.",
        });
    }
    if result.journal_failed {
        notice.push_str(match locale {
            Locale::It => " Errore nel registro delle operazioni.",
            Locale::En => " The operation journal reported an error.",
        });
    }
    notice
}
