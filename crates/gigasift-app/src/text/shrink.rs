//! What is said of files compressed where they are.

use gigasift_actions::{Left, LeftFiles, PlaceKind, Refusal, Unfit, Way};

use super::{Locale, format_size, grouped, localized};
use crate::shrink::{Halt, Offer, ShrinkError, Shrinking, Shrunk, Stage};

/// More would take the place of everything else.
const MOST_PATHS: usize = 5;

/// What the buttons and the menus say.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShrinkNote {
    /// Opens the question.
    Ask(Way),
    /// The yes to it.
    Start(Way),
    Close,
    /// The folders that a search found worth compressing.
    Advised,
    AdvisedWhy,
    AskAll,
    Estimating {
        number: u64,
        of: u64,
    },
    NotEstimated(u64),
    /// What the files of one take, and would take.
    Would {
        before: u64,
        expected: u64,
    },
    /// Beside the name of one.
    LittleUsed,
    LittleUsedWhy,
    /// Stands for the name where all of them are meant.
    Programs(u64),
}

pub(super) fn shrink_note(locale: Locale, note: ShrinkNote) -> String {
    let words = match note {
        ShrinkNote::Ask(Way::Compress) => ("Comprimi…", "Compress…"),
        ShrinkNote::Ask(Way::Decompress) => ("Decomprimi…", "Restore to normal size…"),
        ShrinkNote::Start(Way::Compress) => ("Comprimi", "Compress"),
        ShrinkNote::Start(Way::Decompress) => ("Decomprimi", "Restore"),
        ShrinkNote::Close => ("Chiudi", "Close"),
        ShrinkNote::Advised => ("Programmi da comprimere", "Programs to compress"),
        ShrinkNote::AdvisedWhy => (
            "I programmi continuano a funzionare come prima e occupano meno spazio. Non viene rimosso nulla, quindi lo spazio risparmiato non è incluso nei totali qui.",
            "They go on working as before and take less space. Nothing is removed, so what they would save is not in the totals here.",
        ),
        ShrinkNote::AskAll => ("Comprimi tutto…", "Compress all…"),
        ShrinkNote::Estimating { .. } => (
            "Stima dello spazio risparmiabile: cartella {n} di {of}…",
            "Estimating what can be saved: folder {n} of {of}…",
        ),
        ShrinkNote::NotEstimated(1) => (
            "Non è stato possibile stimare 1 cartella.",
            "1 folder was not estimated.",
        ),
        ShrinkNote::NotEstimated(_) => (
            "Non è stato possibile stimare {n} cartelle.",
            "{n} folders were not estimated.",
        ),
        ShrinkNote::Would { .. } => (
            "I file occupano ora {before} e, una volta compressi, occuperanno circa {after}.",
            "The files take {before} now, and about {after} once compressed.",
        ),
        ShrinkNote::LittleUsed => ("poco usato", "little used"),
        ShrinkNote::LittleUsedWhy => (
            "Non lo usi da molto tempo. Disinstallandolo libereresti più spazio.",
            "It has not been used for long. Uninstalling it would free more space.",
        ),
        ShrinkNote::Programs(1) => ("1 programma", "1 program"),
        ShrinkNote::Programs(_) => ("{n} programmi", "{n} programs"),
    };
    let words = localized(locale, words);
    match note {
        ShrinkNote::Estimating { number, of } => words
            .replace("{n}", &grouped(locale, number))
            .replace("{of}", &grouped(locale, of)),
        ShrinkNote::NotEstimated(count) | ShrinkNote::Programs(count) => {
            words.replace("{n}", &grouped(locale, count))
        }
        ShrinkNote::Would { before, expected } => words
            .replace("{before}", &format_size(locale, before))
            .replace("{after}", &format_size(locale, expected)),
        _ => words.to_owned(),
    }
}

/// What is going on, in one line.
pub fn shrink_title(locale: Locale, shrinking: &Shrinking) -> String {
    use Way::{Compress, Decompress};
    let words = match (&shrinking.stage, shrinking.way) {
        (Stage::Estimating, Compress) => (
            "Stima dello spazio che puoi risparmiare comprimendo {name}…",
            "Estimating how small {name} can get…",
        ),
        (Stage::Estimating, Decompress) => (
            "Ricerca dei file compressi in {name}…",
            "Looking for compressed files in {name}…",
        ),
        (Stage::Asking(offer), way) if !offer.is_worth_it(way) => match way {
            Compress => (
                "Comprimere {name} non libererebbe spazio",
                "Compressing {name} would free no space",
            ),
            Decompress => (
                "Nessun file da decomprimere in {name}",
                "Nothing to restore in {name}",
            ),
        },
        (Stage::Asking(_), Compress) => ("Comprimere {name}?", "Compress {name}?"),
        (Stage::Asking(_), Decompress) => {
            ("Decomprimere {name}?", "Restore {name} to its normal size?")
        }
        (Stage::Working { stopping: true, .. }, _) => (
            "Interruzione dopo il file in corso…",
            "Stopping after the file in progress…",
        ),
        (Stage::Working { .. }, Compress) => ("Compressione di {name}…", "Compressing {name}…"),
        (Stage::Working { .. }, Decompress) => (
            "Decompressione di {name}…",
            "Restoring {name} to its normal size…",
        ),
        (Stage::Ended(Err(ShrinkError::Broken)), _) => (
            "L'operazione su {name} si è interrotta",
            "The work on {name} broke off",
        ),
        (Stage::Ended(Err(_)), Compress) => (
            "Compressione di {name} non eseguita",
            "{name} was not compressed",
        ),
        (Stage::Ended(Err(_)), Decompress) => (
            "Decompressione di {name} non eseguita",
            "{name} was not restored",
        ),
        (Stage::Ended(Ok(done)), way) => match (&done.halt, way) {
            (Some(_), Compress) => (
                "Compressione di {name} interrotta",
                "Compression of {name} stopped",
            ),
            (Some(_), Decompress) => (
                "Decompressione di {name} interrotta",
                "Restoring of {name} stopped",
            ),
            (None, Compress) => (
                "{name}: compressione completata",
                "{name}: compression finished",
            ),
            (None, Decompress) => (
                "{name}: decompressione completata",
                "{name}: normal size restored",
            ),
        },
    };
    // The name can hold anything, and takes no other place.
    localized(locale, words).replace("{name}", &shrinking.name)
}

/// What there is to know besides the title, a paragraph each.
pub fn shrink_text(locale: Locale, shrinking: &Shrinking) -> Vec<String> {
    let way = shrinking.way;
    match &shrinking.stage {
        Stage::Estimating => Vec::new(),
        Stage::Asking(offer) => asking(locale, way, offer),
        Stage::Working { .. } => {
            let words = (
                "Puoi continuare a usare Gigasift e i tuoi programmi. Fino al termine non puoi rimuovere nulla e la scansione non viene aggiornata.",
                "You can go on using Gigasift and your programs. Until it ends nothing can be removed, and the scan is not updated.",
            );
            vec![localized(locale, words).to_owned()]
        }
        Stage::Ended(Ok(done)) => ended(locale, way, done),
        Stage::Ended(Err(error)) => vec![failed(locale, error)],
    }
}

fn asking(locale: Locale, way: Way, offer: &Offer) -> Vec<String> {
    let say = |words| localized(locale, words).to_owned();
    let size = |bytes| format_size(locale, bytes);
    let mut told = Vec::new();
    let folders = &offer.folders;
    for folder in folders.iter().take(MOST_PATHS) {
        told.push(folder.path.clone());
    }
    if let Some(more @ 1..) = folders.len().checked_sub(MOST_PATHS) {
        told.push(
            say(("e altri {n}", "and {n} more")).replace("{n}", &grouped(locale, more as u64)),
        );
    }
    let (before, expected) = offer.sums();
    let worth_it = offer.is_worth_it(way);
    if worth_it {
        let words = match way {
            Way::Compress => (
                "Questi file occupano ora {before} e occuperebbero circa {after}: circa {saved} liberati.",
                "These files take {before} now and would take about {after}: about {saved} freed.",
            ),
            Way::Decompress => (
                "Questi file occupano ora {before} e occuperebbero {after}.",
                "These files take {before} now and would take {after}.",
            ),
        };
        let saved = before.saturating_sub(expected);
        told.push(
            say(words)
                .replace("{before}", &size(before))
                .replace("{after}", &size(expected))
                .replace("{saved}", &size(saved)),
        );
    }
    let left = folders.iter().map(|folder| &folder.left);
    told.extend(left_text(locale, way, left));
    told.extend(
        offer
            .refused
            .iter()
            .take(MOST_PATHS)
            .map(|(path, why)| format!("{path}: {}", localized(locale, unfit(*why)))),
    );
    if worth_it && way == Way::Compress {
        told.push(say((
            "Tutto continua a funzionare come prima. I file vengono letti un po' più lentamente: nei nostri test su SSD, del 7% per i file grandi e fino al 30% per quelli piccoli. Nei giochi con molti caricamenti la differenza può farsi sentire.",
            "Everything goes on working as before. The files are read a little more slowly: on an SSD, in our trials, 7% for large files and up to 30% for small ones. In games that load a lot it can be felt.",
        )));
        told.push(say((
            "I file riscritti da un programma, per esempio durante un aggiornamento, tornano alle dimensioni normali. Puoi poi comprimerli di nuovo.",
            "Files that a program writes again, for example with an update, go back to their normal size. They can then be compressed again.",
        )));
    }
    told
}

fn ended(locale: Locale, way: Way, done: &Shrunk) -> Vec<String> {
    let say = |words| localized(locale, words).to_owned();
    let size = |bytes| format_size(locale, bytes);
    let (before, after) = done.sums();
    let files = done.files();
    let mut told = Vec::new();
    if files > 0 {
        let words = match (way, files) {
            (Way::Compress, 1) => (
                "1 file compresso: da {before} a {after}, {saved} liberati.",
                "1 file compressed: from {before} to {after}, {saved} freed.",
            ),
            (Way::Compress, _) => (
                "{n} file compressi: da {before} a {after}, {saved} liberati.",
                "{n} files compressed: from {before} to {after}, {saved} freed.",
            ),
            (Way::Decompress, 1) => (
                "1 file decompresso: da {before} a {after}.",
                "1 file restored: from {before} to {after}.",
            ),
            (Way::Decompress, _) => (
                "{n} file decompressi: da {before} a {after}.",
                "{n} files restored: from {before} to {after}.",
            ),
        };
        let saved = before.saturating_sub(after);
        told.push(
            say(words)
                .replace("{n}", &grouped(locale, files))
                .replace("{before}", &size(before))
                .replace("{after}", &size(after))
                .replace("{saved}", &size(saved)),
        );
    } else {
        told.push(say((
            "Nessun file è stato modificato.",
            "No file was changed.",
        )));
    }
    let left = done.folders.iter().map(|(_, done)| &done.left);
    told.extend(left_text(locale, way, left));
    match &done.halt {
        Some(Halt::NoRoom) => told.push(say((
            "Continuando sarebbero rimasti meno di 1 GiB liberi sul disco.",
            "Going on would have left less than 1 GiB free on the disk.",
        ))),
        Some(Halt::Log(why)) => {
            let words = (
                "Impossibile scrivere il registro delle operazioni: {why}",
                "The log of operations could not be written: {why}",
            );
            told.push(say(words).replace("{why}", why));
        }
        Some(Halt::Cancelled) | None => {}
    }
    let not_reached = done.not_reached();
    if not_reached > 0 {
        let words = match not_reached {
            1 => (
                "1 file non è stato raggiunto ed è rimasto com'era.",
                "1 file was not reached and is as it was.",
            ),
            _ => (
                "{n} file non sono stati raggiunti e sono rimasti com'erano.",
                "{n} files were not reached and are as they were.",
            ),
        };
        told.push(say(words).replace("{n}", &grouped(locale, not_reached)));
    }
    told
}

fn failed(locale: Locale, error: &ShrinkError) -> String {
    let say = |words| localized(locale, words).to_owned();
    match error {
        ShrinkError::NotFound => say(("Non è presente nella scansione corrente.", "It was not found in the current scan.")),
        ShrinkError::Changed => say((
            "Il disco è cambiato dall'ultima scansione. Aggiorna la scansione e riprova.",
            "The disk is no longer as it was scanned. Update the scan and try again.",
        )),
        ShrinkError::NoRoom { free, needed } => say((
            "Servono {needed} di spazio libero, incluso 1 GiB da lasciare libero, e sono disponibili {free}.",
            "It takes {needed} of free space, counting 1 GiB to leave free, and there is {free}.",
        ))
        .replace("{needed}", &format_size(locale, *needed))
        .replace("{free}", &format_size(locale, *free)),
        ShrinkError::NoLog(why) => say((
            "Nessuna modifica eseguita perché non è stato possibile scrivere il registro delle operazioni: {why}",
            "Nothing was changed, as the log of operations could not be written: {why}",
        ))
        .replace("{why}", why),
        ShrinkError::System(why) => why.clone(),
        ShrinkError::Broken => say((
            "Tutti i file sono integri, ma alcuni potrebbero essere già stati modificati. Aggiorna la scansione per vederli.",
            "Every file is whole, but some may have been changed already. Update the scan to see them.",
        )),
    }
}

/// How many files stay as they are, and why, from the most to the fewest.
fn left_text<'a>(
    locale: Locale,
    way: Way,
    left: impl Iterator<Item = &'a LeftFiles>,
) -> Option<String> {
    let mut all = LeftFiles::new();
    for (&why, count) in left.flatten() {
        *all.entry(why).or_default() += count;
    }
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
    let reasons = all.iter().map(|&(why, count)| {
        let words = localized(locale, left_why(way, why));
        format!("{} {words}", grouped(locale, count))
    });
    let reasons: Vec<_> = reasons.collect();
    let words = localized(
        locale,
        (
            "File lasciati invariati: {reasons}.",
            "Files left as they are: {reasons}.",
        ),
    );
    (!reasons.is_empty()).then(|| words.replace("{reasons}", &reasons.join(", ")))
}

/// After a number of files.
fn left_why(way: Way, why: Left) -> (&'static str, &'static str) {
    match why {
        Left::Small => ("troppo piccoli", "too small"),
        Left::Cloud => ("nel cloud", "in the cloud"),
        Left::Driver => ("usati da Windows all'avvio", "used by Windows at startup"),
        Left::Already => match way {
            Way::Compress => ("già compressi", "already compressed"),
            Way::Decompress => ("non compressi", "not compressed"),
        },
        Left::NotSmaller => ("che non si ridurrebbero", "that would not shrink"),
        Left::Special => (
            "crittografati o archiviati in modo speciale",
            "encrypted or stored in a special way",
        ),
        Left::InUse => ("in uso", "in use"),
        Left::Denied => (
            "senza autorizzazione a modificarli",
            "without permission to change them",
        ),
        Left::Changed => ("modificati dopo la scansione", "changed since the scan"),
        Left::Missing => ("non più presenti", "no longer there"),
        Left::Failed => ("con un errore di Windows", "with a Windows error"),
    }
}

fn unfit(why: Unfit) -> (&'static str, &'static str) {
    match why {
        Unfit::Guard(Refusal::Protected(place))
            if matches!(place.kind, PlaceKind::RootOnly | PlaceKind::FreeInside) =>
        {
            (
                "contiene i file di molti programmi, quindi scegli le cartelle al suo interno.",
                "it holds the files of many programs, so choose the folders inside it.",
            )
        }
        Unfit::Guard(_) => (
            "è protetta perché serve a Windows o al disco.",
            "it is protected, as Windows or the disk needs it.",
        ),
        Unfit::Synced(_) => (
            "è sincronizzata con un servizio cloud.",
            "it is kept in sync with a cloud service.",
        ),
        Unfit::Link => (
            "è un collegamento a un'altra cartella.",
            "it is a link to another folder.",
        ),
    }
}
