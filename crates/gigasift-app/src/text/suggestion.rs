//! Why a suggestion is made and what follows from it.

use gigasift_rules::{Action, Level, RuleId, Thresholds};

use super::{Locale, format_size, grouped, localized};
use crate::suggest::{SeekStep, Suggested};

type Words = (&'static str, &'static str);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuggestionText {
    pub title: String,
    pub why: String,
    /// What follows if one accepts or, for what is only explained, how to free its space.
    pub then: String,
}

pub fn level_title(locale: Locale, level: Level) -> &'static str {
    let words = match level {
        Level::Safe => ("Sicuri", "Safe to remove"),
        Level::Review => ("Da valutare", "For you to judge"),
        Level::Info => ("Solo informazione", "For your information"),
    };
    localized(locale, words)
}

pub fn suggestion_text(
    locale: Locale,
    suggested: &Suggested,
    thresholds: &Thresholds,
) -> SuggestionText {
    let (days_still, bytes) = thresholds_of(suggested, thresholds);
    let app = suggested.evidence.app;
    let fill = |words: Words, nobody: Words| {
        let text = localized(locale, words)
            .replace("{app}", app.unwrap_or(localized(locale, nobody)))
            .replace("{days}", &days(locale, days_still.into()))
            .replace("{size}", &format_size(locale, bytes))
            .replace("{percent}", &thresholds.zip_saving_percent.to_string());
        capitalized(&text)
    };
    let nobody = match suggested.rule {
        RuleId::Regenerable => ("riconosciuto", "recognised"),
        _ => ("un’app", "an app"),
    };
    let mut why = vec![fill(why(suggested), nobody)];
    why.extend(changed(locale, suggested));
    let mut then = Vec::new();
    if suggested.waits_for > 0 {
        then.push(
            localized(
                locale,
                (
                    "Rimuovi prima le cartelle interne che possono essere ricreate.",
                    "First remove the folders inside that can be built again.",
                ),
            )
            .to_owned(),
        );
    }
    match suggested.action {
        Action::Delete => then.push(localized(locale, DELETE).to_owned()),
        Action::Zip => then.push(localized(locale, ZIP).to_owned()),
        Action::EmptyRecycleBin | Action::Choose | Action::Explain => {}
    }
    then.push(fill(follows(suggested), ("l’app", "the app")));
    if suggested.synced {
        then.push(localized(locale, SYNCED).to_owned());
    }
    SuggestionText {
        title: fill(title(suggested), nobody),
        why: why.join(" "),
        then: then.join(" "),
    }
}

const DELETE: Words = (
    "Finisce nel Cestino. Lo spazio si libera quando lo svuoti.",
    "Goes to the Recycle Bin. The space is free once you empty it.",
);
const ZIP: Words = (
    "Viene creato e verificato uno zip, poi l’originale finisce nel Cestino. Lo spazio si libera quando lo svuoti.",
    "Zipped and checked, then the original goes to the Recycle Bin. The space is free once you empty it.",
);
const SYNCED: Words = (
    "È sincronizzato: se lo elimini qui, viene eliminato anche dal cloud e dagli altri tuoi dispositivi.",
    "It is synced: deleting it here also deletes it from the cloud and from your other devices.",
);

/// The days and the bytes from which the rule proposes something.
fn thresholds_of(suggested: &Suggested, t: &Thresholds) -> (u32, u64) {
    match suggested.rule {
        RuleId::TempFiles if suggested.level == Level::Safe => (t.temp_safe_days, 0),
        RuleId::TempFiles => (t.temp_review_days, 0),
        RuleId::CrashReports => (t.report_days, 0),
        RuleId::Installers => (t.installer_days, 0),
        RuleId::OldDownloads => (t.old_download_days, t.old_download_bytes),
        RuleId::Regenerable => (t.project_still_days, 0),
        RuleId::StillFolders => (t.still_folder_days, t.still_folder_bytes),
        RuleId::LargeFiles => (t.large_file_days, t.large_file_bytes),
        RuleId::VirtualDisk => (0, t.virtual_disk_bytes),
        _ => (0, 0),
    }
}

fn title(suggested: &Suggested) -> Words {
    match suggested.rule {
        RuleId::BrowserCache | RuleId::AppCache if suggested.evidence.app.is_some() => {
            ("Cache di {app}", "{app} cache")
        }
        RuleId::TempFiles => ("File temporanei", "Temporary files"),
        RuleId::BrowserCache => ("Cache del browser", "Browser cache"),
        RuleId::Thumbnails => ("Anteprime", "Thumbnails"),
        RuleId::GraphicsCache => ("Cache grafica", "Graphics cache"),
        RuleId::CrashReports => ("Segnalazioni di arresto anomalo", "Crash reports"),
        RuleId::AppCache => ("Cache delle app", "App cache"),
        RuleId::Installers => (
            "Programmi di installazione scaricati",
            "Downloaded installers",
        ),
        RuleId::OldDownloads => ("Vecchi download", "Old downloads"),
        RuleId::PhoneBackup => ("Backup di telefoni", "Phone backups"),
        RuleId::RecycleBin => ("Cestino", "Recycle Bin"),
        RuleId::Regenerable => (
            "File che un progetto può ricreare",
            "Files a project can build again",
        ),
        RuleId::PackageCache => ("Cache dei pacchetti", "Package cache"),
        RuleId::StillFolders => ("Cartelle lasciate invariate", "Folders left unchanged"),
        RuleId::LargeFiles => (
            "File grandi lasciati invariati",
            "Large files left unchanged",
        ),
        RuleId::VirtualMemory => ("Memoria virtuale", "Virtual memory"),
        RuleId::Hibernation => ("File di ibernazione", "Hibernation file"),
        RuleId::PreviousWindows => (
            "Versione precedente di Windows",
            "Previous version of Windows",
        ),
        RuleId::WindowsComponents => ("Componenti di Windows", "Windows components"),
        RuleId::WindowsUpdates => (
            "Aggiornamenti di Windows scaricati",
            "Downloaded Windows updates",
        ),
        RuleId::VirtualDisk => ("Dischi virtuali", "Virtual disks"),
    }
}

fn why(suggested: &Suggested) -> Words {
    let safe = suggested.level == Level::Safe;
    let app = suggested.evidence.app;
    match suggested.rule {
        RuleId::TempFiles if suggested.evidence.use_unchecked => (
            "Invariati da almeno {days}. Non è stato possibile verificare se un programma li sta usando.",
            "Unchanged for at least {days}. Could not check whether a program is using them.",
        ),
        RuleId::TempFiles if safe => (
            "Invariati da più di {days} e non in uso.",
            "Unchanged for more than {days} and not in use.",
        ),
        RuleId::TempFiles => (
            "Invariati da almeno {days} e non in uso.",
            "Unchanged for at least {days} and not in use.",
        ),
        RuleId::BrowserCache | RuleId::AppCache => (
            "La cache di {app}, che è chiuso.",
            "The cache of {app}, which is closed.",
        ),
        RuleId::Regenerable if safe => (
            "Cartelle di un progetto {app} che possono essere ricreate e non sono in Git. Il progetto è invariato da più di {days} e indica esattamente le versioni necessarie.",
            "Folders of a {app} project that can be built again and are not in Git. The project is unchanged for more than {days} and says exactly which versions it needs.",
        ),
        RuleId::VirtualDisk if app.is_some() => (
            "Un disco virtuale di almeno {size}, usato da {app}.",
            "A virtual disk of {size} or more, used by {app}.",
        ),
        RuleId::Thumbnails => (
            "Piccole immagini e icone che Windows tiene pronte.",
            "Small pictures and icons that Windows keeps ready.",
        ),
        RuleId::GraphicsCache => (
            "File preparati dal driver grafico per avviare i programmi più velocemente.",
            "Files that the graphics driver prepared to start programs faster.",
        ),
        RuleId::CrashReports => (
            "Segnalazioni di arresto anomalo invariate da più di {days}.",
            "Reports of crashes unchanged for more than {days}.",
        ),
        RuleId::Installers => (
            "Programmi di installazione in Download invariati da più di {days}.",
            "Installers in Downloads unchanged for more than {days}.",
        ),
        RuleId::OldDownloads => (
            "File scaricati di almeno {size}, invariati da almeno {days}.",
            "Downloads of {size} or more, unchanged for at least {days}.",
        ),
        RuleId::PhoneBackup => (
            "Un backup di un telefono o tablet conservato su questo PC.",
            "A backup of a phone or tablet kept on this PC.",
        ),
        RuleId::RecycleBin => (
            "Ciò che si trova nel Cestino occupa ancora spazio.",
            "What is in the Recycle Bin still takes space.",
        ),
        RuleId::Regenerable => (
            "Cartelle di un progetto {app} che possono essere ricreate e non sono in Git. Il progetto potrebbe essere in uso o non indicare esattamente le versioni necessarie.",
            "Folders of a {app} project that can be built again and are not in Git. The project may be in use, or does not say exactly which versions it needs.",
        ),
        RuleId::PackageCache => (
            "File scaricati da {app} che possono essere scaricati di nuovo.",
            "Files that {app} downloaded and can download again.",
        ),
        RuleId::StillFolders => (
            "Una cartella di almeno {size}, invariata da più di {days}. Uno zip la ridurrebbe di almeno il {percent}%.",
            "A folder of {size} or more, unchanged for more than {days}. A zip would shrink it by at least {percent}%.",
        ),
        RuleId::LargeFiles => (
            "File di almeno {size}, invariati da più di {days}.",
            "Files of {size} or more, unchanged for more than {days}.",
        ),
        RuleId::VirtualMemory => (
            "Lo spazio che Windows usa come memoria aggiuntiva.",
            "What Windows uses as extra memory.",
        ),
        RuleId::Hibernation => (
            "Windows salva qui la memoria quando il PC va in ibernazione.",
            "Windows saves the memory here when the PC hibernates.",
        ),
        RuleId::PreviousWindows => (
            "Una precedente installazione di Windows, conservata in Windows.old.",
            "An earlier installation of Windows, kept in Windows.old.",
        ),
        RuleId::WindowsComponents => (
            "Windows conserva qui i propri componenti e i relativi aggiornamenti.",
            "Windows keeps its own parts and their updates here.",
        ),
        RuleId::WindowsUpdates => (
            "Aggiornamenti scaricati da Windows Update.",
            "Updates that Windows Update downloaded.",
        ),
        RuleId::VirtualDisk => (
            "Un disco virtuale di almeno {size}.",
            "A virtual disk of {size} or more.",
        ),
    }
}

/// When the content last changed, for the rules that go by it.
fn changed(locale: Locale, suggested: &Suggested) -> Option<String> {
    let dated = matches!(
        suggested.rule,
        RuleId::Installers
            | RuleId::OldDownloads
            | RuleId::PhoneBackup
            | RuleId::Regenerable
            | RuleId::StillFolders
            | RuleId::LargeFiles
    );
    let still = suggested.evidence.days_still.filter(|_| dated)?;
    let words = match still {
        0 => (
            "Ultima modifica meno di un giorno fa.",
            "Last changed less than a day ago.",
        ),
        1 => ("Ultima modifica 1 giorno fa.", "Last changed 1 day ago."),
        _ => (
            "Ultima modifica {count} giorni fa.",
            "Last changed {count} days ago.",
        ),
    };
    Some(localized(locale, words).replace("{count}", &grouped(locale, still)))
}

fn follows(suggested: &Suggested) -> Words {
    match suggested.rule {
        RuleId::Regenerable if suggested.level == Level::Safe => (
            "Ricompila o reinstalla prima di lavorare sul progetto.",
            "Build or install again before working on the project.",
        ),
        RuleId::VirtualDisk => match suggested.evidence.app {
            Some("Docker") => (
                "`docker system prune` rimuove i container arrestati, le reti inutilizzate, le immagini senza riferimenti e la cache di compilazione. Il file si riduce solo dopo la compattazione. Se elimini il file, elimini tutti i dati di Docker.",
                "`docker system prune` removes stopped containers, unused networks, dangling images and build cache. The file shrinks only once compacted. Deleting the file deletes all of Docker’s data.",
            ),
            Some(_) => (
                "Libera spazio al suo interno e compattalo. Se elimini il file, elimini tutto il suo contenuto.",
                "Free space inside it and compact it. Deleting the file deletes everything in it.",
            ),
            None => (
                "Se lo elimini, elimini tutto il suo contenuto. Fallo solo dal programma che lo usa e solo se non ti serve nulla di ciò che contiene.",
                "Deleting it deletes everything in it. Do so only from the program that uses it, if you need none of it.",
            ),
        },
        RuleId::TempFiles => (
            "I programmi non li troveranno più lì.",
            "Programs no longer find them there.",
        ),
        RuleId::BrowserCache => (
            "{app} scarica di nuovo le pagine quando servono. Cookie, password e cronologia restano.",
            "{app} downloads pages again as needed. Cookies, passwords and history stay.",
        ),
        RuleId::Thumbnails => (
            "Windows le ricrea quando apri le cartelle.",
            "Windows makes them again as you open folders.",
        ),
        RuleId::GraphicsCache => (
            "Vengono ricreati. I giochi potrebbero avviarsi più lentamente la prima volta.",
            "They are made again. Games may start more slowly the first time.",
        ),
        RuleId::CrashReports => (
            "Non potrai più usarle per scoprire perché un programma si è arrestato in modo anomalo.",
            "You can no longer use them to find out why a program crashed.",
        ),
        RuleId::AppCache => (
            "{app} la ricrea o la scarica di nuovo quando serve.",
            "{app} makes or downloads it again as needed.",
        ),
        RuleId::Installers => (
            "Per installare di nuovo i programmi dovrai riscaricarli.",
            "To install again you have to download them again.",
        ),
        RuleId::OldDownloads => (
            "Controlla che non ti servano: potrebbero non essere più disponibili per il download.",
            "Check that you do not need them: they may no longer be available to download.",
        ),
        RuleId::PhoneBackup => (
            "Non potrai più ripristinare il dispositivo da questo backup.",
            "You can no longer restore the device from this backup.",
        ),
        RuleId::RecycleBin => (
            "Aprilo in Windows per controllarlo e svuotarlo. Svuotandolo elimini tutto definitivamente e non puoi annullare l’operazione.",
            "Open it in Windows to check and empty it. Emptying deletes everything for good and cannot be undone.",
        ),
        RuleId::Regenerable => (
            "Controlla prima che non contengano tuoi dati, poi ricompila o reinstalla.",
            "Look inside first for data of your own, then build or install again.",
        ),
        RuleId::PackageCache => (
            "{app} li scarica di nuovo quando servono. Chiudi prima il programma.",
            "{app} downloads them again when needed. Close it first.",
        ),
        RuleId::StillFolders => (
            "Estrai lo zip quando ti serve di nuovo. Uno zip non conserva i permessi.",
            "Unzip it when you need it again. A zip does not keep permissions.",
        ),
        RuleId::LargeFiles => (
            "Decidi tu quali conservare.",
            "You decide which ones to keep.",
        ),
        RuleId::VirtualMemory => (
            "Non eliminarlo a mano. Cambia la sua dimensione nelle impostazioni della memoria virtuale di Windows.",
            "Do not delete it by hand. Change its size in the virtual memory settings of Windows.",
        ),
        RuleId::Hibernation => (
            "Il comando `powercfg /h off`, eseguito come amministratore, lo rimuove e disattiva l’ibernazione e l’avvio rapido.",
            "`powercfg /h off`, run as administrator, removes it and turns off hibernation and fast startup.",
        ),
        RuleId::PreviousWindows => (
            "Rimuovila con Pulizia disco, nella sezione Pulizia file di sistema. Tutto ciò che si trova in Windows.old viene eliminato, compresi i vecchi file personali, e non potrai tornare a quella versione.",
            "Remove it with Disk Cleanup, under Clean up system files. Everything in Windows.old is deleted, old personal files too, and you cannot go back to that version.",
        ),
        RuleId::WindowsComponents => (
            "Non eliminarli. Esegui `Dism /Online /Cleanup-Image /StartComponentCleanup` come amministratore.",
            "Do not delete it. Run `Dism /Online /Cleanup-Image /StartComponentCleanup` as administrator.",
        ),
        RuleId::WindowsUpdates => (
            "Rimuovili con Pulizia disco, nella sezione Pulizia file di sistema.",
            "Remove them with Disk Cleanup, under Clean up system files.",
        ),
    }
}

fn days(locale: Locale, count: u64) -> String {
    let words = match count {
        1 => ("1 giorno", "1 day"),
        _ => ("{count} giorni", "{count} days"),
    };
    localized(locale, words).replace("{count}", &grouped(locale, count))
}

fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(letters).collect()
}

/// What the page of the suggestions says and offers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SuggestNote {
    Tab,
    Stopped,
    Failed,
    Again,
    Empty,
    CloudDrive,
    Waiting,
    OnlyFolder,
    CreateZip,
    OpenRecycleBin,
    OpenRecycleBinFailed,
    List,
    Details,
    Views,
    Step(SeekStep),
    Level(Level),
    Preselected(u64),
    NotEstimated(u64),
}

pub(super) fn suggest_note(locale: Locale, note: SuggestNote) -> String {
    let (words, items) = match note {
        SuggestNote::Tab => (("Suggerimenti", "Suggestions"), 0),
        SuggestNote::Stopped => (
            (
                "La ricerca di suggerimenti è stata interrotta.",
                "The search for suggestions was stopped.",
            ),
            0,
        ),
        SuggestNote::Failed => (
            (
                "La ricerca di suggerimenti non è riuscita. La scansione è ancora disponibile.",
                "The search for suggestions failed. The scan is still available.",
            ),
            0,
        ),
        SuggestNote::Again => (("Cerca suggerimenti", "Look for suggestions"), 0),
        SuggestNote::Empty => (("Nessun suggerimento qui.", "Nothing to suggest here."), 0),
        SuggestNote::CloudDrive => (
            (
                "Questa è un’unità cloud: eliminando i file qui li elimini anche dal cloud, quindi non ci sono suggerimenti.",
                "This is a cloud drive: deleting here also deletes from the cloud, so nothing is suggested.",
            ),
            0,
        ),
        SuggestNote::Waiting => (
            (
                "La ricerca di suggerimenti inizierà quando la scansione sarà pronta.",
                "The suggestions start when the scan is ready.",
            ),
            0,
        ),
        SuggestNote::OnlyFolder => (
            (
                "È stata esaminata solo questa cartella: i file temporanei, le cache e il Cestino al di fuori di essa non sono inclusi.",
                "Only this folder was examined: temporary files, caches and the Recycle Bin outside it are not included.",
            ),
            0,
        ),
        SuggestNote::CreateZip => (("Crea zip…", "Create zip…"), 0),
        SuggestNote::OpenRecycleBin => (("Apri Cestino", "Open Recycle Bin"), 0),
        SuggestNote::OpenRecycleBinFailed => (
            (
                "Impossibile aprire il Cestino.",
                "The Recycle Bin could not be opened.",
            ),
            0,
        ),
        SuggestNote::List => (("Elenco dei suggerimenti", "List of suggestions"), 0),
        SuggestNote::Details => (
            ("Dettagli del suggerimento", "Details of the suggestion"),
            0,
        ),
        SuggestNote::Views => (("Vista", "View"), 0),
        SuggestNote::Level(Level::Safe) => (
            (
                "Sono selezionati al termine della ricerca. Puoi deselezionarli.",
                "They are selected when the search ends. You can deselect them.",
            ),
            0,
        ),
        SuggestNote::Level(Level::Review) => (
            (
                "Non vengono mai selezionati automaticamente.",
                "They are never selected automatically.",
            ),
            0,
        ),
        SuggestNote::Level(Level::Info) => (
            (
                "Non puoi selezionarli qui. Questo spazio non viene conteggiato negli altri totali.",
                "They cannot be selected here. This space is not counted in the other totals.",
            ),
            0,
        ),
        SuggestNote::Preselected(1) => (
            (
                "1 elemento sicuro è stato selezionato. Nulla viene rimosso finché non confermi.",
                "1 safe item is now selected. Nothing is removed until you confirm.",
            ),
            1,
        ),
        SuggestNote::Preselected(items) => (
            (
                "{items} elementi sicuri sono stati selezionati. Nulla viene rimosso finché non confermi.",
                "{items} safe items are now selected. Nothing is removed until you confirm.",
            ),
            items,
        ),
        SuggestNote::NotEstimated(1) => (
            (
                "Non c’è stato tempo per stimare lo zip di 1 cartella.",
                "There was no time to estimate the zip of 1 folder.",
            ),
            1,
        ),
        SuggestNote::NotEstimated(items) => (
            (
                "Non c’è stato tempo per stimare gli zip di {items} cartelle.",
                "There was no time to estimate the zips of {items} folders.",
            ),
            items,
        ),
        SuggestNote::Step(SeekStep::Looking) => {
            (("Ricerca di suggerimenti", "Looking for suggestions"), 0)
        }
        SuggestNote::Step(SeekStep::AskingGit) => (
            (
                "Verifica dei file tracciati da Git",
                "Asking Git what it tracks",
            ),
            0,
        ),
        SuggestNote::Step(SeekStep::CheckingUse { items: 1 }) => (
            (
                "Verifica se 1 elemento è in uso",
                "Checking whether 1 item is in use",
            ),
            1,
        ),
        SuggestNote::Step(SeekStep::CheckingUse { items }) => (
            (
                "Verifica se {items} elementi sono in uso",
                "Checking whether {items} items are in use",
            ),
            items,
        ),
        SuggestNote::Step(SeekStep::EstimatingZip { number, of }) => {
            return localized(
                locale,
                (
                    "Stima dello zip {number} di {of}",
                    "Estimating zip {number} of {of}",
                ),
            )
            .replace("{number}", &grouped(locale, number))
            .replace("{of}", &grouped(locale, of));
        }
    };
    localized(locale, words).replace("{items}", &grouped(locale, items))
}
